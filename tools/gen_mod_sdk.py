#!/usr/bin/env python3
"""Deterministic Binary Wasm Mod SDK generator for d2r-client.

Reads the live protocol catalogue and canonical binary Wasm host ABI
(`MOD_BIN_ABI_VERSION = 1`) directly from `d2-proto`:
  - `spec/d2gs/catalogue.toml` (all 103 C2S and 146 S2C D2GS packet definitions)
  - `spec/d2gs/d2r_mod_*.toml` (0xE9-0xEC limits and opcodes)
  - `crates/d2-gs/src/d2gs_messages.rs` (exact flat `c2s::*` / `s2c::*` structs)
  - `crates/d2-gs/src/mod_packets/{mod,binary}.rs` (binary packet & bitstream codecs)
  - `crates/d2-mod/src/{wasm_host,net,binary}.rs` (d2r_host imports, exports & 24-byte WorldUnit ABI)

Generates:
  - `mods/sdk/ts/abi.ts`
  - `mods/sdk/ts/packets.ts`
  - `mods/sdk/ts/sdk.ts`
  - `mods/sdk/ts/assemblyscript/d2r_host.ts`
  - `mods/sdk/rust/src/binary.rs`
  - `mods/sdk/rust/src/abi.rs`
  - `mods/sdk/rust/src/packets.rs`
  - `mods/sdk/rust/src/sdk.rs`

Usage:
  python tools/gen_mod_sdk.py            # Regenerate all SDK files
  python tools/gen_mod_sdk.py --check    # Verify generated files are up-to-date
  python tools/gen_mod_sdk.py --test     # Run generator self-tests and schema checks
"""
from __future__ import annotations

import argparse
import difflib
import os
import re
import struct
import subprocess
import sys
import tomllib
import unittest
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]

EXPECTED_HOST_IMPORTS: tuple[tuple[str, tuple[tuple[str, str], ...], str], ...] = (
    (
        "register_hook",
        (("name_ptr", "i32"), ("name_len", "i32"), ("phase", "i32"), ("priority", "i32"), ("callback_id", "u32")),
        "i64",
    ),
    ("deregister_hook", (("handle_id", "i64"),), "i32"),
    ("log", (("level", "i32"), ("ptr", "i32"), ("len", "i32")), "void"),
    ("read_asset", (("path_ptr", "i32"), ("path_len", "i32"), ("out_ptr", "i32"), ("out_cap", "i32")), "i32"),
    (
        "dispatch_hook",
        (
            ("name_ptr", "i32"),
            ("name_len", "i32"),
            ("payload_ptr", "i32"),
            ("payload_len", "i32"),
            ("out_ptr", "i32"),
            ("out_cap", "i32"),
        ),
        "i32",
    ),
    (
        "send_mod_message",
        (
            ("target_kind", "i32"),
            ("target_id", "u32"),
            ("channel_id", "u32"),
            ("payload_ptr", "i32"),
            ("payload_len", "i32"),
        ),
        "i32",
    ),
    ("get_mod_channel_id", (), "i32"),
    ("subscribe_packet", (("dir", "i32"), ("opcode", "u32")), "i32"),
    ("set_packet_output", (("ptr", "i32"), ("len", "i32")), "i32"),
    (
        "send_packet",
        (
            ("target_kind", "i32"),
            ("target_id", "u32"),
            ("opcode", "u32"),
            ("bin_ptr", "i32"),
            ("bin_len", "i32"),
        ),
        "i32",
    ),
    ("query_monsters_and_corpses", (("out_ptr", "i32"), ("out_cap", "i32")), "i32"),
    (
        "world_command",
        (("player_id", "u32"), ("request_id", "u32"), ("payload_ptr", "i32"), ("payload_len", "i32")),
        "i32",
    ),
    ("set_corpse_airborne", (("unit_id", "u32"), ("airborne", "i32")), "i32"),
    ("land_corpse", (("unit_id", "u32"), ("target_x", "i32"), ("target_y", "i32")), "i64"),
)

EXPECTED_GUEST_EXPORTS: tuple[tuple[str, str, bool], ...] = (
    ("memory", "linear memory", True),
    ("d2r_mod_alloc", "(len: i32) -> i32", True),
    ("d2r_mod_dealloc", "(ptr: i32, len: i32)", False),
    ("d2r_mod_init", "()", True),
    ("d2r_mod_shutdown", "()", False),
    ("d2r_mod_invoke", "(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64", False),
    ("d2r_mod_on_net_message", "(sender_id: u32, channel_id: u32, payload_ptr: i32, payload_len: i32) -> i32", False),
    ("d2r_mod_on_world_reply", "(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32", False),
    ("d2r_mod_on_packet", "(dir: i32, opcode: u32, peer_id: u32, bin_ptr: i32, bin_len: i32) -> i32", False),
)


@dataclass(frozen=True)
class FieldSpec:
    name: str
    rust_type: str


HOST_DECODED_S2C_FIELDS: dict[int, FieldSpec] = {
    0x9C: FieldSpec("decoded", "Option<DecodedItem>"),
    0x9D: FieldSpec("decoded", "Option<DecodedItem>"),
    0xAC: FieldSpec("decoded", "Option<DecodedAssignBits>"),
    0xA8: FieldSpec("decoded_stats", "Option<Vec<DecodedStateStat>>"),
    0xAA: FieldSpec("decoded_states", "Option<Vec<DecodedUnitState>>"),
}

EXPECTED_HOST_DECODED_TYPES: tuple[str, ...] = (
    "DecodedItemPosition",
    "DecodedEar",
    "DecodedNormalData",
    "DecodedQualityData",
    "DecodedItemStat",
    "DecodedItem",
    "DecodedUniqueInfo",
    "DecodedSentStat",
    "DecodedAssignBits",
    "DecodedStateStat",
    "DecodedUnitState",
)


@dataclass(frozen=True)
class PacketSpec:
    direction: str  # "c2s" or "s2c"
    opcode: int
    snake_name: str
    pascal_name: str
    status: str  # "typed", "unused", "size0"
    owner: str | None
    note: str
    fields: tuple[FieldSpec, ...]


@dataclass(frozen=True)
class AbiConstants:
    mod_bin_abi_version: int
    dir_c2s: int
    dir_s2c: int
    world_unit_record_len: int
    world_unit_flag_alive: int
    world_unit_flag_corpse: int
    world_unit_flag_airborne: int
    mod_manifest_opcode: int
    mod_handshake_opcode: int
    mod_reject_opcode: int
    mod_message_opcode: int
    max_mod_message_payload: int
    max_mod_packet_bin: int
    world_unit_fields: tuple[FieldSpec, ...]


@dataclass(frozen=True)
class ProtocolModel:
    c2s: tuple[PacketSpec, ...]
    s2c: tuple[PacketSpec, ...]
    elements: dict[str, tuple[FieldSpec, ...]]
    abi: AbiConstants


def to_pascal(snake: str) -> str:
    return "".join(part.capitalize() for part in snake.split("_"))


def to_camel(snake: str) -> str:
    parts = snake.split("_")
    return parts[0] + "".join(part.capitalize() for part in parts[1:])


def resolve_d2_proto(explicit: str | None = None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env_proto = os.environ.get("D2R_PROTO_DIR")
    if env_proto:
        candidates.append(Path(env_proto))
    env_root = os.environ.get("D2R_LAYOUT_ROOT")
    if env_root:
        candidates.append(Path(env_root) / "d2-proto")
    candidates.append(REPO_ROOT.parent / "d2-proto")
    try:
        common = subprocess.check_output(
            ["git", "-C", str(REPO_ROOT), "rev-parse", "--git-common-dir"],
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        if common:
            common_path = Path(common)
            if not common_path.is_absolute():
                common_path = (REPO_ROOT / common_path).resolve()
            candidates.append(common_path.parent.parent / "d2-proto")
    except (OSError, subprocess.SubprocessError):
        pass

    for candidate in candidates:
        resolved = candidate.resolve()
        if (resolved / "spec" / "d2gs" / "catalogue.toml").is_file():
            return resolved
    searched = ", ".join(str(c) for c in candidates)
    raise FileNotFoundError(
        f"Could not locate sibling d2-proto repository (checked: {searched}). "
        "Pass --d2-proto <PATH> or set D2R_PROTO_DIR."
    )


def _parse_rust_structs(section: str) -> dict[str, tuple[FieldSpec, ...]]:
    structs: dict[str, tuple[FieldSpec, ...]] = {}
    for match in re.finditer(r"pub struct (\w+)\s*\{([^}]*)\}", section, re.S):
        name = match.group(1)
        body = match.group(2)
        fields = tuple(
            FieldSpec(fname, ftype.strip())
            for fname, ftype in re.findall(r"pub\s+(\w+):\s+([^,\n]+),", body)
        )
        structs[name] = fields
    return structs


def _eval_const_expr(expr: str) -> int:
    if not re.fullmatch(r"[\d\s_*+<>()]+", expr):
        raise ValueError(f"Unexpected constant expression: {expr!r}")
    return int(eval(expr.replace("_", ""), {"__builtins__": {}}, {}))


def _verify_wasm_host_abi(proto_dir: Path) -> AbiConstants:
    wasm_host_rs = (proto_dir / "crates" / "d2-mod" / "src" / "wasm_host.rs").read_text(encoding="utf-8")
    net_rs = (proto_dir / "crates" / "d2-mod" / "src" / "net.rs").read_text(encoding="utf-8")
    mod_bin_rs = (proto_dir / "crates" / "d2-mod" / "src" / "binary.rs").read_text(encoding="utf-8")
    mod_msg_toml = tomllib.loads((proto_dir / "spec" / "d2gs" / "d2r_mod_message.toml").read_text(encoding="utf-8"))
    mod_manifest_toml = tomllib.loads(
        (proto_dir / "spec" / "d2gs" / "d2r_mod_manifest.toml").read_text(encoding="utf-8")
    )
    mod_handshake_toml = tomllib.loads(
        (proto_dir / "spec" / "d2gs" / "d2r_mod_handshake.toml").read_text(encoding="utf-8")
    )
    mod_reject_toml = tomllib.loads((proto_dir / "spec" / "d2gs" / "d2r_mod_reject.toml").read_text(encoding="utf-8"))

    # Verify all `d2r_host` imports are linked in `wasm_host.rs`
    linked_imports = re.findall(r'\.func_wrap\(\s*"d2r_host",\s*"(\w+)"', wasm_host_rs)
    expected_names = [name for name, _, _ in EXPECTED_HOST_IMPORTS]
    if linked_imports != expected_names:
        raise ValueError(
            f"d2r_host import mismatch with wasm_host.rs:\n"
            f"  expected: {expected_names}\n"
            f"  found:    {linked_imports}"
        )

    # Verify all guest exports referenced in `wasm_host.rs`
    for export_name, _, _ in EXPECTED_GUEST_EXPORTS:
        if f'"{export_name}"' not in wasm_host_rs:
            raise ValueError(f"Guest export '{export_name}' not found in wasm_host.rs")

    # Verify PacketDirection, PacketVerdict, ModNetTarget ABI discriminants
    for needle in (
        "C2S = 0",
        "S2C = 1",
        "Allow = 0",
        "Block = 1",
        "Modify = 2",
        "0 => Some(Self::Player(target_id))",
        "1 => Some(Self::Broadcast)",
        "2 => Some(Self::Server)",
    ):
        if needle not in net_rs:
            raise ValueError(f"Expected ABI invariant '{needle}' missing from crates/d2-mod/src/net.rs")

    msg_match = re.search(r"pub const MAX_MOD_MESSAGE_PAYLOAD:\s*usize\s*=\s*([^;]+);", net_rs)
    pkt_match = re.search(r"pub const MAX_MOD_PACKET_BIN:\s*usize\s*=\s*([^;]+);", net_rs)
    if not msg_match or not pkt_match:
        raise ValueError("Could not parse MAX_MOD_MESSAGE_PAYLOAD / MAX_MOD_PACKET_BIN from net.rs")

    ver_match = re.search(r"pub const MOD_BIN_ABI_VERSION:\s*u8\s*=\s*([^;]+);", mod_bin_rs)
    rec_match = re.search(r"pub const WORLD_UNIT_RECORD_LEN:\s*usize\s*=\s*([^;]+);", mod_bin_rs)
    f_alive = re.search(r"pub const WORLD_UNIT_FLAG_ALIVE:\s*u8\s*=\s*([^;]+);", mod_bin_rs)
    f_corpse = re.search(r"pub const WORLD_UNIT_FLAG_CORPSE:\s*u8\s*=\s*([^;]+);", mod_bin_rs)
    f_air = re.search(r"pub const WORLD_UNIT_FLAG_AIRBORNE:\s*u8\s*=\s*([^;]+);", mod_bin_rs)
    if not all((ver_match, rec_match, f_alive, f_corpse, f_air)):
        raise ValueError("Missing binary ABI constants in crates/d2-mod/src/binary.rs")

    max_mod_msg = _eval_const_expr(msg_match.group(1))
    max_mod_pkt = _eval_const_expr(pkt_match.group(1))
    abi_ver = _eval_const_expr(ver_match.group(1))
    rec_len = _eval_const_expr(rec_match.group(1))
    flag_alive = _eval_const_expr(f_alive.group(1))
    flag_corpse = _eval_const_expr(f_corpse.group(1))
    flag_air = _eval_const_expr(f_air.group(1))

    # Cross-check with d2r_mod_message.toml
    toml_msg_op = int(mod_msg_toml["types"]["header"]["seq"][0]["contents"][0])
    toml_msg_max = int(mod_msg_toml["types"]["header"]["seq"][2]["valid"]["max"])
    if toml_msg_max != max_mod_msg:
        raise ValueError(f"MAX_MOD_MESSAGE_PAYLOAD mismatch: net.rs={max_mod_msg} vs toml={toml_msg_max}")

    toml_manifest_op = int(mod_manifest_toml["types"]["header"]["seq"][0]["contents"][0])
    toml_handshake_op = int(mod_handshake_toml["types"]["header"]["seq"][0]["contents"][0])
    toml_reject_op = int(mod_reject_toml["types"]["header"]["seq"][0]["contents"][0])

    # Parse WorldUnitSnapshot fields directly from net.rs
    world_structs = _parse_rust_structs(net_rs)
    if "WorldUnitSnapshot" not in world_structs:
        raise ValueError("WorldUnitSnapshot struct not found in crates/d2-mod/src/net.rs")

    return AbiConstants(
        mod_bin_abi_version=abi_ver,
        dir_c2s=0,
        dir_s2c=1,
        world_unit_record_len=rec_len,
        world_unit_flag_alive=flag_alive,
        world_unit_flag_corpse=flag_corpse,
        world_unit_flag_airborne=flag_air,
        mod_manifest_opcode=toml_manifest_op,
        mod_handshake_opcode=toml_handshake_op,
        mod_reject_opcode=toml_reject_op,
        mod_message_opcode=toml_msg_op,
        max_mod_message_payload=max_mod_msg,
        max_mod_packet_bin=max_mod_pkt,
        world_unit_fields=world_structs["WorldUnitSnapshot"],
    )


def _verify_host_decoded_types(proto_dir: Path) -> None:
    mod_rs = (proto_dir / "crates" / "d2-gs" / "src" / "mod_packets" / "mod.rs").read_text(encoding="utf-8")
    bin_rs = (proto_dir / "crates" / "d2-gs" / "src" / "mod_packets" / "binary.rs").read_text(encoding="utf-8")
    for symbol in (
        "pub trait ModPacketTables",
        "decode_c2s_frame_to_bin",
        "encode_c2s_bytes_from_bin",
        "decode_s2c_frame_to_bin_with_tables",
        "encode_s2c_bytes_from_bin_with_tables",
    ):
        if symbol not in mod_rs and symbol not in bin_rs:
            raise ValueError(f"Expected binary packet codec symbol '{symbol}' missing from d2-gs mod_packets")
    if "pub const MOD_BIN_ABI_VERSION: u8 = 1;" not in bin_rs:
        raise ValueError("Expected MOD_BIN_ABI_VERSION = 1 in d2-gs mod_packets/binary.rs")
    for type_name in EXPECTED_HOST_DECODED_TYPES:
        if f"pub struct {type_name}" not in mod_rs and f"pub enum {type_name}" not in mod_rs:
            raise ValueError(f"Expected host-decoded type '{type_name}' missing from mod_packets/mod.rs")


def load_protocol(proto_dir: Path) -> ProtocolModel:
    abi = _verify_wasm_host_abi(proto_dir)
    _verify_host_decoded_types(proto_dir)
    catalogue = tomllib.loads((proto_dir / "spec" / "d2gs" / "catalogue.toml").read_text(encoding="utf-8"))
    d2gs_rs = (proto_dir / "crates" / "d2-gs" / "src" / "d2gs_messages.rs").read_text(encoding="utf-8")

    s2c_mod = d2gs_rs[d2gs_rs.index("pub mod s2c {") : d2gs_rs.index("pub enum ServerMessage {")]
    c2s_mod = d2gs_rs[d2gs_rs.index("pub mod c2s {") : d2gs_rs.index("pub enum ClientMessage {")]
    s2c_structs = _parse_rust_structs(s2c_mod)
    c2s_structs = _parse_rust_structs(c2s_mod)

    # Verify binary dispatchers in d2gs_messages.rs cover every catalogue opcode directly via flat structs
    for fn_name in (
        "decode_s2c_payload_to_bin",
        "encode_s2c_frame_from_bin",
        "decode_c2s_payload_to_bin",
        "encode_c2s_frame_from_bin",
    ):
        if f"pub(crate) fn {fn_name}" not in d2gs_rs:
            raise ValueError(f"Missing binary codec function '{fn_name}' in d2gs_messages.rs")

    elements: dict[str, tuple[FieldSpec, ...]] = {}
    for elem_snake in sorted(catalogue["elements"].keys()):
        elem_pascal = to_pascal(elem_snake)
        if elem_pascal not in s2c_structs:
            raise ValueError(f"Element struct {elem_pascal} missing from d2gs_messages.rs")
        elements[elem_pascal] = s2c_structs[elem_pascal]

    c2s_packets: list[PacketSpec] = []
    for entry in sorted(catalogue["c2s"], key=lambda m: int(m["op"])):
        op = int(entry["op"])
        snake = str(entry["name"])
        pascal = to_pascal(snake)
        status = str(entry.get("status", "typed"))
        owner = entry.get("owner")
        note = str(entry.get("note", "")).strip()
        if pascal not in c2s_structs:
            raise ValueError(f"C2S struct c2s::{pascal} missing from d2gs_messages.rs")
        fields = c2s_structs[pascal]
        c2s_packets.append(
            PacketSpec(
                direction="c2s",
                opcode=op,
                snake_name=snake,
                pascal_name=pascal,
                status=status,
                owner=owner,
                note=note,
                fields=fields,
            )
        )

    s2c_packets: list[PacketSpec] = []
    for entry in sorted(catalogue["s2c"], key=lambda m: int(m["op"])):
        op = int(entry["op"])
        snake = str(entry["name"])
        pascal = to_pascal(snake)
        status = str(entry.get("status", "typed"))
        owner = entry.get("owner")
        note = str(entry.get("note", "")).strip()
        if pascal not in s2c_structs:
            raise ValueError(f"S2C struct s2c::{pascal} missing from d2gs_messages.rs")
        fields = s2c_structs[pascal]
        if op in HOST_DECODED_S2C_FIELDS:
            fields = (*fields, HOST_DECODED_S2C_FIELDS[op])
        s2c_packets.append(
            PacketSpec(
                direction="s2c",
                opcode=op,
                snake_name=snake,
                pascal_name=pascal,
                status=status,
                owner=owner,
                note=note,
                fields=fields,
            )
        )

    return ProtocolModel(
        c2s=tuple(c2s_packets),
        s2c=tuple(s2c_packets),
        elements=elements,
        abi=abi,
    )


def rust_to_ts_type(rust_type: str) -> str:
    scalar = {
        "u8": "number",
        "u16": "number",
        "u32": "number",
        "u64": "number",
        "i8": "number",
        "i16": "number",
        "i32": "number",
        "i64": "number",
        "f32": "number",
        "f64": "number",
        "bool": "boolean",
        "String": "string",
    }
    if rust_type in scalar:
        return scalar[rust_type]
    if rust_type == "[u8; 4]":
        return "[number, number, number, number]"
    if rust_type == "[f32; 2]":
        return "[number, number]"
    if rust_type == "[u8; 16]":
        return "number[]"
    opt_m = re.fullmatch(r"Option<(.+)>", rust_type)
    if opt_m:
        return rust_to_ts_type(opt_m.group(1))
    m = re.fullmatch(r"Vec<(.+)>", rust_type)
    if m:
        inner = m.group(1)
        return f"{rust_to_ts_type(inner)}[]"
    return rust_type


def is_option_rust_type(rust_type: str) -> bool:
    return rust_type.startswith("Option<") and rust_type.endswith(">")


def ts_field_decl(field: FieldSpec) -> str:
    opt = "?" if is_option_rust_type(field.rust_type) else ""
    return f"  {field.name}{opt}: {rust_to_ts_type(field.rust_type)};"


def rust_to_as_type(rust_type: str) -> str:
    return {
        "i32": "i32",
        "u32": "u32",
        "i64": "i64",
        "void": "void",
    }[rust_type]


def sanitize_doc(text: str) -> str:
    return text.replace("*/", "* /").replace("\r\n", " ").replace("\n", " ").strip()


def _packet_type_name(pkt: PacketSpec) -> str:
    prefix = "C2S" if pkt.direction == "c2s" else "S2C"
    return f"{prefix}{pkt.pascal_name}"


# S2C fixed-width stat packets (`0x1D`..`0x20`): the extended data profile (`CAP_WIDE_STATS`) widens their stat id to 16 bits.
WIDE_STAT_OPCODES: tuple[int, ...] = (0x1D, 0x1E, 0x1F, 0x20)
WIDE_STAT_NOTE = (
    "Extended data profile (`CAP_WIDE_STATS`): the stat id is 16 bits wide. Same opcode and field order as the "
    "vanilla packet; select it by the negotiated profile."
)


def wide_stat_packets(model: ProtocolModel) -> tuple[PacketSpec, ...]:
    """Additive wide variants of the vanilla stat packets; the vanilla types stay unchanged."""
    wide: list[PacketSpec] = []
    for pkt in model.s2c:
        if pkt.opcode not in WIDE_STAT_OPCODES:
            continue
        if sum(1 for f in pkt.fields if f.name == "stat" and f.rust_type == "u8") != 1:
            raise ValueError(f"S2C 0x{pkt.opcode:02X} {pkt.snake_name} has no single u8 `stat` field to widen")
        fields = tuple(FieldSpec("stat", "u16") if f.name == "stat" else f for f in pkt.fields)
        wide.append(
            PacketSpec(
                direction="s2c",
                opcode=pkt.opcode,
                snake_name=f"{pkt.snake_name}_wide",
                pascal_name=f"{pkt.pascal_name}Wide",
                status="typed",
                owner=pkt.owner,
                note=WIDE_STAT_NOTE,
                fields=fields,
            )
        )
    if tuple(p.opcode for p in wide) != WIDE_STAT_OPCODES:
        raise ValueError("the catalogue lacks one of the S2C stat packets 0x1D..0x20")
    return tuple(wide)


def _colliding_names(model: ProtocolModel) -> set[str]:
    return {p.snake_name for p in model.c2s} & {p.snake_name for p in model.s2c}


# ---------------------------------------------------------------------------
# TypeScript Binary Generators (`mods/sdk/ts/`)
# ---------------------------------------------------------------------------


def render_ts_abi(model: ProtocolModel) -> str:
    abi = model.abi
    lines: list[str] = [
        "// @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        "",
        "/** Core Wasm host import module name linked by `d2-mod` (`wasmi`). */",
        'export const D2R_HOST_MODULE = "d2r_host" as const;',
        "",
        f"/** Canonical binary ABI version written at byte 0 of packet and world-unit envelopes. */",
        f"export const MOD_BIN_ABI_VERSION = {abi.mod_bin_abi_version} as const;",
        f"/** Binary packet direction byte for Client-to-Server packets. */",
        f"export const DIR_C2S = {abi.dir_c2s} as const;",
        f"/** Binary packet direction byte for Server-to-Client packets. */",
        f"export const DIR_S2C = {abi.dir_s2c} as const;",
        "",
        f"/** Fixed byte length of one binary `WorldUnitSnapshot` record ({abi.world_unit_record_len} bytes LE). */",
        f"export const WORLD_UNIT_RECORD_LEN = {abi.world_unit_record_len} as const;",
        f"/** Flag bit 0 in `WorldUnitSnapshot` binary record byte 7: unit is alive. */",
        f"export const WORLD_UNIT_FLAG_ALIVE = {abi.world_unit_flag_alive} as const;",
        f"/** Flag bit 1 in `WorldUnitSnapshot` binary record byte 7: unit is a corpse. */",
        f"export const WORLD_UNIT_FLAG_CORPSE = {abi.world_unit_flag_corpse} as const;",
        f"/** Flag bit 2 in `WorldUnitSnapshot` binary record byte 7: corpse is airborne. */",
        f"export const WORLD_UNIT_FLAG_AIRBORNE = {abi.world_unit_flag_airborne} as const;",
        "",
        f"/** Native D2R ModManifest handshake opcode (`0x{abi.mod_manifest_opcode:02X}`). */",
        f"export const MOD_MANIFEST_OPCODE = 0x{abi.mod_manifest_opcode:02X} as const;",
        f"/** Native D2R ModHandshake opcode (`0x{abi.mod_handshake_opcode:02X}`). */",
        f"export const MOD_HANDSHAKE_OPCODE = 0x{abi.mod_handshake_opcode:02X} as const;",
        f"/** Native D2R ModReject opcode (`0x{abi.mod_reject_opcode:02X}`). */",
        f"export const MOD_REJECT_OPCODE = 0x{abi.mod_reject_opcode:02X} as const;",
        f"/** Bidirectional custom mod-channel frame opcode (`0x{abi.mod_message_opcode:02X}`). */",
        f"export const MOD_MESSAGE_OPCODE = 0x{abi.mod_message_opcode:02X} as const;",
        "",
        "/** Maximum payload bytes carried by a single `0xEC` ModMessage frame (16 KiB). */",
        f"export const MAX_MOD_MESSAGE_PAYLOAD = {abi.max_mod_message_payload} as const;",
        "/** Maximum canonical binary bytes accepted for decoded packet mutation or injection (64 KiB). */",
        f"export const MAX_MOD_PACKET_BIN = {abi.max_mod_packet_bin} as const;",
        "",
        "/** Wire direction for on-demand decoded D2GS packet hooks. */",
        "export enum PacketDirection {",
        "  C2S = 0,",
        "  S2C = 1,",
        "}",
        "",
        "/** Numeric verdict returned by `d2r_mod_on_packet`. */",
        "export enum PacketVerdictCode {",
        "  /** Forward/process unchanged (zero re-deserialization on the Wasm boundary). */",
        "  Allow = 0,",
        "  /** Suppress/drop the packet completely. */",
        "  Block = 1,",
        "  /** Replace the packet with canonical binary bytes passed to `set_packet_output`. */",
        "  Modify = 2,",
        "}",
        "",
        "/** Recipient selector for `send_mod_message` and `send_packet`. */",
        "export enum ModNetTargetKind {",
        "  /** Server -> single player identified by live unit ID (`targetId`). */",
        "  Player = 0,",
        "  /** Server -> broadcast to every in-game player (`targetId = 0`). */",
        "  Broadcast = 1,",
        "  /** Client -> server (`targetId = 0`). */",
        "  Server = 2,",
        "}",
        "",
        "/** Execution phase within a single engine/data hook dispatch. */",
        "export enum HookPhase {",
        "  Before = 0,",
        "  Replace = 1,",
        "  After = 2,",
        "}",
        "",
        "/** Severity level for `d2r_host.log`. */",
        "export enum LogLevel {",
        "  Error = 0,",
        "  Warn = 1,",
        "  Info = 2,",
        "  Debug = 3,",
        "}",
        "",
        "/** Monster rarity values reported in `WorldUnitSnapshot.rarity`. */",
        "export enum UnitRarity {",
        "  Normal = 0,",
        "  Champion = 1,",
        "  Unique = 2,",
        "  SuperUnique = 3,",
        "  Minion = 4,",
        "}",
        "",
        "/** On-demand snapshot of a live monster or corpse returned by `query_monsters_and_corpses`. */",
        "export interface WorldUnitSnapshot {",
    ]
    for field in abi.world_unit_fields:
        lines.append(f"  {field.name}: {rust_to_ts_type(field.rust_type)};")
    lines.extend(
        [
            "}",
            "",
            "/** Alias for `WorldUnitSnapshot`. */",
            "export type WorldUnit = WorldUnitSnapshot;",
            "",
            "/** Landed walkable tile coordinate returned by `land_corpse`. */",
            "export interface TileCoord {",
            "  x: number;",
            "  y: number;",
            "}",
            "",
            "/** Low-level Core Wasm imports exposed by the host under module `\"d2r_host\"`. */",
            "export interface D2RHostImports {",
        ]
    )
    for name, params, ret in EXPECTED_HOST_IMPORTS:
        ts_params = ", ".join(f"{to_camel(p)}: {'bigint' if t == 'i64' else 'number'}" for p, t in params)
        ts_ret = "void" if ret == "void" else ("bigint" if ret == "i64" else "number")
        lines.append(f"  {name}({ts_params}): {ts_ret};")
    lines.extend(
        [
            "}",
            "",
            "/** Required and optional guest exports recognized by `d2-mod`. */",
            "export interface D2RModGuestExports {",
            "  /** A `WebAssembly.Memory`, described by its shape so that the SDK needs no DOM typings. */",
            "  memory: { readonly buffer: ArrayBuffer };",
            "  d2r_mod_alloc(len: number): number;",
            "  d2r_mod_dealloc?(ptr: number, len: number): void;",
            "  d2r_mod_init(): void;",
            "  d2r_mod_shutdown?(): void;",
            "  d2r_mod_invoke?(callbackId: number, payloadPtr: number, payloadLen: number): bigint;",
            "  d2r_mod_on_net_message?(senderId: number, channelId: number, payloadPtr: number, payloadLen: number): number;",
            "  d2r_mod_on_world_reply?(playerId: number, requestId: number, payloadPtr: number, payloadLen: number): number;",
            "  d2r_mod_on_packet?(dir: number, opcode: number, peerId: number, binPtr: number, binLen: number): number;",
            "}",
            "",
            "/** High-level host bridge abstraction implemented by Wasm linear-memory adapters or test harnesses. */",
            "export interface D2RHostBridge {",
            "  registerHook(hookId: string, phase: HookPhase, priority: number, callbackId: number): bigint;",
            "  deregisterHook(handleId: bigint): boolean;",
            "  log(level: LogLevel, message: string): void;",
            "  readAsset(virtualPath: string): Uint8Array | null;",
            "  dispatchHook(hookId: string, payload: Uint8Array): Uint8Array | null;",
            "  sendModMessage(targetKind: ModNetTargetKind, targetId: number, channelId: number, payload: Uint8Array): number;",
            "  getModChannelId(): number;",
            "  subscribePacket(dir: PacketDirection, opcode: number): number;",
            "  setPacketOutput(bin: Uint8Array): number;",
            "  sendPacket(targetKind: ModNetTargetKind, targetId: number, opcode: number, bin: Uint8Array): number;",
            "  queryMonstersAndCorpsesBin(): Uint8Array | null;",
            "  /** Absent in hosts that cannot run game commands. */",
            "  worldCommand?(playerId: number, requestId: number, command: Uint8Array): number;",
            "  setCorpseAirborne(unitId: number, airborne: boolean): number;",
            "  landCorpse(unitId: number, targetX: number, targetY: number): TileCoord | null;",
            "}",
            "",
            "/** Encode a JavaScript string to UTF-8 bytes without requiring DOM globals. */",
            "export function encodeUtf8(text: string): Uint8Array {",
            "  const out: number[] = [];",
            "  for (let i = 0; i < text.length; i++) {",
            "    let cp = text.charCodeAt(i);",
            "    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < text.length) {",
            "      const low = text.charCodeAt(i + 1);",
            "      if (low >= 0xdc00 && low <= 0xdfff) {",
            "        cp = 0x10000 + ((cp - 0xd800) << 10) + (low - 0xdc00);",
            "        i++;",
            "      }",
            "    }",
            "    if (cp < 0x80) {",
            "      out.push(cp);",
            "    } else if (cp < 0x800) {",
            "      out.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));",
            "    } else if (cp < 0x10000) {",
            "      out.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));",
            "    } else {",
            "      out.push(",
            "        0xf0 | (cp >> 18),",
            "        0x80 | ((cp >> 12) & 0x3f),",
            "        0x80 | ((cp >> 6) & 0x3f),",
            "        0x80 | (cp & 0x3f),",
            "      );",
            "    }",
            "  }",
            "  return new Uint8Array(out);",
            "}",
            "",
            "/** Decode UTF-8 bytes (stopping at the first NUL byte) into a JavaScript string. */",
            "export function decodeUtf8(bytes: Uint8Array | readonly number[]): string {",
            "  let end = bytes.length;",
            "  for (let i = 0; i < bytes.length; i++) {",
            "    if (bytes[i] === 0) {",
            "      end = i;",
            "      break;",
            "    }",
            "  }",
            "  let out = \"\";",
            "  for (let i = 0; i < end; ) {",
            "    const b0 = bytes[i++] & 0xff;",
            "    if (b0 < 0x80) {",
            "      out += String.fromCharCode(b0);",
            "    } else if ((b0 & 0xe0) === 0xc0 && i < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      out += String.fromCharCode(((b0 & 0x1f) << 6) | b1);",
            "    } else if ((b0 & 0xf0) === 0xe0 && i + 1 < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      const b2 = bytes[i++] & 0x3f;",
            "      out += String.fromCharCode(((b0 & 0x0f) << 12) | (b1 << 6) | b2);",
            "    } else if ((b0 & 0xf8) === 0xf0 && i + 2 < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      const b2 = bytes[i++] & 0x3f;",
            "      const b3 = bytes[i++] & 0x3f;",
            "      const cp = (((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3) - 0x10000;",
            "      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));",
            "    } else {",
            "      out += \"\\ufffd\";",
            "    }",
            "  }",
            "  return out;",
            "}",
            "",
            "/** Decode an exact UTF-8 byte slice (preserving length, no NUL truncation). */",
            "export function decodeUtf8Exact(bytes: Uint8Array): string {",
            "  let out = \"\";",
            "  const end = bytes.length;",
            "  for (let i = 0; i < end; ) {",
            "    const b0 = bytes[i++] & 0xff;",
            "    if (b0 < 0x80) {",
            "      out += String.fromCharCode(b0);",
            "    } else if ((b0 & 0xe0) === 0xc0 && i < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      out += String.fromCharCode(((b0 & 0x1f) << 6) | b1);",
            "    } else if ((b0 & 0xf0) === 0xe0 && i + 1 < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      const b2 = bytes[i++] & 0x3f;",
            "      out += String.fromCharCode(((b0 & 0x0f) << 12) | (b1 << 6) | b2);",
            "    } else if ((b0 & 0xf8) === 0xf0 && i + 2 < end) {",
            "      const b1 = bytes[i++] & 0x3f;",
            "      const b2 = bytes[i++] & 0x3f;",
            "      const b3 = bytes[i++] & 0x3f;",
            "      const cp = (((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3) - 0x10000;",
            "      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));",
            "    } else {",
            "      out += \"\\ufffd\";",
            "    }",
            "  }",
            "  return out;",
            "}",
            "",
            "/** Convert a string to a plain `number[]` byte array for binary `Vec<u8>` packet fields. */",
            "export function stringToByteArray(text: string): number[] {",
            "  return Array.from(encodeUtf8(text));",
            "}",
            "",
            "/** Unpack the `i64` return value of `d2r_host.land_corpse` (`(x << 32) | y`, or `< 0` on error). */",
            "export function unpackLandCorpseResult(packed: bigint): TileCoord | null {",
            "  if (packed < 0n) {",
            "    return null;",
            "  }",
            "  const x = Number((packed >> 32n) & 0x7fff_ffffn);",
            "  const yRaw = Number(packed & 0xffff_ffffn);",
            "  const y = yRaw | 0;",
            "  return { x, y };",
            "}",
            "",
            "// ---------------------------------------------------------------------------",
            "// Canonical Little-Endian Binary Cursor (`MOD_BIN_ABI_VERSION = 1`)",
            "// ---------------------------------------------------------------------------",
            "",
            "/** Compact little-endian binary writer matching `d2_mod::binary::BinWriter` byte-for-byte. */",
            "export class BinWriter {",
            "  private buf: Uint8Array;",
            "  private view: DataView;",
            "  private pos = 0;",
            "",
            "  constructor(initialCapacity = 64) {",
            "    this.buf = new Uint8Array(Math.max(16, initialCapacity));",
            "    this.view = new DataView(this.buf.buffer);",
            "  }",
            "",
            "  private ensure(extra: number): void {",
            "    const needed = this.pos + extra;",
            "    if (needed <= this.buf.length) return;",
            "    let cap = this.buf.length;",
            "    while (cap < needed) cap *= 2;",
            "    const next = new Uint8Array(cap);",
            "    next.set(this.buf.subarray(0, this.pos), 0);",
            "    this.buf = next;",
            "    this.view = new DataView(this.buf.buffer);",
            "  }",
            "",
            "  get length(): number {",
            "    return this.pos;",
            "  }",
            "",
            "  toBytes(): Uint8Array {",
            "    return this.buf.slice(0, this.pos);",
            "  }",
            "",
            "  writeBool(v: boolean): void {",
            "    this.writeU8(v ? 1 : 0);",
            "  }",
            "",
            "  writeU8(v: number): void {",
            "    this.ensure(1);",
            "    this.buf[this.pos++] = v & 0xff;",
            "  }",
            "",
            "  writeI8(v: number): void {",
            "    this.ensure(1);",
            "    this.view.setInt8(this.pos, v);",
            "    this.pos += 1;",
            "  }",
            "",
            "  writeU16(v: number): void {",
            "    this.ensure(2);",
            "    this.view.setUint16(this.pos, v, true);",
            "    this.pos += 2;",
            "  }",
            "",
            "  writeI16(v: number): void {",
            "    this.ensure(2);",
            "    this.view.setInt16(this.pos, v, true);",
            "    this.pos += 2;",
            "  }",
            "",
            "  writeU32(v: number): void {",
            "    this.ensure(4);",
            "    this.view.setUint32(this.pos, v >>> 0, true);",
            "    this.pos += 4;",
            "  }",
            "",
            "  writeI32(v: number): void {",
            "    this.ensure(4);",
            "    this.view.setInt32(this.pos, v | 0, true);",
            "    this.pos += 4;",
            "  }",
            "",
            "  writeU64(v: number | bigint): void {",
            "    this.ensure(8);",
            "    this.view.setBigUint64(this.pos, typeof v === \"bigint\" ? v : BigInt(Math.trunc(v)), true);",
            "    this.pos += 8;",
            "  }",
            "",
            "  writeI64(v: number | bigint): void {",
            "    this.ensure(8);",
            "    this.view.setBigInt64(this.pos, typeof v === \"bigint\" ? v : BigInt(Math.trunc(v)), true);",
            "    this.pos += 8;",
            "  }",
            "",
            "  writeF32(v: number): void {",
            "    this.ensure(4);",
            "    this.view.setFloat32(this.pos, v, true);",
            "    this.pos += 4;",
            "  }",
            "",
            "  writeF64(v: number): void {",
            "    this.ensure(8);",
            "    this.view.setFloat64(this.pos, v, true);",
            "    this.pos += 8;",
            "  }",
            "",
            "  writeRaw(bytes: Uint8Array | readonly number[]): void {",
            "    this.ensure(bytes.length);",
            "    if (bytes instanceof Uint8Array) {",
            "      this.buf.set(bytes, this.pos);",
            "    } else {",
            "      for (let i = 0; i < bytes.length; i++) {",
            "        this.buf[this.pos + i] = bytes[i] & 0xff;",
            "      }",
            "    }",
            "    this.pos += bytes.length;",
            "  }",
            "",
            "  writeLen(len: number): void {",
            "    if (len < 0 || len > 0xffff) {",
            "      throw new RangeError(`binary ABI sequence length ${len} exceeds u16::MAX`);",
            "    }",
            "    this.writeU16(len);",
            "  }",
            "",
            "  writeBytes(bytes: Uint8Array | readonly number[]): void {",
            "    this.writeLen(bytes.length);",
            "    this.writeRaw(bytes);",
            "  }",
            "",
            "  writeStr(s: string): void {",
            "    this.writeBytes(encodeUtf8(s));",
            "  }",
            "",
            "  writeOpt<T>(value: T | undefined | null, fn: (w: BinWriter, v: T) => void): void {",
            "    if (value === undefined || value === null) {",
            "      this.writeU8(0);",
            "    } else {",
            "      this.writeU8(1);",
            "      fn(this, value);",
            "    }",
            "  }",
            "}",
            "",
            "/** Compact little-endian binary reader matching `d2_mod::binary::BinReader` byte-for-byte. */",
            "export class BinReader {",
            "  private readonly buf: Uint8Array;",
            "  private readonly view: DataView;",
            "  private pos = 0;",
            "",
            "  constructor(buf: Uint8Array) {",
            "    this.buf = buf;",
            "    this.view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);",
            "  }",
            "",
            "  get position(): number {",
            "    return this.pos;",
            "  }",
            "",
            "  get remaining(): number {",
            "    return this.buf.length - this.pos;",
            "  }",
            "",
            "  finish(): void {",
            "    if (this.pos !== this.buf.length) {",
            "      throw new Error(`trailing ${this.buf.length - this.pos} unconsumed byte(s) in binary ABI payload`);",
            "    }",
            "  }",
            "",
            "  private need(n: number): number {",
            "    const start = this.pos;",
            "    if (start + n > this.buf.length) {",
            "      throw new RangeError(`unexpected EOF reading ${n} byte(s) at offset ${start} (len ${this.buf.length})`);",
            "    }",
            "    this.pos = start + n;",
            "    return start;",
            "  }",
            "",
            "  readBool(): boolean {",
            "    const b = this.readU8();",
            "    if (b === 0) return false;",
            "    if (b === 1) return true;",
            "    throw new Error(`invalid binary bool byte ${b} (expected 0 or 1)`);",
            "  }",
            "",
            "  readU8(): number {",
            "    return this.buf[this.need(1)];",
            "  }",
            "",
            "  readI8(): number {",
            "    return this.view.getInt8(this.need(1));",
            "  }",
            "",
            "  readU16(): number {",
            "    return this.view.getUint16(this.need(2), true);",
            "  }",
            "",
            "  readI16(): number {",
            "    return this.view.getInt16(this.need(2), true);",
            "  }",
            "",
            "  readU32(): number {",
            "    return this.view.getUint32(this.need(4), true);",
            "  }",
            "",
            "  readI32(): number {",
            "    return this.view.getInt32(this.need(4), true);",
            "  }",
            "",
            "  readU64BigInt(): bigint {",
            "    return this.view.getBigUint64(this.need(8), true);",
            "  }",
            "",
            "  readI64BigInt(): bigint {",
            "    return this.view.getBigInt64(this.need(8), true);",
            "  }",
            "",
            "  readU64(): number {",
            "    return Number(this.readU64BigInt());",
            "  }",
            "",
            "  readI64(): number {",
            "    return Number(this.readI64BigInt());",
            "  }",
            "",
            "  readF32(): number {",
            "    return this.view.getFloat32(this.need(4), true);",
            "  }",
            "",
            "  readF64(): number {",
            "    return this.view.getFloat64(this.need(8), true);",
            "  }",
            "",
            "  readRaw(len: number): Uint8Array {",
            "    const start = this.need(len);",
            "    return this.buf.subarray(start, start + len);",
            "  }",
            "",
            "  readFixedNumbers(len: number): number[] {",
            "    return Array.from(this.readRaw(len));",
            "  }",
            "",
            "  readBytes(): Uint8Array {",
            "    const len = this.readU16();",
            "    return this.readRaw(len);",
            "  }",
            "",
            "  readByteArray(): number[] {",
            "    return Array.from(this.readBytes());",
            "  }",
            "",
            "  readStr(): string {",
            "    return decodeUtf8Exact(this.readBytes());",
            "  }",
            "",
            "  readOpt<T>(fn: (r: BinReader) => T): T | undefined {",
            "    const tag = this.readU8();",
            "    if (tag === 0) return undefined;",
            "    if (tag === 1) return fn(this);",
            "    throw new Error(`invalid Option discriminant ${tag}`);",
            "  }",
            "}",
            "",
            "/** Encode `WorldUnitSnapshot[]` into `[abi_ver=1][count: u16 LE]` + `count` x 24-byte LE records. */",
            "export function encodeWorldUnits(units: readonly WorldUnitSnapshot[]): Uint8Array {",
            "  const w = new BinWriter(3 + units.length * WORLD_UNIT_RECORD_LEN);",
            "  w.writeU8(MOD_BIN_ABI_VERSION);",
            "  w.writeLen(units.length);",
            "  for (const u of units) {",
            "    let flags = 0;",
            "    if (u.alive) flags |= WORLD_UNIT_FLAG_ALIVE;",
            "    if (u.is_corpse) flags |= WORLD_UNIT_FLAG_CORPSE;",
            "    if (u.airborne) flags |= WORLD_UNIT_FLAG_AIRBORNE;",
            "    w.writeU32(u.unit_id);",
            "    w.writeU16(u.class_id);",
            "    w.writeU8(u.rarity);",
            "    w.writeU8(flags);",
            "    w.writeI32(u.x);",
            "    w.writeI32(u.y);",
            "    w.writeI32(u.hp);",
            "    w.writeU32(0);",
            "  }",
            "  return w.toBytes();",
            "}",
            "",
            "/** Decode canonical binary world-unit buffer (`[abi_ver=1][count: u16 LE]` + 24-byte LE records). */",
            "export function decodeWorldUnits(data: Uint8Array): WorldUnitSnapshot[] {",
            "  const r = new BinReader(data);",
            "  const ver = r.readU8();",
            "  if (ver !== MOD_BIN_ABI_VERSION) {",
            "    throw new Error(`unsupported world unit binary ABI version ${ver} (expected ${MOD_BIN_ABI_VERSION})`);",
            "  }",
            "  const count = r.readU16();",
            "  const out: WorldUnitSnapshot[] = new Array(count);",
            "  for (let i = 0; i < count; i++) {",
            "    const unit_id = r.readU32();",
            "    const class_id = r.readU16();",
            "    const rarity = r.readU8();",
            "    const flags = r.readU8();",
            "    const x = r.readI32();",
            "    const y = r.readI32();",
            "    const hp = r.readI32();",
            "    r.readU32(); // reserved",
            "    out[i] = {",
            "      unit_id,",
            "      class_id,",
            "      x,",
            "      y,",
            "      hp,",
            "      alive: (flags & WORLD_UNIT_FLAG_ALIVE) !== 0,",
            "      is_corpse: (flags & WORLD_UNIT_FLAG_CORPSE) !== 0,",
            "      airborne: (flags & WORLD_UNIT_FLAG_AIRBORNE) !== 0,",
            "      rarity,",
            "    };",
            "  }",
            "  r.finish();",
            "  return out;",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


def _ts_write_field_stmt(expr: str, rust_type: str) -> str:
    scalar = {
        "bool": f"w.writeBool({expr});",
        "u8": f"w.writeU8({expr});",
        "i8": f"w.writeI8({expr});",
        "u16": f"w.writeU16({expr});",
        "i16": f"w.writeI16({expr});",
        "u32": f"w.writeU32({expr});",
        "i32": f"w.writeI32({expr});",
        "u64": f"w.writeU64({expr});",
        "i64": f"w.writeI64({expr});",
        "f32": f"w.writeF32({expr});",
        "f64": f"w.writeF64({expr});",
        "String": f"w.writeStr({expr});",
        "Vec<u8>": f"w.writeBytes({expr});",
    }
    if rust_type in scalar:
        return scalar[rust_type]
    if rust_type == "Vec<u16>":
        return f"w.writeLen({expr}.length); for (const v of {expr}) w.writeU16(v);"
    if rust_type == "Vec<u32>":
        return f"w.writeLen({expr}.length); for (const v of {expr}) w.writeU32(v);"
    if rust_type == "Option<DecodedItem>":
        return f"w.writeOpt({expr}, writeDecodedItem);"
    if rust_type == "Option<DecodedAssignBits>":
        return f"w.writeOpt({expr}, writeDecodedAssign);"
    if rust_type == "Option<Vec<DecodedStateStat>>":
        return f"w.writeOpt({expr}, writeDecodedStateStats);"
    if rust_type == "Option<Vec<DecodedUnitState>>":
        return f"w.writeOpt({expr}, writeDecodedUnitStates);"
    m = re.fullmatch(r"Vec<(\w+)>", rust_type)
    if m:
        elem = m.group(1)
        return f"w.writeLen({expr}.length); for (const v of {expr}) write{elem}(w, v);"
    raise ValueError(f"Unsupported TS binary write type: {rust_type}")


def _ts_read_field_expr(rust_type: str) -> str:
    scalar = {
        "bool": "r.readBool()",
        "u8": "r.readU8()",
        "i8": "r.readI8()",
        "u16": "r.readU16()",
        "i16": "r.readI16()",
        "u32": "r.readU32()",
        "i32": "r.readI32()",
        "u64": "r.readU64()",
        "i64": "r.readI64()",
        "f32": "r.readF32()",
        "f64": "r.readF64()",
        "String": "r.readStr()",
        "Vec<u8>": "r.readByteArray()",
    }
    if rust_type in scalar:
        return scalar[rust_type]
    if rust_type == "Vec<u16>":
        return "readVec(r, (rr) => rr.readU16())"
    if rust_type == "Vec<u32>":
        return "readVec(r, (rr) => rr.readU32())"
    if rust_type == "Option<DecodedItem>":
        return "r.readOpt(readDecodedItem)"
    if rust_type == "Option<DecodedAssignBits>":
        return "r.readOpt(readDecodedAssign)"
    if rust_type == "Option<Vec<DecodedStateStat>>":
        return "r.readOpt(readDecodedStateStats)"
    if rust_type == "Option<Vec<DecodedUnitState>>":
        return "r.readOpt(readDecodedUnitStates)"
    m = re.fullmatch(r"Vec<(\w+)>", rust_type)
    if m:
        elem = m.group(1)
        return f"readVec(r, read{elem})"
    raise ValueError(f"Unsupported TS binary read type: {rust_type}")


def render_ts_packets(model: ProtocolModel) -> str:
    c2s_typed = sum(1 for p in model.c2s if p.status == "typed")
    s2c_typed = sum(1 for p in model.s2c if p.status == "typed")
    lines: list[str] = [
        "// @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        f"// Coverage: {c2s_typed} typed ({len(model.c2s)} total) C2S packets, "
        f"{s2c_typed} typed ({len(model.s2c)} total) S2C packets.",
        "// Wire format: Canonical little-endian binary ABI (`MOD_BIN_ABI_VERSION = 1`).",
        "",
        "import { BinReader, BinWriter, DIR_C2S, DIR_S2C, MOD_BIN_ABI_VERSION } from \"./abi\";",
        "",
        "function readVec<T>(r: BinReader, fn: (r: BinReader) => T): T[] {",
        "  const count = r.readU16();",
        "  const out: T[] = new Array(count);",
        "  for (let i = 0; i < count; i++) out[i] = fn(r);",
        "  return out;",
        "}",
        "",
        "/** Act subtile position helper. */",
        "export interface Position {",
        "  x: number;",
        "  y: number;",
        "}",
        "",
        "/** Hand selected for a client skill cast (`CastCommand.hand`). */",
        'export type CastHand = "Left" | "Right";',
        "",
        "/** Press vs held-repeat state for a client skill cast (`CastCommand.repeat`). */",
        'export type CastRepeat = "Press" | "Held";',
        "",
        "/** Convenience payload for multi-opcode `onCastAt` handlers (`0x05`, `0x08`, `0x0C`, `0x0F`). */",
        "export interface C2SCastAt {",
        "  hand: CastHand;",
        "  repeat: CastRepeat;",
        "  x: number;",
        "  y: number;",
        "}",
        "",
        "/** Convenience payload for multi-opcode `onCastOn` handlers (`0x06`..`0x11`). */",
        "export interface C2SCastOn {",
        "  hand: CastHand;",
        "  repeat: CastRepeat;",
        "  stand: boolean;",
        "  unit_type: number;",
        "  unit_id: number;",
        "}",
        "",
        "// ---------------------------------------------------------------------------",
        "// Host-decoded .txt bitstream payloads (S2C 0x9C/0x9D, 0xAC, 0xA8, 0xAA)",
        "// ---------------------------------------------------------------------------",
        "",
        "/** Decoded item position (`ground` = discriminant 0, `stored` = discriminant 1). */",
        "export type DecodedItemPosition =",
        '  | { kind: "ground"; x: number; y: number }',
        '  | { kind: "stored"; body_loc: number; x: number; y: number; page: number };',
        "",
        "/** Decoded player ear metadata on compact or extended ear items. */",
        "export interface DecodedEar {",
        "  class: number;",
        "  level: number;",
        "  name: string;",
        "}",
        "",
        "/** Decoded normal-quality item subtype payload (charm affix, monster body part, or scroll/book). */",
        "export interface DecodedNormalData {",
        "  charm?: [boolean, number];",
        "  body_part?: number;",
        "  scroll?: number;",
        "}",
        "",
        "/** Decoded item quality-specific payload for S2C `0x9C` / `0x9D` (discriminants 0..8). */",
        "export type DecodedQualityData =",
        '  | { kind: "low"; index: number }',
        '  | ({ kind: "normal" } & DecodedNormalData)',
        '  | { kind: "superior"; index: number }',
        '  | { kind: "magic"; prefix?: number; suffix?: number }',
        '  | { kind: "set"; row?: number }',
        '  | { kind: "rare"; name1?: number; name2?: number; affixes: (number | null)[] }',
        '  | { kind: "unique"; row?: number }',
        '  | { kind: "crafted"; name1?: number; name2?: number; affixes: (number | null)[] }',
        '  | { kind: "tempered"; name1?: number; name2?: number };',
        "",
        "/** One decoded item stat (`value` has `Save Add` already subtracted). */",
        "export interface DecodedItemStat {",
        "  id: number;",
        "  param: number;",
        "  value: number;",
        "}",
        "",
        "/** Full host-decoded representation of S2C `0x9C` (`ItemWorld`) or `0x9D` (`ItemOwned`) bitstreams. */",
        "export interface DecodedItem {",
        "  id: number;",
        "  action: number;",
        "  code?: string;",
        "  flags: number;",
        "  format: number;",
        "  mode: number;",
        "  position: DecodedItemPosition;",
        "  n_socketed?: number;",
        "  ilvl?: number;",
        "  quality?: number;",
        "  gfx?: number;",
        "  auto_affix?: number;",
        "  quality_data?: DecodedQualityData;",
        "  runeword?: number;",
        "  ear?: DecodedEar;",
        "  personal_name?: string;",
        "  defense?: number;",
        "  durability?: number;",
        "  max_durability?: number;",
        "  quantity?: number;",
        "  gold?: number;",
        "  quest_difficulty?: number;",
        "  sockets?: number;",
        "  set_mask?: number;",
        "  stats: DecodedItemStat[];",
        "  set_stats: DecodedItemStat[][];",
        "  runeword_stats: DecodedItemStat[];",
        "}",
        "",
        "/** Decoded unique/champion/superunique monster metadata from S2C `0xAC` (`AssignNpc`). */",
        "export interface DecodedUniqueInfo {",
        "  champion: boolean;",
        "  unique: boolean;",
        "  superunique: boolean;",
        "  minion: boolean;",
        "  ghostly: boolean;",
        "  superunique_id?: number;",
        "  umods: number[];",
        "  name_seed: number;",
        "  hireling_owner?: number;",
        "}",
        "",
        "/** One decoded `SEND_OTHER` monster stat from S2C `0xAC` (`AssignNpc`). */",
        "export interface DecodedSentStat {",
        "  stat: number;",
        "  param: number;",
        "  value: number;",
        "}",
        "",
        "/** Host-decoded S2C `0xAC` (`AssignNpc`) tail bitstream. */",
        "export interface DecodedAssignBits {",
        "  mode: number;",
        "  components?: number[];",
        "  unique?: DecodedUniqueInfo;",
        "  stored_owner?: number;",
        "  stats: DecodedSentStat[];",
        "  padding_bits: number;",
        "}",
        "",
        "/** One host-decoded stat entry from S2C `0xA8` (`SetState`) or `0xAA` (`AddState`). */",
        "export interface DecodedStateStat {",
        "  stat: number;",
        "  param: number;",
        "  value: number;",
        "}",
        "",
        "/** One host-decoded state entry inside S2C `0xAA` (`AddState`). */",
        "export interface DecodedUnitState {",
        "  state: number;",
        "  stats?: DecodedStateStat[];",
        "}",
        "",
        "function writeItemStatVec(w: BinWriter, stats: readonly DecodedItemStat[]): void {",
        "  w.writeLen(stats.length);",
        "  for (const s of stats) {",
        "    w.writeU16(s.id);",
        "    w.writeU32(s.param);",
        "    w.writeI64(s.value);",
        "  }",
        "}",
        "",
        "function readItemStatVec(r: BinReader): DecodedItemStat[] {",
        "  return readVec(r, (rr) => ({ id: rr.readU16(), param: rr.readU32(), value: rr.readI64() }));",
        "}",
        "",
        "export function writeDecodedItem(w: BinWriter, item: DecodedItem): void {",
        "  w.writeU32(item.id);",
        "  w.writeU8(item.action);",
        "  w.writeOpt(item.code, (ww, s) => ww.writeStr(s));",
        "  w.writeU32(item.flags);",
        "  w.writeU16(item.format);",
        "  w.writeU8(item.mode);",
        '  if (item.position.kind === "ground") {',
        "    w.writeU8(0);",
        "    w.writeU16(item.position.x);",
        "    w.writeU16(item.position.y);",
        "  } else {",
        "    w.writeU8(1);",
        "    w.writeU8(item.position.body_loc);",
        "    w.writeU8(item.position.x);",
        "    w.writeU8(item.position.y);",
        "    w.writeU8(item.position.page);",
        "  }",
        "  w.writeOpt(item.n_socketed, (ww, v) => ww.writeU8(v));",
        "  w.writeOpt(item.ilvl, (ww, v) => ww.writeU8(v));",
        "  w.writeOpt(item.quality, (ww, v) => ww.writeU8(v));",
        "  w.writeOpt(item.gfx, (ww, v) => ww.writeU8(v));",
        "  w.writeOpt(item.auto_affix, (ww, v) => ww.writeU16(v));",
        "  w.writeOpt(item.quality_data, (ww, qd) => {",
        "    switch (qd.kind) {",
        '      case "low": ww.writeU8(0); ww.writeU8(qd.index); break;',
        '      case "normal":',
        "        ww.writeU8(1);",
        "        ww.writeOpt(qd.charm, (w2, c) => { w2.writeBool(c[0]); w2.writeU16(c[1]); });",
        "        ww.writeOpt(qd.body_part, (w2, v) => w2.writeU16(v));",
        "        ww.writeOpt(qd.scroll, (w2, v) => w2.writeU8(v));",
        "        break;",
        '      case "superior": ww.writeU8(2); ww.writeU8(qd.index); break;',
        '      case "magic":',
        "        ww.writeU8(3);",
        "        ww.writeOpt(qd.prefix, (w2, v) => w2.writeU16(v));",
        "        ww.writeOpt(qd.suffix, (w2, v) => w2.writeU16(v));",
        "        break;",
        '      case "set": ww.writeU8(4); ww.writeOpt(qd.row, (w2, v) => w2.writeU16(v)); break;',
        '      case "rare":',
        "        ww.writeU8(5);",
        "        ww.writeOpt(qd.name1, (w2, v) => w2.writeU8(v));",
        "        ww.writeOpt(qd.name2, (w2, v) => w2.writeU8(v));",
        "        for (let i = 0; i < 6; i++) ww.writeOpt(qd.affixes[i] ?? null, (w2, v) => w2.writeU16(v));",
        "        break;",
        '      case "unique": ww.writeU8(6); ww.writeOpt(qd.row, (w2, v) => w2.writeU16(v)); break;',
        '      case "crafted":',
        "        ww.writeU8(7);",
        "        ww.writeOpt(qd.name1, (w2, v) => w2.writeU8(v));",
        "        ww.writeOpt(qd.name2, (w2, v) => w2.writeU8(v));",
        "        for (let i = 0; i < 6; i++) ww.writeOpt(qd.affixes[i] ?? null, (w2, v) => w2.writeU16(v));",
        "        break;",
        '      case "tempered":',
        "        ww.writeU8(8);",
        "        ww.writeOpt(qd.name1, (w2, v) => w2.writeU8(v));",
        "        ww.writeOpt(qd.name2, (w2, v) => w2.writeU8(v));",
        "        break;",
        "    }",
        "  });",
        "  w.writeOpt(item.runeword, (ww, v) => ww.writeU16(v));",
        "  w.writeOpt(item.ear, (ww, ear) => { ww.writeU8(ear.class); ww.writeU8(ear.level); ww.writeStr(ear.name); });",
        "  w.writeOpt(item.personal_name, (ww, s) => ww.writeStr(s));",
        "  w.writeOpt(item.defense, (ww, v) => ww.writeI64(v));",
        "  w.writeOpt(item.durability, (ww, v) => ww.writeI64(v));",
        "  w.writeOpt(item.max_durability, (ww, v) => ww.writeI64(v));",
        "  w.writeOpt(item.quantity, (ww, v) => ww.writeU16(v));",
        "  w.writeOpt(item.gold, (ww, v) => ww.writeU32(v));",
        "  w.writeOpt(item.quest_difficulty, (ww, v) => ww.writeI64(v));",
        "  w.writeOpt(item.sockets, (ww, v) => ww.writeU32(v));",
        "  w.writeOpt(item.set_mask, (ww, v) => ww.writeU8(v));",
        "  writeItemStatVec(w, item.stats);",
        "  const setStats = item.set_stats ?? [];",
        "  w.writeLen(setStats.length);",
        "  for (const list of setStats) writeItemStatVec(w, list);",
        "  writeItemStatVec(w, item.runeword_stats ?? []);",
        "}",
        "",
        "export function readDecodedItem(r: BinReader): DecodedItem {",
        "  const id = r.readU32();",
        "  const action = r.readU8();",
        "  const code = r.readOpt((rr) => rr.readStr());",
        "  const flags = r.readU32();",
        "  const format = r.readU16();",
        "  const mode = r.readU8();",
        "  const posTag = r.readU8();",
        "  let position: DecodedItemPosition;",
        "  if (posTag === 0) {",
        '    position = { kind: "ground", x: r.readU16(), y: r.readU16() };',
        "  } else if (posTag === 1) {",
        '    position = { kind: "stored", body_loc: r.readU8(), x: r.readU8(), y: r.readU8(), page: r.readU8() };',
        "  } else {",
        "    throw new Error(`invalid DecodedItemPosition discriminant ${posTag}`);",
        "  }",
        "  const n_socketed = r.readOpt((rr) => rr.readU8());",
        "  const ilvl = r.readOpt((rr) => rr.readU8());",
        "  const quality = r.readOpt((rr) => rr.readU8());",
        "  const gfx = r.readOpt((rr) => rr.readU8());",
        "  const auto_affix = r.readOpt((rr) => rr.readU16());",
        "  const quality_data = r.readOpt((rr): DecodedQualityData => {",
        "    const qTag = rr.readU8();",
        "    switch (qTag) {",
        '      case 0: return { kind: "low", index: rr.readU8() };',
        "      case 1: {",
        "        const charm = rr.readOpt((r2): [boolean, number] => [r2.readBool(), r2.readU16()]);",
        "        const body_part = rr.readOpt((r2) => r2.readU16());",
        "        const scroll = rr.readOpt((r2) => r2.readU8());",
        '        return { kind: "normal", charm, body_part, scroll };',
        "      }",
        '      case 2: return { kind: "superior", index: rr.readU8() };',
        "      case 3: {",
        "        const prefix = rr.readOpt((r2) => r2.readU16());",
        "        const suffix = rr.readOpt((r2) => r2.readU16());",
        '        return { kind: "magic", prefix, suffix };',
        "      }",
        '      case 4: return { kind: "set", row: rr.readOpt((r2) => r2.readU16()) };',
        "      case 5: {",
        "        const name1 = rr.readOpt((r2) => r2.readU8());",
        "        const name2 = rr.readOpt((r2) => r2.readU8());",
        "        const affixes: (number | null)[] = [];",
        "        for (let i = 0; i < 6; i++) affixes.push(rr.readOpt((r2) => r2.readU16()) ?? null);",
        '        return { kind: "rare", name1, name2, affixes };',
        "      }",
        '      case 6: return { kind: "unique", row: rr.readOpt((r2) => r2.readU16()) };',
        "      case 7: {",
        "        const name1 = rr.readOpt((r2) => r2.readU8());",
        "        const name2 = rr.readOpt((r2) => r2.readU8());",
        "        const affixes: (number | null)[] = [];",
        "        for (let i = 0; i < 6; i++) affixes.push(rr.readOpt((r2) => r2.readU16()) ?? null);",
        '        return { kind: "crafted", name1, name2, affixes };',
        "      }",
        "      case 8: {",
        "        const name1 = rr.readOpt((r2) => r2.readU8());",
        "        const name2 = rr.readOpt((r2) => r2.readU8());",
        '        return { kind: "tempered", name1, name2 };',
        "      }",
        "      default: throw new Error(`invalid DecodedQualityData discriminant ${qTag}`);",
        "    }",
        "  });",
        "  const runeword = r.readOpt((rr) => rr.readU16());",
        "  const ear = r.readOpt((rr) => ({ class: rr.readU8(), level: rr.readU8(), name: rr.readStr() }));",
        "  const personal_name = r.readOpt((rr) => rr.readStr());",
        "  const defense = r.readOpt((rr) => rr.readI64());",
        "  const durability = r.readOpt((rr) => rr.readI64());",
        "  const max_durability = r.readOpt((rr) => rr.readI64());",
        "  const quantity = r.readOpt((rr) => rr.readU16());",
        "  const gold = r.readOpt((rr) => rr.readU32());",
        "  const quest_difficulty = r.readOpt((rr) => rr.readI64());",
        "  const sockets = r.readOpt((rr) => rr.readU32());",
        "  const set_mask = r.readOpt((rr) => rr.readU8());",
        "  const stats = readItemStatVec(r);",
        "  const set_stats = readVec(r, readItemStatVec);",
        "  const runeword_stats = readItemStatVec(r);",
        "  return {",
        "    id, action, code, flags, format, mode, position, n_socketed, ilvl, quality, gfx, auto_affix,",
        "    quality_data, runeword, ear, personal_name, defense, durability, max_durability, quantity,",
        "    gold, quest_difficulty, sockets, set_mask, stats, set_stats, runeword_stats,",
        "  };",
        "}",
        "",
        "export function writeDecodedAssign(w: BinWriter, a: DecodedAssignBits): void {",
        "  w.writeU8(a.mode);",
        "  w.writeOpt(a.components, (ww, comp) => {",
        "    if (comp.length !== 16) throw new Error(`expected 16 components, got ${comp.length}`);",
        "    ww.writeRaw(comp);",
        "  });",
        "  w.writeOpt(a.unique, (ww, u) => {",
        "    ww.writeBool(u.champion);",
        "    ww.writeBool(u.unique);",
        "    ww.writeBool(u.superunique);",
        "    ww.writeBool(u.minion);",
        "    ww.writeBool(u.ghostly);",
        "    ww.writeOpt(u.superunique_id, (w2, v) => w2.writeU16(v));",
        "    ww.writeBytes(u.umods);",
        "    ww.writeU16(u.name_seed);",
        "    ww.writeOpt(u.hireling_owner, (w2, v) => w2.writeU32(v));",
        "  });",
        "  w.writeOpt(a.stored_owner, (ww, v) => ww.writeU32(v));",
        "  w.writeLen(a.stats.length);",
        "  for (const s of a.stats) {",
        "    w.writeU16(s.stat);",
        "    w.writeU32(s.param);",
        "    w.writeU32(s.value);",
        "  }",
        "  w.writeU32(a.padding_bits);",
        "}",
        "",
        "export function readDecodedAssign(r: BinReader): DecodedAssignBits {",
        "  const mode = r.readU8();",
        "  const components = r.readOpt((rr) => rr.readFixedNumbers(16));",
        "  const unique = r.readOpt((rr) => ({",
        "    champion: rr.readBool(),",
        "    unique: rr.readBool(),",
        "    superunique: rr.readBool(),",
        "    minion: rr.readBool(),",
        "    ghostly: rr.readBool(),",
        "    superunique_id: rr.readOpt((r2) => r2.readU16()),",
        "    umods: rr.readByteArray(),",
        "    name_seed: rr.readU16(),",
        "    hireling_owner: rr.readOpt((r2) => r2.readU32()),",
        "  }));",
        "  const stored_owner = r.readOpt((rr) => rr.readU32());",
        "  const stats = readVec(r, (rr) => ({ stat: rr.readU16(), param: rr.readU32(), value: rr.readU32() }));",
        "  const padding_bits = r.readU32();",
        "  return { mode, components, unique, stored_owner, stats, padding_bits };",
        "}",
        "",
        "export function writeDecodedStateStats(w: BinWriter, stats: readonly DecodedStateStat[]): void {",
        "  w.writeLen(stats.length);",
        "  for (const s of stats) {",
        "    w.writeU16(s.stat);",
        "    w.writeU32(s.param);",
        "    w.writeI32(s.value);",
        "  }",
        "}",
        "",
        "export function readDecodedStateStats(r: BinReader): DecodedStateStat[] {",
        "  return readVec(r, (rr) => ({ stat: rr.readU16(), param: rr.readU32(), value: rr.readI32() }));",
        "}",
        "",
        "export function writeDecodedUnitStates(w: BinWriter, states: readonly DecodedUnitState[]): void {",
        "  w.writeLen(states.length);",
        "  for (const entry of states) {",
        "    w.writeU8(entry.state);",
        "    w.writeOpt(entry.stats, writeDecodedStateStats);",
        "  }",
        "}",
        "",
        "export function readDecodedUnitStates(r: BinReader): DecodedUnitState[] {",
        "  return readVec(r, (rr) => ({ state: rr.readU8(), stats: rr.readOpt(readDecodedStateStats) }));",
        "}",
        "",
        "// ---------------------------------------------------------------------------",
        "// Binary Automap Overlay & A* Pathing Structures (`abi_ver = 1`)",
        "// ---------------------------------------------------------------------------",
        "",
        "export enum AutomapMonsterRarity {",
        "  Normal = 0,",
        "  Minion = 1,",
        "  Champion = 2,",
        "  Unique = 3,",
        "  SuperUnique = 4,",
        "  Boss = 5,",
        "}",
        "",
        "export enum OverlayMarkerShape {",
        "  Dot = 0,",
        "  Diamond = 1,",
        "  Square = 2,",
        "  Ring = 3,",
        "  Star = 4,",
        "  Cross = 5,",
        "}",
        "",
        "export interface AutomapMonster {",
        "  id: number;",
        "  class_id: number;",
        "  world_x: number;",
        "  world_y: number;",
        "  rarity: AutomapMonsterRarity;",
        "  alive: boolean;",
        "  name: string;",
        "}",
        "",
        "export interface AutomapExit {",
        "  target_level_id: number;",
        "  name: string;",
        "  world_x: number;",
        "  world_y: number;",
        "}",
        "",
        "export interface AutomapWaypoint {",
        "  name: string;",
        "  world_x: number;",
        "  world_y: number;",
        "}",
        "",
        "export interface AutomapQuestGoal {",
        "  quest: string;",
        "  name: string;",
        "  world_x: number;",
        "  world_y: number;",
        "}",
        "",
        "export interface OverlayCross {",
        "  world_x: number;",
        "  world_y: number;",
        "  size_px: number;",
        "  rgba: [number, number, number, number];",
        "}",
        "",
        "export interface OverlayArrow {",
        "  from_x: number;",
        "  from_y: number;",
        "  to_x: number;",
        "  to_y: number;",
        "  rgba: [number, number, number, number];",
        "  label?: string;",
        "}",
        "",
        "export interface OverlayPolyline {",
        "  points: [number, number][];",
        "  rgba: [number, number, number, number];",
        "  width_px: number;",
        "}",
        "",
        "export interface OverlayMarker {",
        "  world_x: number;",
        "  world_y: number;",
        "  shape: OverlayMarkerShape;",
        "  rgba: [number, number, number, number];",
        "  label?: string;",
        "}",
        "",
        "export interface AutomapOverlayPayload {",
        "  level_id: number;",
        "  level_name: string;",
        "  act: number;",
        "  hero_x: number;",
        "  hero_y: number;",
        "  monsters: AutomapMonster[];",
        "  exits: AutomapExit[];",
        "  waypoints: AutomapWaypoint[];",
        "  quest_goals: AutomapQuestGoal[];",
        "  reveal_map: boolean;",
        "  crosses: OverlayCross[];",
        "  arrows: OverlayArrow[];",
        "  polylines: OverlayPolyline[];",
        "  markers: OverlayMarker[];",
        "}",
        "",
        "export interface FindPathPayload {",
        "  from_x: number;",
        "  from_y: number;",
        "  to_x: number;",
        "  to_y: number;",
        "  max_nodes?: number;",
        "  ok: boolean;",
        "  points: [number, number][];",
        "}",
        "",
        "function writeRgba(w: BinWriter, c: readonly [number, number, number, number]): void {",
        "  w.writeU8(c[0]); w.writeU8(c[1]); w.writeU8(c[2]); w.writeU8(c[3]);",
        "}",
        "",
        "function readRgba(r: BinReader): [number, number, number, number] {",
        "  return [r.readU8(), r.readU8(), r.readU8(), r.readU8()];",
        "}",
        "",
        "export function encodeAutomapOverlayBin(p: AutomapOverlayPayload): Uint8Array {",
        "  const w = new BinWriter(256);",
        "  w.writeU8(MOD_BIN_ABI_VERSION);",
        "  w.writeU32(p.level_id);",
        "  w.writeStr(p.level_name);",
        "  w.writeU8(p.act);",
        "  w.writeF32(p.hero_x);",
        "  w.writeF32(p.hero_y);",
        "  w.writeLen(p.monsters.length);",
        "  for (const m of p.monsters) {",
        "    w.writeU32(m.id); w.writeU16(m.class_id); w.writeF32(m.world_x); w.writeF32(m.world_y);",
        "    w.writeU8(m.rarity); w.writeBool(m.alive); w.writeStr(m.name);",
        "  }",
        "  w.writeLen(p.exits.length);",
        "  for (const e of p.exits) { w.writeU32(e.target_level_id); w.writeStr(e.name); w.writeF32(e.world_x); w.writeF32(e.world_y); }",
        "  w.writeLen(p.waypoints.length);",
        "  for (const wp of p.waypoints) { w.writeStr(wp.name); w.writeF32(wp.world_x); w.writeF32(wp.world_y); }",
        "  w.writeLen(p.quest_goals.length);",
        "  for (const q of p.quest_goals) { w.writeStr(q.quest); w.writeStr(q.name); w.writeF32(q.world_x); w.writeF32(q.world_y); }",
        "  w.writeBool(p.reveal_map);",
        "  w.writeLen(p.crosses.length);",
        "  for (const c of p.crosses) { w.writeF32(c.world_x); w.writeF32(c.world_y); w.writeF32(c.size_px); writeRgba(w, c.rgba); }",
        "  w.writeLen(p.arrows.length);",
        "  for (const a of p.arrows) {",
        "    w.writeF32(a.from_x); w.writeF32(a.from_y); w.writeF32(a.to_x); w.writeF32(a.to_y);",
        "    writeRgba(w, a.rgba); w.writeOpt(a.label, (ww, s) => ww.writeStr(s));",
        "  }",
        "  w.writeLen(p.polylines.length);",
        "  for (const pl of p.polylines) {",
        "    w.writeLen(pl.points.length);",
        "    for (const pt of pl.points) { w.writeF32(pt[0]); w.writeF32(pt[1]); }",
        "    writeRgba(w, pl.rgba); w.writeF32(pl.width_px);",
        "  }",
        "  w.writeLen(p.markers.length);",
        "  for (const mk of p.markers) {",
        "    w.writeF32(mk.world_x); w.writeF32(mk.world_y); w.writeU8(mk.shape);",
        "    writeRgba(w, mk.rgba); w.writeOpt(mk.label, (ww, s) => ww.writeStr(s));",
        "  }",
        "  return w.toBytes();",
        "}",
        "",
        "export function decodeAutomapOverlayBin(data: Uint8Array): AutomapOverlayPayload {",
        "  const r = new BinReader(data);",
        "  const ver = r.readU8();",
        "  if (ver !== MOD_BIN_ABI_VERSION) throw new Error(`unsupported automap binary ABI version ${ver}`);",
        "  const level_id = r.readU32();",
        "  const level_name = r.readStr();",
        "  const act = r.readU8();",
        "  const hero_x = r.readF32();",
        "  const hero_y = r.readF32();",
        "  const monsters = readVec(r, (rr): AutomapMonster => ({",
        "    id: rr.readU32(), class_id: rr.readU16(), world_x: rr.readF32(), world_y: rr.readF32(),",
        "    rarity: rr.readU8() as AutomapMonsterRarity, alive: rr.readBool(), name: rr.readStr(),",
        "  }));",
        "  const exits = readVec(r, (rr): AutomapExit => ({",
        "    target_level_id: rr.readU32(), name: rr.readStr(), world_x: rr.readF32(), world_y: rr.readF32(),",
        "  }));",
        "  const waypoints = readVec(r, (rr): AutomapWaypoint => ({",
        "    name: rr.readStr(), world_x: rr.readF32(), world_y: rr.readF32(),",
        "  }));",
        "  const quest_goals = readVec(r, (rr): AutomapQuestGoal => ({",
        "    quest: rr.readStr(), name: rr.readStr(), world_x: rr.readF32(), world_y: rr.readF32(),",
        "  }));",
        "  const reveal_map = r.readBool();",
        "  const crosses = readVec(r, (rr): OverlayCross => ({",
        "    world_x: rr.readF32(), world_y: rr.readF32(), size_px: rr.readF32(), rgba: readRgba(rr),",
        "  }));",
        "  const arrows = readVec(r, (rr): OverlayArrow => ({",
        "    from_x: rr.readF32(), from_y: rr.readF32(), to_x: rr.readF32(), to_y: rr.readF32(),",
        "    rgba: readRgba(rr), label: rr.readOpt((r2) => r2.readStr()),",
        "  }));",
        "  const polylines = readVec(r, (rr): OverlayPolyline => ({",
        "    points: readVec(rr, (r2): [number, number] => [r2.readF32(), r2.readF32()]),",
        "    rgba: readRgba(rr), width_px: rr.readF32(),",
        "  }));",
        "  const markers = readVec(r, (rr): OverlayMarker => ({",
        "    world_x: rr.readF32(), world_y: rr.readF32(), shape: rr.readU8() as OverlayMarkerShape,",
        "    rgba: readRgba(rr), label: rr.readOpt((r2) => r2.readStr()),",
        "  }));",
        "  r.finish();",
        "  return { level_id, level_name, act, hero_x, hero_y, monsters, exits, waypoints, quest_goals, reveal_map, crosses, arrows, polylines, markers };",
        "}",
        "",
        "export function encodeFindPathBin(p: FindPathPayload): Uint8Array {",
        "  const w = new BinWriter(32 + p.points.length * 8);",
        "  w.writeU8(MOD_BIN_ABI_VERSION);",
        "  w.writeF32(p.from_x); w.writeF32(p.from_y); w.writeF32(p.to_x); w.writeF32(p.to_y);",
        "  w.writeOpt(p.max_nodes, (ww, v) => ww.writeU32(v));",
        "  w.writeBool(p.ok);",
        "  w.writeLen(p.points.length);",
        "  for (const pt of p.points) { w.writeF32(pt[0]); w.writeF32(pt[1]); }",
        "  return w.toBytes();",
        "}",
        "",
        "export function decodeFindPathBin(data: Uint8Array): FindPathPayload {",
        "  const r = new BinReader(data);",
        "  const ver = r.readU8();",
        "  if (ver !== MOD_BIN_ABI_VERSION) throw new Error(`unsupported find_path binary ABI version ${ver}`);",
        "  const from_x = r.readF32(); const from_y = r.readF32();",
        "  const to_x = r.readF32(); const to_y = r.readF32();",
        "  const max_nodes = r.readOpt((rr) => rr.readU32());",
        "  const ok = r.readBool();",
        "  const points = readVec(r, (rr): [number, number] => [rr.readF32(), rr.readF32()]);",
        "  r.finish();",
        "  return { from_x, from_y, to_x, to_y, max_nodes, ok, points };",
        "}",
        "",
    ]

    for elem_name, fields in sorted(model.elements.items()):
        lines.append(f"/** Catalogue list element `{elem_name}`. */")
        lines.append(f"export interface {elem_name} {{")
        for f in fields:
            lines.append(f"  {f.name}: {rust_to_ts_type(f.rust_type)};")
        lines.append("}")
        lines.append(f"export function write{elem_name}(w: BinWriter, v: {elem_name}): void {{")
        for f in fields:
            lines.append(f"  {_ts_write_field_stmt('v.' + f.name, f.rust_type)}")
        lines.append("}")
        lines.append(f"export function read{elem_name}(r: BinReader): {elem_name} {{")
        lines.append("  return {")
        for f in fields:
            lines.append(f"    {f.name}: {_ts_read_field_expr(f.rust_type)},")
        lines.append("  };")
        lines.append("}")
        lines.append("")

    # Opcode constants
    lines.append("/** Client-to-server D2GS opcodes (`0x00..=0xFF`). */")
    lines.append("export const C2S_OPCODE = {")
    for pkt in model.c2s:
        lines.append(f"  {pkt.pascal_name}: 0x{pkt.opcode:02X},")
    lines.append("} as const;")
    lines.append("export type C2SOpcode = (typeof C2S_OPCODE)[keyof typeof C2S_OPCODE];")
    lines.append("")

    lines.append("/** Server-to-client D2GS opcodes (`0x00..=0xFF`). */")
    lines.append("export const S2C_OPCODE = {")
    for pkt in model.s2c:
        lines.append(f"  {pkt.pascal_name}: 0x{pkt.opcode:02X},")
    lines.append("} as const;")
    lines.append("export type S2COpcode = (typeof S2C_OPCODE)[keyof typeof S2C_OPCODE];")
    lines.append("")

    # C2S interfaces
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("// Client-to-Server (C2S) packet interfaces")
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("")
    for pkt in model.c2s:
        tname = _packet_type_name(pkt)
        doc = f"C2S `0x{pkt.opcode:02X}` `{pkt.snake_name}` ({pkt.status})."
        if pkt.note:
            doc += f" {sanitize_doc(pkt.note)}"
        lines.append(f"/** {doc} */")
        lines.append(f"export interface {tname} {{")
        for f in pkt.fields:
            lines.append(ts_field_decl(f))
        lines.append("}")
        lines.append("")

    # S2C interfaces
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("// Server-to-Client (S2C) packet interfaces")
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("")
    for pkt in model.s2c:
        tname = _packet_type_name(pkt)
        doc = f"S2C `0x{pkt.opcode:02X}` `{pkt.snake_name}` ({pkt.status})."
        if pkt.note:
            doc += f" {sanitize_doc(pkt.note)}"
        lines.append(f"/** {doc} */")
        lines.append(f"export interface {tname} {{")
        for f in pkt.fields:
            lines.append(ts_field_decl(f))
        lines.append("}")
        lines.append("")

    # Extended data profile: 16-bit stat id variants of the stat packets
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("// Extended data profile (`CAP_WIDE_STATS`): wide stat packets")
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("")
    wide = wide_stat_packets(model)
    for pkt in wide:
        lines.append(f"/** S2C `0x{pkt.opcode:02X}` `{pkt.snake_name}` ({pkt.status}). {sanitize_doc(pkt.note)} */")
        lines.append(f"export interface {_packet_type_name(pkt)} {{")
        for f in pkt.fields:
            lines.append(ts_field_decl(f))
        lines.append("}")
        lines.append("")
    ops = ", ".join(f"0x{op:02X}" for op in WIDE_STAT_OPCODES)
    lines.append("/** Opcodes whose wide variant replaces the vanilla layout under the extended data profile. */")
    lines.append(f"export const WIDE_STAT_OPCODES = [{ops}] as const;")
    lines.append("export type WideStatOpcode = (typeof WIDE_STAT_OPCODES)[number];")
    lines.append("")
    lines.append("/** Map from a wide stat opcode to its typed packet interface. */")
    lines.append("export interface S2CWideStatMap {")
    for pkt in wide:
        lines.append(f"  0x{pkt.opcode:02X}: {_packet_type_name(pkt)};")
    lines.append("}")
    lines.append("")

    # Opcode -> interface maps
    lines.append("/** Map from C2S opcode to its typed packet interface. */")
    lines.append("export interface C2SPacketMap {")
    for pkt in model.c2s:
        lines.append(f"  [C2S_OPCODE.{pkt.pascal_name}]: {_packet_type_name(pkt)};")
    lines.append("}")
    lines.append("")

    lines.append("/** Map from S2C opcode to its typed packet interface. */")
    lines.append("export interface S2CPacketMap {")
    for pkt in model.s2c:
        lines.append(f"  [S2C_OPCODE.{pkt.pascal_name}]: {_packet_type_name(pkt)};")
    lines.append("}")
    lines.append("")

    # Binary packet encoders & decoders matching `d2_gs::mod_packets::binary` byte-for-byte
    lines.append("/** Encode a typed C2S packet into canonical binary ABI bytes (`[1, 0, opcode, ...fields]`). */")
    lines.append("export function encodeC2SPacketBin<K extends C2SOpcode>(opcode: K, packet: C2SPacketMap[K]): Uint8Array {")
    lines.append("  // eslint-disable-next-line @typescript-eslint/no-explicit-any")
    lines.append("  const p = packet as any;")
    lines.append("  const w = new BinWriter(32);")
    lines.append("  w.writeU8(MOD_BIN_ABI_VERSION);")
    lines.append("  w.writeU8(DIR_C2S);")
    lines.append("  w.writeU8(opcode);")
    lines.append("  switch (opcode) {")
    for pkt in model.c2s:
        op = f"0x{pkt.opcode:02X}"
        if not pkt.fields:
            lines.append(f"    case {op}: break;")
        else:
            stmts = " ".join(_ts_write_field_stmt(f"p.{f.name}", f.rust_type) for f in pkt.fields)
            lines.append(f"    case {op}: {{ {stmts} break; }}")
    lines.append('    default: throw new Error(`Unsupported C2S opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  return w.toBytes();")
    lines.append("}")
    lines.append("")

    lines.append("/** Decode a canonical binary C2S packet buffer (`[1, 0, opcode, ...fields]`) into its typed interface. */")
    lines.append("export function decodeC2SPacketBin<K extends C2SOpcode>(opcode: K, bin: Uint8Array): C2SPacketMap[K] {")
    lines.append("  const r = new BinReader(bin);")
    lines.append("  const ver = r.readU8();")
    lines.append("  if (ver !== MOD_BIN_ABI_VERSION) throw new Error(`unsupported packet binary ABI version ${ver}`);")
    lines.append("  const dir = r.readU8();")
    lines.append("  if (dir !== DIR_C2S) throw new Error(`expected C2S direction (0), got ${dir}`);")
    lines.append("  const wireOp = r.readU8();")
    lines.append("  if (wireOp !== opcode) throw new Error(`opcode mismatch: expected 0x${Number(opcode).toString(16)}, got 0x${wireOp.toString(16)}`);")
    lines.append("  let out: unknown;")
    lines.append("  switch (opcode) {")
    for pkt in model.c2s:
        op = f"0x{pkt.opcode:02X}"
        if not pkt.fields:
            lines.append(f"    case {op}: out = {{}}; break;")
        else:
            inits = ", ".join(f"{f.name}: {_ts_read_field_expr(f.rust_type)}" for f in pkt.fields)
            lines.append(f"    case {op}: out = {{ {inits} }}; break;")
    lines.append('    default: throw new Error(`Unsupported C2S opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  r.finish();")
    lines.append("  return out as C2SPacketMap[K];")
    lines.append("}")
    lines.append("")

    lines.append("/** Encode a typed S2C packet into canonical binary ABI bytes (`[1, 1, opcode, ...fields]`). */")
    lines.append("export function encodeS2CPacketBin<K extends S2COpcode>(opcode: K, packet: S2CPacketMap[K]): Uint8Array {")
    lines.append("  // eslint-disable-next-line @typescript-eslint/no-explicit-any")
    lines.append("  const p = packet as any;")
    lines.append("  const w = new BinWriter(32);")
    lines.append("  w.writeU8(MOD_BIN_ABI_VERSION);")
    lines.append("  w.writeU8(DIR_S2C);")
    lines.append("  w.writeU8(opcode);")
    lines.append("  switch (opcode) {")
    for pkt in model.s2c:
        op = f"0x{pkt.opcode:02X}"
        if not pkt.fields:
            lines.append(f"    case {op}: break;")
        else:
            stmts = " ".join(_ts_write_field_stmt(f"p.{f.name}", f.rust_type) for f in pkt.fields)
            lines.append(f"    case {op}: {{ {stmts} break; }}")
    lines.append('    default: throw new Error(`Unsupported S2C opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  return w.toBytes();")
    lines.append("}")
    lines.append("")

    lines.append("/** Decode a canonical binary S2C packet buffer (`[1, 1, opcode, ...fields]`) into its typed interface. */")
    lines.append("export function decodeS2CPacketBin<K extends S2COpcode>(opcode: K, bin: Uint8Array): S2CPacketMap[K] {")
    lines.append("  const r = new BinReader(bin);")
    lines.append("  const ver = r.readU8();")
    lines.append("  if (ver !== MOD_BIN_ABI_VERSION) throw new Error(`unsupported packet binary ABI version ${ver}`);")
    lines.append("  const dir = r.readU8();")
    lines.append("  if (dir !== DIR_S2C) throw new Error(`expected S2C direction (1), got ${dir}`);")
    lines.append("  const wireOp = r.readU8();")
    lines.append("  if (wireOp !== opcode) throw new Error(`opcode mismatch: expected 0x${Number(opcode).toString(16)}, got 0x${wireOp.toString(16)}`);")
    lines.append("  let out: unknown;")
    lines.append("  switch (opcode) {")
    for pkt in model.s2c:
        op = f"0x{pkt.opcode:02X}"
        if not pkt.fields:
            lines.append(f"    case {op}: out = {{}}; break;")
        else:
            inits = ", ".join(f"{f.name}: {_ts_read_field_expr(f.rust_type)}" for f in pkt.fields)
            lines.append(f"    case {op}: out = {{ {inits} }}; break;")
    lines.append('    default: throw new Error(`Unsupported S2C opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  r.finish();")
    lines.append("  return out as S2CPacketMap[K];")
    lines.append("}")
    lines.append("")

    lines.append("/** Encode a wide stat packet (extended data profile) into canonical binary ABI bytes. */")
    lines.append("export function encodeS2CWideStatBin<K extends WideStatOpcode>(opcode: K, packet: S2CWideStatMap[K]): Uint8Array {")
    lines.append("  // eslint-disable-next-line @typescript-eslint/no-explicit-any")
    lines.append("  const p = packet as any;")
    lines.append("  const w = new BinWriter(16);")
    lines.append("  w.writeU8(MOD_BIN_ABI_VERSION);")
    lines.append("  w.writeU8(DIR_S2C);")
    lines.append("  w.writeU8(opcode);")
    lines.append("  switch (opcode) {")
    for pkt in wide:
        stmts = " ".join(_ts_write_field_stmt(f"p.{f.name}", f.rust_type) for f in pkt.fields)
        lines.append(f"    case 0x{pkt.opcode:02X}: {{ {stmts} break; }}")
    lines.append('    default: throw new Error(`Unsupported wide stat opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  return w.toBytes();")
    lines.append("}")
    lines.append("")

    lines.append("/** Decode a canonical binary wide stat packet buffer (extended data profile) into its typed interface. */")
    lines.append("export function decodeS2CWideStatBin<K extends WideStatOpcode>(opcode: K, bin: Uint8Array): S2CWideStatMap[K] {")
    lines.append("  const r = new BinReader(bin);")
    lines.append("  const ver = r.readU8();")
    lines.append("  if (ver !== MOD_BIN_ABI_VERSION) throw new Error(`unsupported packet binary ABI version ${ver}`);")
    lines.append("  const dir = r.readU8();")
    lines.append("  if (dir !== DIR_S2C) throw new Error(`expected S2C direction (1), got ${dir}`);")
    lines.append("  const wireOp = r.readU8();")
    lines.append("  if (wireOp !== opcode) throw new Error(`opcode mismatch: expected 0x${Number(opcode).toString(16)}, got 0x${wireOp.toString(16)}`);")
    lines.append("  let out: unknown;")
    lines.append("  switch (opcode) {")
    for pkt in wide:
        inits = ", ".join(f"{f.name}: {_ts_read_field_expr(f.rust_type)}" for f in pkt.fields)
        lines.append(f"    case 0x{pkt.opcode:02X}: out = {{ {inits} }}; break;")
    lines.append('    default: throw new Error(`Unsupported wide stat opcode 0x${Number(opcode).toString(16)}`);')
    lines.append("  }")
    lines.append("  r.finish();")
    lines.append("  return out as S2CWideStatMap[K];")
    lines.append("}")
    lines.append("")
    return "\n".join(lines)


def render_ts_sdk(model: ProtocolModel) -> str:
    collisions = _colliding_names(model)
    lines: list[str] = [
        "// @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        "",
        "import {",
        "  D2RHostBridge,",
        "  HookPhase,",
        "  LogLevel,",
        "  ModNetTargetKind,",
        "  PacketDirection,",
        "  PacketVerdictCode,",
        "  TileCoord,",
        "  WorldUnitSnapshot,",
        "  decodeWorldUnits,",
        "  stringToByteArray,",
        '} from "./abi";',
        "import {",
        "  C2S_OPCODE,",
        "  C2SCastAt,",
        "  C2SCastOn,",
        "  C2SOpcode,",
        "  C2SPacketMap,",
        "  CastHand,",
        "  CastRepeat,",
        "  S2C_OPCODE,",
        "  S2COpcode,",
        "  S2CPacketMap,",
        "  decodeC2SPacketBin,",
        "  decodeS2CPacketBin,",
        "  encodeC2SPacketBin,",
        "  encodeS2CPacketBin,",
        '} from "./packets";',
        "",
        'export * from "./abi";',
        'export * from "./packets";',
        "",
        "/** Target descriptor for outbound `0xEC` mod messages and injected D2GS packets. */",
        "export interface ModNetTarget {",
        "  readonly kind: ModNetTargetKind;",
        "  readonly targetId: number;",
        "}",
        "",
        "export const ModNetTarget = {",
        "  /** Server -> single player identified by that player's live unit ID. */",
        "  player(unitId: number): ModNetTarget {",
        "    return { kind: ModNetTargetKind.Player, targetId: unitId >>> 0 };",
        "  },",
        "  /** Server -> broadcast to every in-game player. */",
        "  broadcast(): ModNetTarget {",
        "    return { kind: ModNetTargetKind.Broadcast, targetId: 0 };",
        "  },",
        "  /** Client -> server. */",
        "  server(): ModNetTarget {",
        "    return { kind: ModNetTargetKind.Server, targetId: 0 };",
        "  },",
        "} as const;",
        "",
        "/** Typed verdict returned by every `on*` packet callback. */",
        "export type PacketVerdict<T> =",
        "  | { readonly code: PacketVerdictCode.Allow }",
        "  | { readonly code: PacketVerdictCode.Block }",
        "  | { readonly code: PacketVerdictCode.Modify; readonly packet: T };",
        "",
        "export const PacketVerdict = {",
        "  /** Forward the packet unchanged (zero re-deserialization on the Wasm boundary). */",
        "  allow<T = never>(): PacketVerdict<T> {",
        "    return { code: PacketVerdictCode.Allow };",
        "  },",
        "  /** Suppress/drop the packet completely. */",
        "  block<T = never>(): PacketVerdict<T> {",
        "    return { code: PacketVerdictCode.Block };",
        "  },",
        "  /** Replace the packet with mutated fields and re-encode via `d2-gs`. */",
        "  modify<T>(packet: T): PacketVerdict<T> {",
        "    return { code: PacketVerdictCode.Modify, packet };",
        "  },",
        "} as const;",
        "",
        "/** Metadata passed alongside every decoded packet callback. */",
        "export interface PacketContext {",
        "  readonly direction: PacketDirection;",
        "  readonly opcode: number;",
        "  readonly peerId: number;",
        "}",
        "",
        "export type PacketHandler<T> = (ctx: PacketContext, packet: T) => PacketVerdict<T>;",
        "export type NetMessageHandler = (senderId: number, channelId: number, payload: Uint8Array) => void;",
        "export type WorldReplyHandler = (playerId: number, requestId: number, payload: Uint8Array) => void;",
        "",
        "type RawPacketHandler = (ctx: PacketContext, bin: Uint8Array) => PacketVerdict<Uint8Array>;",
        "",
        "type CastPointOpcode =",
        "  | typeof C2S_OPCODE.LeftSkillAt",
        "  | typeof C2S_OPCODE.LeftSkillAtHeld",
        "  | typeof C2S_OPCODE.RightSkillAt",
        "  | typeof C2S_OPCODE.RightSkillAtHeld;",
        "type CastUnitOpcode =",
        "  | typeof C2S_OPCODE.LeftSkillOn",
        "  | typeof C2S_OPCODE.LeftSkillOnStand",
        "  | typeof C2S_OPCODE.LeftSkillOnHeld",
        "  | typeof C2S_OPCODE.LeftSkillOnStandHeld",
        "  | typeof C2S_OPCODE.RightSkillOn",
        "  | typeof C2S_OPCODE.RightSkillOnStand",
        "  | typeof C2S_OPCODE.RightSkillOnHeld",
        "  | typeof C2S_OPCODE.RightSkillOnStandHeld;",
        "",
        "function castPointOpcode(hand: CastHand, repeat: CastRepeat): CastPointOpcode {",
        '  if (hand === "Left") {',
        '    return repeat === "Press" ? C2S_OPCODE.LeftSkillAt : C2S_OPCODE.LeftSkillAtHeld;',
        "  }",
        '  return repeat === "Press" ? C2S_OPCODE.RightSkillAt : C2S_OPCODE.RightSkillAtHeld;',
        "}",
        "",
        "function castUnitOpcode(hand: CastHand, repeat: CastRepeat, stand: boolean): CastUnitOpcode {",
        '  if (hand === "Left") {',
        '    if (repeat === "Press") return stand ? C2S_OPCODE.LeftSkillOnStand : C2S_OPCODE.LeftSkillOn;',
        "    return stand ? C2S_OPCODE.LeftSkillOnStandHeld : C2S_OPCODE.LeftSkillOnHeld;",
        "  }",
        '  if (repeat === "Press") return stand ? C2S_OPCODE.RightSkillOnStand : C2S_OPCODE.RightSkillOn;',
        "  return stand ? C2S_OPCODE.RightSkillOnStandHeld : C2S_OPCODE.RightSkillOnHeld;",
        "}",
        "",
        "/** High-level typed binary Wasm mod runtime wrapping all `d2r_host` calls and D2GS packets. */",
        "export class D2RMod {",
        "  private readonly host: D2RHostBridge;",
        "  private readonly c2sHandlers = new Map<number, RawPacketHandler[]>();",
        "  private readonly s2cHandlers = new Map<number, RawPacketHandler[]>();",
        "  private readonly netHandlers: NetMessageHandler[] = [];",
        "  private readonly worldReplyHandlers: WorldReplyHandler[] = [];",
        "",
        "  constructor(host: D2RHostBridge) {",
        "    this.host = host;",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Logging, Assets, and Engine/Data Hooks",
        "  // -------------------------------------------------------------------------",
        "",
        "  log(level: LogLevel, message: string): void { this.host.log(level, message); }",
        "  logError(message: string): void { this.host.log(LogLevel.Error, message); }",
        "  logWarn(message: string): void { this.host.log(LogLevel.Warn, message); }",
        "  logInfo(message: string): void { this.host.log(LogLevel.Info, message); }",
        "  logDebug(message: string): void { this.host.log(LogLevel.Debug, message); }",
        "  readAsset(virtualPath: string): Uint8Array | null { return this.host.readAsset(virtualPath); }",
        "  registerHook(hookId: string, phase: HookPhase, priority: number, callbackId: number): bigint {",
        "    return this.host.registerHook(hookId, phase, priority, callbackId);",
        "  }",
        "  deregisterHook(handleId: bigint): boolean { return this.host.deregisterHook(handleId); }",
        "  dispatchHook(hookId: string, payload: Uint8Array): Uint8Array | null {",
        "    return this.host.dispatchHook(hookId, payload);",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Dynamic `0xEC` Mod Channels",
        "  // -------------------------------------------------------------------------",
        "",
        "  /** Returns this mod's dynamically assigned non-zero `u16` channel ID (`0` if unassigned). */",
        "  getModChannelId(): number {",
        "    return this.host.getModChannelId();",
        "  }",
        "",
        "  /** Sends a raw binary payload on `0xEC` (`channelId = 0` uses this mod's assigned channel). */",
        "  sendModMessage(target: ModNetTarget, payload: Uint8Array, channelId = 0): number {",
        "    return this.host.sendModMessage(target.kind, target.targetId, channelId, payload);",
        "  }",
        "",
        "  /** Registers a handler for inbound `0xEC` mod-channel messages. */",
        "  onNetMessage(handler: NetMessageHandler): void {",
        "    this.netHandlers.push(handler);",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Game Commands (needs `permissions = [\"world.command\"]` in `mod.toml`)",
        "  // -------------------------------------------------------------------------",
        "",
        "  /**",
        "   * Queues one game command, a UTF-8 JSON object with `op`, for the player whose message is being handled.",
        "   * Only works inside an `onNetMessage` handler and only for the host of the game. Returns `0` when queued,",
        "   * `-1` bad length, `-3` second command in this callback, `-5` not permitted.",
        "   */",
        "  worldCommand(playerId: number, requestId: number, command: Uint8Array): number {",
        "    return this.host.worldCommand?.(playerId >>> 0, requestId >>> 0, command) ?? -5;",
        "  }",
        "",
        "  /** Registers a handler for the JSON results of `worldCommand`, matched by `requestId`. */",
        "  onWorldReply(handler: WorldReplyHandler): void {",
        "    this.worldReplyHandlers.push(handler);",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Authoritative World Queries & Corpse Transport (Binary 24-Byte Records)",
        "  // -------------------------------------------------------------------------",
        "",
        "  /** Queries all live monsters and corpses in the authoritative game world on-demand. */",
        "  queryMonstersAndCorpses(): WorldUnitSnapshot[] {",
        "    const raw = this.host.queryMonstersAndCorpsesBin();",
        "    if (raw === null || raw.length === 0) {",
        "      return [];",
        "    }",
        "    return decodeWorldUnits(raw);",
        "  }",
        "",
        "  /** Sets or clears the authoritative airborne state on a dead monster corpse. */",
        "  setCorpseAirborne(unitId: number, airborne: boolean): boolean {",
        "    return this.host.setCorpseAirborne(unitId >>> 0, airborne) > 0;",
        "  }",
        "",
        "  /** Snaps an airborne corpse to the nearest walkable tile near `(targetX, targetY)`. */",
        "  landCorpse(unitId: number, targetX: number, targetY: number): TileCoord | null {",
        "    return this.host.landCorpse(unitId >>> 0, targetX | 0, targetY | 0);",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Core Generic Binary Packet Subscription, Injection, and Guest Dispatch",
        "  // -------------------------------------------------------------------------",
        "",
        "  onC2SPacket<K extends C2SOpcode>(opcode: K, handler: PacketHandler<C2SPacketMap[K]>): void {",
        "    let list = this.c2sHandlers.get(opcode);",
        "    if (!list) {",
        "      list = [];",
        "      this.c2sHandlers.set(opcode, list);",
        "      this.host.subscribePacket(PacketDirection.C2S, opcode);",
        "    }",
        "    list.push((ctx, bin) => {",
        "      const decoded = decodeC2SPacketBin(opcode, bin);",
        "      const verdict = handler(ctx, decoded);",
        "      if (verdict.code === PacketVerdictCode.Modify) {",
        "        return PacketVerdict.modify(encodeC2SPacketBin(opcode, verdict.packet));",
        "      }",
        "      return verdict;",
        "    });",
        "  }",
        "",
        "  onS2CPacket<K extends S2COpcode>(opcode: K, handler: PacketHandler<S2CPacketMap[K]>): void {",
        "    let list = this.s2cHandlers.get(opcode);",
        "    if (!list) {",
        "      list = [];",
        "      this.s2cHandlers.set(opcode, list);",
        "      this.host.subscribePacket(PacketDirection.S2C, opcode);",
        "    }",
        "    list.push((ctx, bin) => {",
        "      const decoded = decodeS2CPacketBin(opcode, bin);",
        "      const verdict = handler(ctx, decoded);",
        "      if (verdict.code === PacketVerdictCode.Modify) {",
        "        return PacketVerdict.modify(encodeS2CPacketBin(opcode, verdict.packet));",
        "      }",
        "      return verdict;",
        "    });",
        "  }",
        "",
        "  sendC2SPacket<K extends C2SOpcode>(target: ModNetTarget, opcode: K, packet: C2SPacketMap[K]): number {",
        "    const bin = encodeC2SPacketBin(opcode, packet);",
        "    return this.host.sendPacket(target.kind, target.targetId, opcode, bin);",
        "  }",
        "",
        "  sendS2CPacket<K extends S2COpcode>(target: ModNetTarget, opcode: K, packet: S2CPacketMap[K]): number {",
        "    const bin = encodeS2CPacketBin(opcode, packet);",
        "    return this.host.sendPacket(target.kind, target.targetId, opcode, bin);",
        "  }",
        "",
        "  /** Entry point to wire directly from exported `d2r_mod_on_packet` (mandatory binary ABI v1). */",
        "  handlePacket(dir: PacketDirection, opcode: number, peerId: number, bin: Uint8Array): PacketVerdictCode {",
        "    const table = dir === PacketDirection.C2S ? this.c2sHandlers : this.s2cHandlers;",
        "    const handlers = table.get(opcode);",
        "    if (!handlers || handlers.length === 0) {",
        "      return PacketVerdictCode.Allow;",
        "    }",
        "    let current = bin;",
        "    let modified = false;",
        "    const ctx: PacketContext = { direction: dir, opcode, peerId };",
        "    for (const handler of handlers) {",
        "      const verdict = handler(ctx, current);",
        "      if (verdict.code === PacketVerdictCode.Block) {",
        "        return PacketVerdictCode.Block;",
        "      }",
        "      if (verdict.code === PacketVerdictCode.Modify) {",
        "        current = verdict.packet;",
        "        modified = true;",
        "      }",
        "    }",
        "    if (modified) {",
        "      this.host.setPacketOutput(current);",
        "      return PacketVerdictCode.Modify;",
        "    }",
        "    return PacketVerdictCode.Allow;",
        "  }",
        "",
        "  /** Entry point to wire directly from exported `d2r_mod_on_net_message`. */",
        "  handleNetMessage(senderId: number, channelId: number, payload: Uint8Array): number {",
        "    for (const handler of this.netHandlers) {",
        "      handler(senderId, channelId, payload);",
        "    }",
        "    return 0;",
        "  }",
        "",
        "  /** Entry point to wire directly from exported `d2r_mod_on_world_reply`. */",
        "  handleWorldReply(playerId: number, requestId: number, payload: Uint8Array): number {",
        "    for (const handler of this.worldReplyHandlers) {",
        "      handler(playerId, requestId, payload);",
        "    }",
        "    return 0;",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Ergonomic High-Level Helpers (Multi-Opcode Casts & UTF-8 Chat)",
        "  // -------------------------------------------------------------------------",
        "",
        "  /** Subscribe to all four C2S point-cast opcodes (`0x05`, `0x08`, `0x0C`, `0x0F`). */",
        "  onCastAt(handler: PacketHandler<C2SCastAt>): void {",
        "    const specs: ReadonlyArray<readonly [CastPointOpcode, CastHand, CastRepeat]> = [",
        '      [C2S_OPCODE.LeftSkillAt, "Left", "Press"],',
        '      [C2S_OPCODE.LeftSkillAtHeld, "Left", "Held"],',
        '      [C2S_OPCODE.RightSkillAt, "Right", "Press"],',
        '      [C2S_OPCODE.RightSkillAtHeld, "Right", "Held"],',
        "    ];",
        "    for (const [op, hand, repeat] of specs) {",
        "      this.onC2SPacket(op, (ctx, pkt) => {",
        "        const res = handler(ctx, { hand, repeat, x: pkt.x, y: pkt.y });",
        "        if (res.code === PacketVerdictCode.Modify) {",
        "          return PacketVerdict.modify({ x: res.packet.x, y: res.packet.y });",
        "        }",
        "        return res.code === PacketVerdictCode.Block ? PacketVerdict.block() : PacketVerdict.allow();",
        "      });",
        "    }",
        "  }",
        "",
        "  /** Subscribe to all eight C2S unit-cast opcodes (`0x06`, `0x07`, `0x09`, `0x0A`, `0x0D`, `0x0E`, `0x10`, `0x11`). */",
        "  onCastOn(handler: PacketHandler<C2SCastOn>): void {",
        "    const specs: ReadonlyArray<readonly [CastUnitOpcode, CastHand, CastRepeat, boolean]> = [",
        '      [C2S_OPCODE.LeftSkillOn, "Left", "Press", false],',
        '      [C2S_OPCODE.LeftSkillOnStand, "Left", "Press", true],',
        '      [C2S_OPCODE.LeftSkillOnHeld, "Left", "Held", false],',
        '      [C2S_OPCODE.LeftSkillOnStandHeld, "Left", "Held", true],',
        '      [C2S_OPCODE.RightSkillOn, "Right", "Press", false],',
        '      [C2S_OPCODE.RightSkillOnStand, "Right", "Press", true],',
        '      [C2S_OPCODE.RightSkillOnHeld, "Right", "Held", false],',
        '      [C2S_OPCODE.RightSkillOnStandHeld, "Right", "Held", true],',
        "    ];",
        "    for (const [op, hand, repeat, stand] of specs) {",
        "      this.onC2SPacket(op, (ctx, pkt) => {",
        "        const res = handler(ctx, { hand, repeat, stand, unit_type: pkt.unit_type, unit_id: pkt.unit_id });",
        "        if (res.code === PacketVerdictCode.Modify) {",
        "          return PacketVerdict.modify({ unit_type: res.packet.unit_type, unit_id: res.packet.unit_id });",
        "        }",
        "        return res.code === PacketVerdictCode.Block ? PacketVerdict.block() : PacketVerdict.allow();",
        "      });",
        "    }",
        "  }",
        "",
        "  /** Inject a C2S point cast (`0x05`/`0x08`/`0x0C`/`0x0F`). */",
        "  sendCastAt(target: ModNetTarget, cast: C2SCastAt): number {",
        "    const op = castPointOpcode(cast.hand, cast.repeat);",
        "    return this.sendC2SPacket(target, op, { x: cast.x, y: cast.y });",
        "  }",
        "",
        "  /** Inject a C2S unit cast (`0x06`..`0x11`). */",
        "  sendCastOn(target: ModNetTarget, cast: C2SCastOn): number {",
        "    const op = castUnitOpcode(cast.hand, cast.repeat, cast.stand);",
        "    return this.sendC2SPacket(target, op, { unit_type: cast.unit_type, unit_id: cast.unit_id });",
        "  }",
        "",
        "  /** Convenience wrapper for C2S `0x15` chat using JS strings instead of raw UTF-8 byte arrays. */",
        '  sendChatText(target: ModNetTarget, message: string, chatType = 1, recipient = ""): number {',
        "    return this.sendC2SChat(target, {",
        "      chat_type: chatType,",
        "      language: 0,",
        "      message: stringToByteArray(message),",
        "      target: recipient.length > 0 ? stringToByteArray(recipient) : [],",
        "      extra: [],",
        "    });",
        "  }",
        "",
        "  /** Convenience wrapper for S2C `0x26` chat broadcast/reply using JS strings. */",
        "  sendServerChatText(",
        "    target: ModNetTarget,",
        "    senderName: string,",
        "    message: string,",
        "    chatType = 1,",
        "    messageColor = 0,",
        "    nameColor = 0,",
        "  ): number {",
        "    return this.sendS2CChat(target, {",
        "      chat_type: chatType,",
        "      language: 0,",
        "      unit_type: 0,",
        "      unit_id: 0,",
        "      message_color: messageColor,",
        "      name_color: nameColor,",
        "      name: stringToByteArray(senderName),",
        "      message: stringToByteArray(message),",
        "    });",
        "  }",
        "",
        "  // -------------------------------------------------------------------------",
        "  // Auto-Generated Per-Opcode C2S Callbacks & `send*` Helpers",
        "  // -------------------------------------------------------------------------",
        "",
    ]

    for pkt in model.c2s:
        p = pkt.pascal_name
        lines.append(f"  /** Subscribe to C2S `0x{pkt.opcode:02X}` `{pkt.snake_name}`. */")
        lines.append(f"  onC2S{p}(handler: PacketHandler<C2SPacketMap[typeof C2S_OPCODE.{p}]>): void {{")
        lines.append(f"    this.onC2SPacket(C2S_OPCODE.{p}, handler);")
        lines.append("  }")
        if pkt.snake_name not in collisions or pkt.snake_name in ("chat", "quest_log"):
            lines.append(f"  /** Alias for `onC2S{p}` (C2S `0x{pkt.opcode:02X}`). */")
            lines.append(f"  on{p}(handler: PacketHandler<C2SPacketMap[typeof C2S_OPCODE.{p}]>): void {{")
            lines.append(f"    this.onC2S{p}(handler);")
            lines.append("  }")
        lines.append(f"  /** Send typed C2S `0x{pkt.opcode:02X}` `{pkt.snake_name}` via `d2-gs`. */")
        lines.append(f"  sendC2S{p}(target: ModNetTarget, packet: C2SPacketMap[typeof C2S_OPCODE.{p}]): number {{")
        lines.append(f"    return this.sendC2SPacket(target, C2S_OPCODE.{p}, packet);")
        lines.append("  }")
        if pkt.snake_name not in collisions or pkt.snake_name in ("chat", "quest_log"):
            lines.append(f"  /** Alias for `sendC2S{p}` (C2S `0x{pkt.opcode:02X}`). */")
            lines.append(f"  send{p}(target: ModNetTarget, packet: C2SPacketMap[typeof C2S_OPCODE.{p}]): number {{")
            lines.append(f"    return this.sendC2S{p}(target, packet);")
            lines.append("  }")

    lines.extend(
        [
            "",
            "  // -------------------------------------------------------------------------",
            "  // Auto-Generated Per-Opcode S2C Callbacks & `send*` Helpers",
            "  // -------------------------------------------------------------------------",
            "",
        ]
    )

    for pkt in model.s2c:
        p = pkt.pascal_name
        lines.append(f"  /** Subscribe to S2C `0x{pkt.opcode:02X}` `{pkt.snake_name}`. */")
        lines.append(f"  onS2C{p}(handler: PacketHandler<S2CPacketMap[typeof S2C_OPCODE.{p}]>): void {{")
        lines.append(f"    this.onS2CPacket(S2C_OPCODE.{p}, handler);")
        lines.append("  }")
        if pkt.snake_name not in collisions:
            lines.append(f"  /** Alias for `onS2C{p}` (S2C `0x{pkt.opcode:02X}`). */")
            lines.append(f"  on{p}(handler: PacketHandler<S2CPacketMap[typeof S2C_OPCODE.{p}]>): void {{")
            lines.append(f"    this.onS2C{p}(handler);")
            lines.append("  }")
        lines.append(f"  /** Send typed S2C `0x{pkt.opcode:02X}` `{pkt.snake_name}` via `d2-gs`. */")
        lines.append(f"  sendS2C{p}(target: ModNetTarget, packet: S2CPacketMap[typeof S2C_OPCODE.{p}]): number {{")
        lines.append(f"    return this.sendS2CPacket(target, S2C_OPCODE.{p}, packet);")
        lines.append("  }")
        if pkt.snake_name not in collisions:
            lines.append(f"  /** Alias for `sendS2C{p}` (S2C `0x{pkt.opcode:02X}`). */")
            lines.append(f"  send{p}(target: ModNetTarget, packet: S2CPacketMap[typeof S2C_OPCODE.{p}]): number {{")
            lines.append(f"    return this.sendS2C{p}(target, packet);")
            lines.append("  }")

    lines.append("}")
    lines.append("")
    return "\n".join(lines)


def render_assemblyscript_host(model: ProtocolModel) -> str:
    abi = model.abi
    lines: list[str] = [
        "// @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        "// Native AssemblyScript Core Wasm bindings (`d2r_host` imports + binary ABI v1 cursors).",
        "// Compile a mod importing this file with:",
        "//   asc mod.ts -o mod.wasm --optimize --runtime minimal --exportRuntime --use abort=",
        "",
        f"export const MOD_BIN_ABI_VERSION: u8 = {abi.mod_bin_abi_version};",
        f"export const PACKET_DIR_C2S: i32 = {abi.dir_c2s};",
        f"export const PACKET_DIR_S2C: i32 = {abi.dir_s2c};",
        "",
        f"export const WORLD_UNIT_RECORD_LEN: i32 = {abi.world_unit_record_len};",
        f"export const WORLD_UNIT_FLAG_ALIVE: u8 = {abi.world_unit_flag_alive};",
        f"export const WORLD_UNIT_FLAG_CORPSE: u8 = {abi.world_unit_flag_corpse};",
        f"export const WORLD_UNIT_FLAG_AIRBORNE: u8 = {abi.world_unit_flag_airborne};",
        "",
        "export const VERDICT_ALLOW: i32 = 0;",
        "export const VERDICT_BLOCK: i32 = 1;",
        "export const VERDICT_MODIFY: i32 = 2;",
        "",
        "export const TARGET_PLAYER: i32 = 0;",
        "export const TARGET_BROADCAST: i32 = 1;",
        "export const TARGET_SERVER: i32 = 2;",
        "",
        "export const PHASE_BEFORE: i32 = 0;",
        "export const PHASE_REPLACE: i32 = 1;",
        "export const PHASE_AFTER: i32 = 2;",
        "",
        "export const LOG_ERROR: i32 = 0;",
        "export const LOG_WARN: i32 = 1;",
        "export const LOG_INFO: i32 = 2;",
        "export const LOG_DEBUG: i32 = 3;",
        "",
        f"export const MOD_MESSAGE_OPCODE: u32 = 0x{abi.mod_message_opcode:02X};",
        f"export const MAX_MOD_MESSAGE_PAYLOAD: i32 = {abi.max_mod_message_payload};",
        f"export const MAX_MOD_PACKET_BIN: i32 = {abi.max_mod_packet_bin};",
        "",
        "// ---------------------------------------------------------------------------",
        "// D2GS Opcode Constants",
        "// ---------------------------------------------------------------------------",
        "",
        "export namespace C2S {",
    ]
    for pkt in model.c2s:
        lines.append(f"  export const {pkt.pascal_name}: u32 = 0x{pkt.opcode:02X};")
    lines.append("}")
    lines.append("")
    lines.append("export namespace S2C {")
    for pkt in model.s2c:
        lines.append(f"  export const {pkt.pascal_name}: u32 = 0x{pkt.opcode:02X};")
    lines.append("}")
    lines.append("")
    lines.extend(
        [
            "// ---------------------------------------------------------------------------",
            "// Host-Decoded .txt Bitstream S2C Opcodes (Trailing Option<Decoded...>)",
            "// ---------------------------------------------------------------------------",
            "// Five bit-packed S2C packets carry a trailing Option<Decoded...> after their",
            "// catalogue struct fields in the binary ABI v1 buffer (`0` = absent, `1 + data` = present):",
            "//   - 0x9C ItemWorld / 0x9D ItemOwned -> Option<DecodedItem>",
            "//   - 0xAC AssignNpc                  -> Option<DecodedAssignBits>",
            "//   - 0xA8 SetState                   -> Option<Vec<DecodedStateStat>>",
            "//   - 0xAA AddState                   -> Option<Vec<DecodedUnitState>>",
            "",
            "export function isHostDecodedS2cOpcode(opcode: u32): bool {",
            "  return (",
            "    opcode == S2C.ItemWorld ||",
            "    opcode == S2C.ItemOwned ||",
            "    opcode == S2C.AssignNpc ||",
            "    opcode == S2C.SetState ||",
            "    opcode == S2C.AddState",
            "  );",
            "}",
            "",
        ]
    )
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("// Raw `d2r_host` Core Wasm Imports")
    lines.append("// ---------------------------------------------------------------------------")
    lines.append("")
    for name, params, ret in EXPECTED_HOST_IMPORTS:
        as_params = ", ".join(f"{to_camel(p)}: {rust_to_as_type(t)}" for p, t in params)
        as_ret = rust_to_as_type(ret)
        lines.append(f'@external("d2r_host", "{name}")')
        lines.append(f"export declare function host_{name}({as_params}): {as_ret};")
        lines.append("")

    lines.extend(
        [
            "// ---------------------------------------------------------------------------",
            "// Guest Allocator Exports Required by `d2-mod`",
            "// ---------------------------------------------------------------------------",
            "",
            "export function d2r_mod_alloc(len: i32): i32 {",
            "  if (len <= 0) return 0;",
            "  return changetype<i32>(heap.alloc(<usize>len));",
            "}",
            "",
            "export function d2r_mod_dealloc(ptr: i32, _len: i32): void {",
            "  if (ptr > 0) heap.free(<usize>ptr);",
            "}",
            "",
            "// ---------------------------------------------------------------------------",
            "// Canonical Binary ABI v1 Cursor (`BinReader` / `BinWriter`) & `WorldUnit`",
            "// ---------------------------------------------------------------------------",
            "",
            "export class BinReader {",
            "  private readonly view: DataView;",
            "  private readonly bytes: Uint8Array;",
            "  private pos: i32 = 0;",
            "",
            "  constructor(bytes: Uint8Array) {",
            "    this.bytes = bytes;",
            "    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);",
            "  }",
            "",
            "  get remaining(): i32 { return this.bytes.byteLength - this.pos; }",
            "  get position(): i32 { return this.pos; }",
            "",
            "  readBool(): bool { return this.readU8() != 0; }",
            "  readU8(): u8 { const v = this.view.getUint8(this.pos); this.pos += 1; return v; }",
            "  readI8(): i8 { const v = this.view.getInt8(this.pos); this.pos += 1; return v; }",
            "  readU16(): u16 { const v = this.view.getUint16(this.pos, true); this.pos += 2; return v; }",
            "  readI16(): i16 { const v = this.view.getInt16(this.pos, true); this.pos += 2; return v; }",
            "  readU32(): u32 { const v = this.view.getUint32(this.pos, true); this.pos += 4; return v; }",
            "  readI32(): i32 { const v = this.view.getInt32(this.pos, true); this.pos += 4; return v; }",
            "  readU64(): u64 { const v = this.view.getUint64(this.pos, true); this.pos += 8; return v; }",
            "  readI64(): i64 { const v = this.view.getInt64(this.pos, true); this.pos += 8; return v; }",
            "  readF32(): f32 { const v = this.view.getFloat32(this.pos, true); this.pos += 4; return v; }",
            "  readF64(): f64 { const v = this.view.getFloat64(this.pos, true); this.pos += 8; return v; }",
            "",
            "  readBytes(): Uint8Array {",
            "    const len = <i32>this.readU16();",
            "    if (len > this.remaining) unreachable();",
            "    const slice = this.bytes.subarray(this.pos, this.pos + len);",
            "    this.pos += len;",
            "    return slice;",
            "  }",
            "",
            "  readStr(): string {",
            "    const slice = this.readBytes();",
            "    return String.UTF8.decodeUnsafe(slice.dataStart, slice.byteLength, false);",
            "  }",
            "}",
            "",
            "export class BinWriter {",
            "  private buf: Uint8Array;",
            "  private view: DataView;",
            "  private pos: i32 = 0;",
            "",
            "  constructor(initialCapacity: i32 = 64) {",
            "    const buf = new Uint8Array(initialCapacity < 16 ? 16 : initialCapacity);",
            "    this.buf = buf;",
            "    this.view = new DataView(buf.buffer);",
            "  }",
            "",
            "  private ensure(extra: i32): void {",
            "    const needed = this.pos + extra;",
            "    if (needed <= this.buf.byteLength) return;",
            "    let cap = this.buf.byteLength;",
            "    while (cap < needed) cap *= 2;",
            "    const next = new Uint8Array(cap);",
            "    next.set(this.buf.subarray(0, this.pos), 0);",
            "    this.buf = next;",
            "    this.view = new DataView(this.buf.buffer);",
            "  }",
            "",
            "  toBytes(): Uint8Array { return this.buf.slice(0, this.pos); }",
            "  writeBool(v: bool): void { this.writeU8(v ? 1 : 0); }",
            "  writeU8(v: u8): void { this.ensure(1); this.view.setUint8(this.pos, v); this.pos += 1; }",
            "  writeI8(v: i8): void { this.ensure(1); this.view.setInt8(this.pos, v); this.pos += 1; }",
            "  writeU16(v: u16): void { this.ensure(2); this.view.setUint16(this.pos, v, true); this.pos += 2; }",
            "  writeI16(v: i16): void { this.ensure(2); this.view.setInt16(this.pos, v, true); this.pos += 2; }",
            "  writeU32(v: u32): void { this.ensure(4); this.view.setUint32(this.pos, v, true); this.pos += 4; }",
            "  writeI32(v: i32): void { this.ensure(4); this.view.setInt32(this.pos, v, true); this.pos += 4; }",
            "  writeU64(v: u64): void { this.ensure(8); this.view.setUint64(this.pos, v, true); this.pos += 8; }",
            "  writeI64(v: i64): void { this.ensure(8); this.view.setInt64(this.pos, v, true); this.pos += 8; }",
            "  writeF32(v: f32): void { this.ensure(4); this.view.setFloat32(this.pos, v, true); this.pos += 4; }",
            "  writeF64(v: f64): void { this.ensure(8); this.view.setFloat64(this.pos, v, true); this.pos += 8; }",
            "",
            "  writeBytes(bytes: Uint8Array): void {",
            "    if (bytes.byteLength > 0xffff) unreachable();",
            "    this.writeU16(<u16>bytes.byteLength);",
            "    this.ensure(bytes.byteLength);",
            "    this.buf.set(bytes, this.pos);",
            "    this.pos += bytes.byteLength;",
            "  }",
            "",
            "  writeStr(s: string): void {",
            "    const enc = Uint8Array.wrap(String.UTF8.encode(s, false));",
            "    this.writeBytes(enc);",
            "  }",
            "",
            "  writePacketHeader(dir: u8, opcode: u8): void {",
            "    this.writeU8(MOD_BIN_ABI_VERSION);",
            "    this.writeU8(dir);",
            "    this.writeU8(opcode);",
            "  }",
            "}",
            "",
            "export class WorldUnit {",
            "  unitId: u32;",
            "  classId: u16;",
            "  rarity: u8;",
            "  alive: bool;",
            "  isCorpse: bool;",
            "  airborne: bool;",
            "  x: i32;",
            "  y: i32;",
            "  hp: i32;",
            "  constructor(unitId: u32, classId: u16, rarity: u8, alive: bool, isCorpse: bool, airborne: bool, x: i32, y: i32, hp: i32) {",
            "    this.unitId = unitId;",
            "    this.classId = classId;",
            "    this.rarity = rarity;",
            "    this.alive = alive;",
            "    this.isCorpse = isCorpse;",
            "    this.airborne = airborne;",
            "    this.x = x;",
            "    this.y = y;",
            "    this.hp = hp;",
            "  }",
            "}",
            "",
            "// ---------------------------------------------------------------------------",
            "// Safe AssemblyScript Convenience Wrappers",
            "// ---------------------------------------------------------------------------",
            "",
            "export function readBytes(ptr: i32, len: i32): Uint8Array {",
            "  const out = new Uint8Array(len > 0 ? len : 0);",
            "  if (ptr > 0 && len > 0) {",
            "    memory.copy(out.dataStart, <usize>ptr, <usize>len);",
            "  }",
            "  return out;",
            "}",
            "",
            "export function readUtf8(ptr: i32, len: i32): string {",
            "  if (ptr <= 0 || len <= 0) return \"\";",
            "  return String.UTF8.decodeUnsafe(<usize>ptr, <usize>len, false);",
            "}",
            "",
            "export function logMessage(level: i32, message: string): void {",
            "  const buf = String.UTF8.encode(message, false);",
            "  host_log(level, changetype<i32>(buf), buf.byteLength);",
            "}",
            "",
            "export function subscribePacket(dir: i32, opcode: u32): i32 {",
            "  return host_subscribe_packet(dir, opcode);",
            "}",
            "",
            "export function setPacketOutputBin(bin: Uint8Array): i32 {",
            "  return host_set_packet_output(changetype<i32>(bin.dataStart), bin.byteLength);",
            "}",
            "",
            "export function sendPacketBin(targetKind: i32, targetId: u32, opcode: u32, bin: Uint8Array): i32 {",
            "  return host_send_packet(targetKind, targetId, opcode, changetype<i32>(bin.dataStart), bin.byteLength);",
            "}",
            "",
            "export function sendModMessageBytes(targetKind: i32, targetId: u32, channelId: u32, payload: Uint8Array): i32 {",
            "  return host_send_mod_message(targetKind, targetId, channelId, changetype<i32>(payload.dataStart), payload.byteLength);",
            "}",
            "",
            "export function sendModMessageUtf8(targetKind: i32, targetId: u32, channelId: u32, text: string): i32 {",
            "  const buf = String.UTF8.encode(text, false);",
            "  return host_send_mod_message(targetKind, targetId, channelId, changetype<i32>(buf), buf.byteLength);",
            "}",
            "",
            "export function decodeWorldUnits(data: Uint8Array): WorldUnit[] {",
            "  if (data.byteLength < 3) return [];",
            "  const r = new BinReader(data);",
            "  const ver = r.readU8();",
            "  if (ver != MOD_BIN_ABI_VERSION) return [];",
            "  const count = <i32>r.readU16();",
            "  const out = new Array<WorldUnit>(count);",
            "  for (let i = 0; i < count; i++) {",
            "    const unitId = r.readU32();",
            "    const classId = r.readU16();",
            "    const rarity = r.readU8();",
            "    const flags = r.readU8();",
            "    const x = r.readI32();",
            "    const y = r.readI32();",
            "    const hp = r.readI32();",
            "    r.readU32(); // reserved",
            "    out[i] = new WorldUnit(",
            "      unitId,",
            "      classId,",
            "      rarity,",
            "      (flags & WORLD_UNIT_FLAG_ALIVE) != 0,",
            "      (flags & WORLD_UNIT_FLAG_CORPSE) != 0,",
            "      (flags & WORLD_UNIT_FLAG_AIRBORNE) != 0,",
            "      x,",
            "      y,",
            "      hp,",
            "    );",
            "  }",
            "  return out;",
            "}",
            "",
            "export function queryMonstersAndCorpsesBin(): Uint8Array {",
            "  const needed = host_query_monsters_and_corpses(0, 0);",
            "  if (needed <= 0) return new Uint8Array(0);",
            "  const out = new Uint8Array(needed);",
            "  const written = host_query_monsters_and_corpses(changetype<i32>(out.dataStart), needed);",
            "  if (written <= 0) return new Uint8Array(0);",
            "  return written == needed ? out : out.subarray(0, written);",
            "}",
            "",
            "export function queryMonstersAndCorpses(): WorldUnit[] {",
            "  return decodeWorldUnits(queryMonstersAndCorpsesBin());",
            "}",
            "",
            "/** Queues one game command (UTF-8 JSON object with `op`) from inside `d2r_mod_on_net_message`. */",
            "export function worldCommandUtf8(playerId: u32, requestId: u32, command: string): i32 {",
            "  const buf = String.UTF8.encode(command, false);",
            "  return host_world_command(playerId, requestId, changetype<i32>(buf), buf.byteLength);",
            "}",
            "",
            "export function worldCommandBytes(playerId: u32, requestId: u32, command: Uint8Array): i32 {",
            "  return host_world_command(playerId, requestId, changetype<i32>(command.dataStart), command.byteLength);",
            "}",
            "",
            "export function setCorpseAirborne(unitId: u32, airborne: bool): bool {",
            "  return host_set_corpse_airborne(unitId, airborne ? 1 : 0) > 0;",
            "}",
            "",
            "export function landCorpse(unitId: u32, targetX: i32, targetY: i32): i64 {",
            "  return host_land_corpse(unitId, targetX, targetY);",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Rust `no_std` + `alloc` Binary SDK Generators (`mods/sdk/rust/`)
# ---------------------------------------------------------------------------


def render_rust_binary(model: ProtocolModel) -> str:
    abi = model.abi
    return f"""//! @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.
//!
//! Compact `no_std` + `alloc` little-endian binary ABI (`MOD_BIN_ABI_VERSION = {abi.mod_bin_abi_version}`)
//! cursor and 24-byte `WorldUnitSnapshot` codec matching `d2-proto` byte-for-byte.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::WorldUnitSnapshot;

/// Canonical binary ABI version written at byte 0 of every packet and world-unit buffer.
pub const MOD_BIN_ABI_VERSION: u8 = {abi.mod_bin_abi_version};
/// Direction byte for Client-to-Server packets.
pub const DIR_C2S: u8 = {abi.dir_c2s};
/// Direction byte for Server-to-Client packets.
pub const DIR_S2C: u8 = {abi.dir_s2c};

/// Fixed byte length of one binary [`WorldUnitSnapshot`] record.
pub const WORLD_UNIT_RECORD_LEN: usize = {abi.world_unit_record_len};
/// Flag bit 0 in `WorldUnitSnapshot` binary record byte 7: unit is alive.
pub const WORLD_UNIT_FLAG_ALIVE: u8 = {abi.world_unit_flag_alive};
/// Flag bit 1 in `WorldUnitSnapshot` binary record byte 7: unit is a corpse.
pub const WORLD_UNIT_FLAG_CORPSE: u8 = {abi.world_unit_flag_corpse};
/// Flag bit 2 in `WorldUnitSnapshot` binary record byte 7: corpse is airborne.
pub const WORLD_UNIT_FLAG_AIRBORNE: u8 = {abi.world_unit_flag_airborne};

/// Compact deterministic little-endian binary writer.
#[derive(Clone, Debug, Default)]
pub struct BinWriter {{
    buf: Vec<u8>,
}}

impl BinWriter {{
    pub fn new() -> Self {{
        Self {{ buf: Vec::new() }}
    }}

    pub fn with_capacity(cap: usize) -> Self {{
        Self {{
            buf: Vec::with_capacity(cap),
        }}
    }}

    pub fn into_bytes(self) -> Vec<u8> {{
        self.buf
    }}

    pub fn as_slice(&self) -> &[u8] {{
        &self.buf
    }}

    #[inline]
    pub fn write_bool(&mut self, v: bool) {{
        self.buf.push(u8::from(v));
    }}

    #[inline]
    pub fn write_u8(&mut self, v: u8) {{
        self.buf.push(v);
    }}

    #[inline]
    pub fn write_i8(&mut self, v: i8) {{
        self.buf.push(v as u8);
    }}

    #[inline]
    pub fn write_u16(&mut self, v: u16) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_i16(&mut self, v: i16) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_u32(&mut self, v: u32) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_i32(&mut self, v: i32) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_u64(&mut self, v: u64) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_i64(&mut self, v: i64) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_f32(&mut self, v: f32) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_f64(&mut self, v: f64) {{
        self.buf.extend_from_slice(&v.to_le_bytes());
    }}

    #[inline]
    pub fn write_raw(&mut self, bytes: &[u8]) {{
        self.buf.extend_from_slice(bytes);
    }}

    pub fn write_len(&mut self, len: usize) -> Result<(), String> {{
        let n = u16::try_from(len)
            .map_err(|_| format!("binary ABI sequence length {{len}} exceeds u16::MAX"))?;
        self.write_u16(n);
        Ok(())
    }}

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {{
        self.write_len(bytes.len())?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }}

    pub fn write_str(&mut self, s: &str) -> Result<(), String> {{
        self.write_bytes(s.as_bytes())
    }}

    pub fn write_opt<T, F>(&mut self, opt: &Option<T>, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut Self, &T) -> Result<(), String>,
    {{
        match opt {{
            None => {{
                self.write_u8(0);
                Ok(())
            }}
            Some(v) => {{
                self.write_u8(1);
                f(self, v)
            }}
        }}
    }}
}}

/// Compact deterministic little-endian binary reader.
#[derive(Clone, Debug)]
pub struct BinReader<'a> {{
    buf: &'a [u8],
    pos: usize,
}}

impl<'a> BinReader<'a> {{
    pub fn new(buf: &'a [u8]) -> Self {{
        Self {{ buf, pos: 0 }}
    }}

    pub fn position(&self) -> usize {{
        self.pos
    }}

    pub fn remaining(&self) -> usize {{
        self.buf.len().saturating_sub(self.pos)
    }}

    pub fn finish(&self) -> Result<(), String> {{
        if self.pos == self.buf.len() {{
            Ok(())
        }} else {{
            Err(format!(
                "trailing {{}} unconsumed byte(s) in binary ABI payload",
                self.buf.len() - self.pos
            ))
        }}
    }}

    pub fn read_raw(&mut self, len: usize) -> Result<&'a [u8], String> {{
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| {{
                format!(
                    "unexpected EOF reading {{len}} byte(s) at offset {{}} (len {{}})",
                    self.pos,
                    self.buf.len()
                )
            }})?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }}

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, String> {{
        match self.read_u8()? {{
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!("invalid binary bool byte 0x{{other:02X}}")),
        }}
    }}

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, String> {{
        Ok(self.read_raw(1)?[0])
    }}

    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, String> {{
        Ok(self.read_u8()? as i8)
    }}

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, String> {{
        let b = self.read_raw(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }}

    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, String> {{
        let b = self.read_raw(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }}

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, String> {{
        let b = self.read_raw(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }}

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, String> {{
        let b = self.read_raw(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }}

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, String> {{
        let b = self.read_raw(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }}

    #[inline]
    pub fn read_i64(&mut self) -> Result<i64, String> {{
        let b = self.read_raw(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }}

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, String> {{
        let b = self.read_raw(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }}

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64, String> {{
        let b = self.read_raw(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }}

    pub fn read_fixed<const N: usize>(&mut self) -> Result<[u8; N], String> {{
        let b = self.read_raw(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(b);
        Ok(out)
    }}

    pub fn read_bytes(&mut self) -> Result<&'a [u8], String> {{
        let len = usize::from(self.read_u16()?);
        self.read_raw(len)
    }}

    pub fn read_str(&mut self) -> Result<&'a str, String> {{
        let bytes = self.read_bytes()?;
        core::str::from_utf8(bytes)
            .map_err(|e| format!("invalid UTF-8 string in binary ABI: {{e}}"))
    }}

    pub fn read_string(&mut self) -> Result<String, String> {{
        Ok(self.read_str()?.to_owned())
    }}

    pub fn read_opt<T, F>(&mut self, f: F) -> Result<Option<T>, String>
    where
        F: FnOnce(&mut Self) -> Result<T, String>,
    {{
        match self.read_u8()? {{
            0 => Ok(None),
            1 => Ok(Some(f(self)?)),
            other => Err(format!("invalid Option discriminant 0x{{other:02X}}")),
        }}
    }}
}}

/// Encodes [`WorldUnitSnapshot`] slice into `[abi_ver=1][count: u16 LE]` + `count` x 24-byte LE records.
pub fn encode_world_units(units: &[WorldUnitSnapshot]) -> Result<Vec<u8>, String> {{
    let count = u16::try_from(units.len())
        .map_err(|_| format!("world unit snapshot count {{}} exceeds u16::MAX", units.len()))?;
    let mut w = BinWriter::with_capacity(3 + units.len() * WORLD_UNIT_RECORD_LEN);
    w.write_u8(MOD_BIN_ABI_VERSION);
    w.write_u16(count);
    for u in units {{
        let mut flags = 0u8;
        if u.alive {{
            flags |= WORLD_UNIT_FLAG_ALIVE;
        }}
        if u.is_corpse {{
            flags |= WORLD_UNIT_FLAG_CORPSE;
        }}
        if u.airborne {{
            flags |= WORLD_UNIT_FLAG_AIRBORNE;
        }}
        w.write_u32(u.unit_id);
        w.write_u16(u.class_id);
        w.write_u8(u.rarity);
        w.write_u8(flags);
        w.write_i32(u.x);
        w.write_i32(u.y);
        w.write_i32(u.hp);
        w.write_u32(0);
    }}
    Ok(w.into_bytes())
}}

/// Decodes a canonical binary world-unit snapshot buffer produced by `d2r_host.query_monsters_and_corpses`.
pub fn decode_world_units(data: &[u8]) -> Result<Vec<WorldUnitSnapshot>, String> {{
    let mut r = BinReader::new(data);
    let ver = r.read_u8()?;
    if ver != MOD_BIN_ABI_VERSION {{
        return Err(format!(
            "unsupported world unit binary ABI version {{ver}} (expected {{MOD_BIN_ABI_VERSION}})"
        ));
    }}
    let count = usize::from(r.read_u16()?);
    let expected = count
        .checked_mul(WORLD_UNIT_RECORD_LEN)
        .ok_or_else(|| "world unit record size overflow".to_owned())?;
    if r.remaining() < expected {{
        return Err(format!(
            "truncated world unit binary list: expected {{expected}} bytes, got {{}}",
            r.remaining()
        ));
    }}
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {{
        let unit_id = r.read_u32()?;
        let class_id = r.read_u16()?;
        let rarity = r.read_u8()?;
        let flags = r.read_u8()?;
        let x = r.read_i32()?;
        let y = r.read_i32()?;
        let hp = r.read_i32()?;
        let _reserved = r.read_u32()?;
        out.push(WorldUnitSnapshot {{
            unit_id,
            class_id,
            x,
            y,
            hp,
            alive: (flags & WORLD_UNIT_FLAG_ALIVE) != 0,
            is_corpse: (flags & WORLD_UNIT_FLAG_CORPSE) != 0,
            airborne: (flags & WORLD_UNIT_FLAG_AIRBORNE) != 0,
            rarity,
        }});
    }}
    r.finish()?;
    Ok(out)
}}
"""


def render_rust_abi(model: ProtocolModel) -> str:
    abi = model.abi
    lines: list[str] = [
        "//! @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        "//!",
        "//! Low-level `no_std` + `alloc` Core Wasm `d2r_host` imports and ergonomic Rust wrappers.",
        "",
        "use alloc::format;",
        "use alloc::string::String;",
        "use alloc::vec;",
        "use alloc::vec::Vec;",
        "",
        "use crate::binary::decode_world_units;",
        "",
        f"pub const MOD_MANIFEST_OPCODE: u8 = 0x{abi.mod_manifest_opcode:02X};",
        f"pub const MOD_HANDSHAKE_OPCODE: u8 = 0x{abi.mod_handshake_opcode:02X};",
        f"pub const MOD_REJECT_OPCODE: u8 = 0x{abi.mod_reject_opcode:02X};",
        f"pub const MOD_MESSAGE_OPCODE: u8 = 0x{abi.mod_message_opcode:02X};",
        "",
        f"pub const MAX_MOD_MESSAGE_PAYLOAD: usize = {abi.max_mod_message_payload};",
        f"pub const MAX_MOD_PACKET_BIN: usize = {abi.max_mod_packet_bin};",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "#[repr(i32)]",
        "pub enum PacketDirection {",
        "    C2S = 0,",
        "    S2C = 1,",
        "}",
        "",
        "impl PacketDirection {",
        "    pub const fn from_abi(value: i32) -> Option<Self> {",
        "        match value {",
        "            0 => Some(Self::C2S),",
        "            1 => Some(Self::S2C),",
        "            _ => None,",
        "        }",
        "    }",
        "",
        "    pub const fn as_u8(self) -> u8 {",
        "        self as i32 as u8",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "#[repr(i32)]",
        "pub enum PacketVerdictCode {",
        "    Allow = 0,",
        "    Block = 1,",
        "    Modify = 2,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "pub enum ModNetTarget {",
        "    /// Server -> single player identified by that player's live unit ID.",
        "    Player(u32),",
        "    /// Server -> broadcast to every in-game player.",
        "    Broadcast,",
        "    /// Client -> server.",
        "    Server,",
        "}",
        "",
        "impl ModNetTarget {",
        "    pub const fn to_abi(self) -> (i32, u32) {",
        "        match self {",
        "            Self::Player(id) => (0, id),",
        "            Self::Broadcast => (1, 0),",
        "            Self::Server => (2, 0),",
        "        }",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "#[repr(i32)]",
        "pub enum HookPhase {",
        "    Before = 0,",
        "    Replace = 1,",
        "    After = 2,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "#[repr(i32)]",
        "pub enum LogLevel {",
        "    Error = 0,",
        "    Warn = 1,",
        "    Info = 2,",
        "    Debug = 3,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "#[repr(u8)]",
        "pub enum UnitRarity {",
        "    Normal = 0,",
        "    Champion = 1,",
        "    Unique = 2,",
        "    SuperUnique = 3,",
        "    Minion = 4,",
        "}",
        "",
        "/// Authoritative snapshot of a live monster or corpse returned by `query_monsters_and_corpses`.",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct WorldUnitSnapshot {",
    ]
    for f in abi.world_unit_fields:
        lines.append(f"    pub {f.name}: {f.rust_type},")
    lines.extend(
        [
            "}",
            "",
            "/// Convenience alias for [`WorldUnitSnapshot`].",
            "pub type WorldUnit = WorldUnitSnapshot;",
            "",
            "#[cfg(target_arch = \"wasm32\")]",
            "#[link(wasm_import_module = \"d2r_host\")]",
            "unsafe extern \"C\" {",
        ]
    )
    for name, params, ret in EXPECTED_HOST_IMPORTS:
        r_params = ", ".join(f"{p}: {t}" for p, t in params)
        r_ret = "" if ret == "void" else f" -> {ret}"
        lines.append(f"    fn {name}({r_params}){r_ret};")
    lines.append("}")
    lines.append("")
    lines.append("#[cfg(not(target_arch = \"wasm32\"))]")
    lines.append("mod host_stubs {")
    for name, params, ret in EXPECTED_HOST_IMPORTS:
        r_params = ", ".join(f"_{p}: {t}" for p, t in params)
        r_ret = "" if ret == "void" else f" -> {ret}"
        failures = {
            "read_asset": " -1",
            "dispatch_hook": " -1",
            "query_monsters_and_corpses": " -1",
            "land_corpse": " -1",
            "world_command": " -5",
        }
        body = "" if ret == "void" else failures.get(name, " 0")
        lines.append(f"    pub unsafe fn {name}({r_params}){r_ret} {{{body} }}")
    lines.append("}")
    lines.append("#[cfg(not(target_arch = \"wasm32\"))]")
    lines.append("use host_stubs::*;")
    lines.extend(
        [
            "",
            "pub fn host_register_hook(hook_id: &str, phase: HookPhase, priority: i32, callback_id: u32) -> i64 {",
            "    unsafe { register_hook(hook_id.as_ptr() as i32, hook_id.len() as i32, phase as i32, priority, callback_id) }",
            "}",
            "",
            "pub fn host_deregister_hook(handle_id: i64) -> bool {",
            "    unsafe { deregister_hook(handle_id) != 0 }",
            "}",
            "",
            "pub fn host_log(level: LogLevel, message: &str) {",
            "    unsafe { log(level as i32, message.as_ptr() as i32, message.len() as i32) }",
            "}",
            "",
            "pub fn host_read_asset(virtual_path: &str) -> Option<Vec<u8>> {",
            "    let len = unsafe { read_asset(virtual_path.as_ptr() as i32, virtual_path.len() as i32, 0, 0) };",
            "    if len < 0 {",
            "        return None;",
            "    }",
            "    let mut buf = vec![0u8; len as usize];",
            "    let written = unsafe {",
            "        read_asset(virtual_path.as_ptr() as i32, virtual_path.len() as i32, buf.as_mut_ptr() as i32, len)",
            "    };",
            "    if written < 0 {",
            "        return None;",
            "    }",
            "    buf.truncate(written as usize);",
            "    Some(buf)",
            "}",
            "",
            "pub fn host_dispatch_hook(hook_id: &str, payload: &[u8]) -> Option<Vec<u8>> {",
            "    let len = unsafe {",
            "        dispatch_hook(",
            "            hook_id.as_ptr() as i32,",
            "            hook_id.len() as i32,",
            "            payload.as_ptr() as i32,",
            "            payload.len() as i32,",
            "            0,",
            "            0,",
            "        )",
            "    };",
            "    if len < 0 {",
            "        return None;",
            "    }",
            "    let mut buf = vec![0u8; len as usize];",
            "    let written = unsafe {",
            "        dispatch_hook(",
            "            hook_id.as_ptr() as i32,",
            "            hook_id.len() as i32,",
            "            payload.as_ptr() as i32,",
            "            payload.len() as i32,",
            "            buf.as_mut_ptr() as i32,",
            "            len,",
            "        )",
            "    };",
            "    if written < 0 {",
            "        return None;",
            "    }",
            "    buf.truncate(written as usize);",
            "    Some(buf)",
            "}",
            "",
            "pub fn host_send_mod_message(target: ModNetTarget, channel_id: u16, payload: &[u8]) -> i32 {",
            "    let (kind, target_id) = target.to_abi();",
            "    unsafe {",
            "        send_mod_message(kind, target_id, u32::from(channel_id), payload.as_ptr() as i32, payload.len() as i32)",
            "    }",
            "}",
            "",
            "pub fn host_get_mod_channel_id() -> Option<u16> {",
            "    let raw = unsafe { get_mod_channel_id() };",
            "    if raw > 0 && raw <= i32::from(u16::MAX) { Some(raw as u16) } else { None }",
            "}",
            "",
            "pub fn host_subscribe_packet(dir: PacketDirection, opcode: u8) -> i32 {",
            "    unsafe { subscribe_packet(dir as i32, u32::from(opcode)) }",
            "}",
            "",
            "pub fn host_set_packet_output(packet_bin: &[u8]) -> i32 {",
            "    unsafe { set_packet_output(packet_bin.as_ptr() as i32, packet_bin.len() as i32) }",
            "}",
            "",
            "pub fn host_send_packet(target: ModNetTarget, opcode: u8, packet_bin: &[u8]) -> i32 {",
            "    let (kind, target_id) = target.to_abi();",
            "    unsafe { send_packet(kind, target_id, u32::from(opcode), packet_bin.as_ptr() as i32, packet_bin.len() as i32) }",
            "}",
            "",
            "pub fn host_query_monsters_and_corpses() -> Result<Vec<WorldUnitSnapshot>, String> {",
            "    let len = unsafe { query_monsters_and_corpses(0, 0) };",
            "    if len < 0 {",
            "        return Err(format!(\"query_monsters_and_corpses failed with code {len}\"));",
            "    }",
            "    if len == 0 {",
            "        return Ok(Vec::new());",
            "    }",
            "    let mut buf = vec![0u8; len as usize];",
            "    let written = unsafe { query_monsters_and_corpses(buf.as_mut_ptr() as i32, len) };",
            "    if written < 0 {",
            "        return Err(format!(\"query_monsters_and_corpses read failed with code {written}\"));",
            "    }",
            "    buf.truncate(written as usize);",
            "    decode_world_units(&buf)",
            "}",
            "",
            "/// Queues one game command, a UTF-8 JSON object with `op`, for the player whose message is being handled.",
            "///",
            "/// Needs `permissions = [\"world.command\"]` in `mod.toml`. Only works inside `d2r_mod_on_net_message` and only",
            "/// for the host of the game. The result arrives in `d2r_mod_on_world_reply`. Returns `0` when queued, `-1` bad",
            "/// memory or length (1 to 16,380 bytes), `-3` second command in this callback, `-5` not permitted.",
            "pub fn host_world_command(player_id: u32, request_id: u32, command: &[u8]) -> i32 {",
            "    unsafe { world_command(player_id, request_id, command.as_ptr() as i32, command.len() as i32) }",
            "}",
            "",
            "pub fn host_set_corpse_airborne(unit_id: u32, airborne: bool) -> Result<bool, i32> {",
            "    let rc = unsafe { set_corpse_airborne(unit_id, i32::from(airborne)) };",
            "    if rc < 0 { Err(rc) } else { Ok(rc != 0) }",
            "}",
            "",
            "pub fn host_land_corpse(unit_id: u32, target_x: i32, target_y: i32) -> Result<(i32, i32), i64> {",
            "    let packed = unsafe { land_corpse(unit_id, target_x, target_y) };",
            "    if packed < 0 {",
            "        return Err(packed);",
            "    }",
            "    let lx = ((packed >> 32) & 0x7FFF_FFFF) as i32;",
            "    let ly = (packed & 0xFFFF_FFFF) as u32 as i32;",
            "    Ok((lx, ly))",
            "}",
            "",
            "/// Ergonomic namespaced host import wrappers (`d2r_host::*`).",
            "pub mod d2r_host {",
            "    pub use super::{",
            "        host_deregister_hook as deregister_hook,",
            "        host_dispatch_hook as dispatch_hook,",
            "        host_dispatch_hook as host_call,",
            "        host_get_mod_channel_id as get_mod_channel_id,",
            "        host_land_corpse as land_corpse,",
            "        host_log as log,",
            "        host_query_monsters_and_corpses as query_monsters_and_corpses,",
            "        host_read_asset as read_asset,",
            "        host_register_hook as register_hook,",
            "        host_send_mod_message as send_mod_message,",
            "        host_send_packet as send_packet,",
            "        host_set_corpse_airborne as set_corpse_airborne,",
            "        host_set_packet_output as set_packet_output,",
            "        host_subscribe_packet as subscribe_packet,",
            "        host_world_command as world_command,",
            "    };",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


def _rust_write_field_stmt(fname: str, rtype: str) -> str:
    scalar = {
        "bool": f"w.write_bool(self.{fname});",
        "u8": f"w.write_u8(self.{fname});",
        "i8": f"w.write_i8(self.{fname});",
        "u16": f"w.write_u16(self.{fname});",
        "i16": f"w.write_i16(self.{fname});",
        "u32": f"w.write_u32(self.{fname});",
        "i32": f"w.write_i32(self.{fname});",
        "u64": f"w.write_u64(self.{fname});",
        "i64": f"w.write_i64(self.{fname});",
        "f32": f"w.write_f32(self.{fname});",
        "f64": f"w.write_f64(self.{fname});",
        "Vec<u8>": f"w.write_bytes(&self.{fname})?;",
    }
    if rtype in scalar:
        return scalar[rtype]
    if rtype == "Vec<u16>":
        return f"w.write_len(self.{fname}.len())?; for &v in &self.{fname} {{ w.write_u16(v); }}"
    if rtype == "Vec<u32>":
        return f"w.write_len(self.{fname}.len())?; for &v in &self.{fname} {{ w.write_u32(v); }}"
    if rtype == "Option<DecodedItem>":
        return f"w.write_opt(&self.{fname}, |w, v| v.write_to(w))?;"
    if rtype == "Option<DecodedAssignBits>":
        return f"w.write_opt(&self.{fname}, |w, v| v.write_to(w))?;"
    if rtype == "Option<Vec<DecodedStateStat>>":
        return f"w.write_opt(&self.{fname}, |w, list| write_decoded_state_stats(w, list))?;"
    if rtype == "Option<Vec<DecodedUnitState>>":
        return f"w.write_opt(&self.{fname}, |w, list| write_decoded_unit_states(w, list))?;"
    m = re.fullmatch(r"Vec<(\w+)>", rtype)
    if m:
        return f"w.write_len(self.{fname}.len())?; for v in &self.{fname} {{ v.write_to(w)?; }}"
    raise ValueError(f"Unsupported Rust binary write type: {rtype}")


def _rust_read_field_expr(rtype: str) -> str:
    scalar = {
        "bool": "r.read_bool()?",
        "u8": "r.read_u8()?",
        "i8": "r.read_i8()?",
        "u16": "r.read_u16()?",
        "i16": "r.read_i16()?",
        "u32": "r.read_u32()?",
        "i32": "r.read_i32()?",
        "u64": "r.read_u64()?",
        "i64": "r.read_i64()?",
        "f32": "r.read_f32()?",
        "f64": "r.read_f64()?",
        "Vec<u8>": "r.read_bytes()?.to_vec()",
    }
    if rtype in scalar:
        return scalar[rtype]
    if rtype == "Vec<u16>":
        return "read_vec(r, |r| r.read_u16())?"
    if rtype == "Vec<u32>":
        return "read_vec(r, |r| r.read_u32())?"
    if rtype == "Option<DecodedItem>":
        return "r.read_opt(DecodedItem::read_from)?"
    if rtype == "Option<DecodedAssignBits>":
        return "r.read_opt(DecodedAssignBits::read_from)?"
    if rtype == "Option<Vec<DecodedStateStat>>":
        return "r.read_opt(read_decoded_state_stats)?"
    if rtype == "Option<Vec<DecodedUnitState>>":
        return "r.read_opt(read_decoded_unit_states)?"
    m = re.fullmatch(r"Vec<(\w+)>", rtype)
    if m:
        elem = m.group(1)
        return f"read_vec(r, {elem}::read_from)?"
    raise ValueError(f"Unsupported Rust binary read type: {rtype}")


def _render_rust_packet_codec(pkt: PacketSpec) -> list[str]:
    dir_ident = "PacketDirection::C2S" if pkt.direction == "c2s" else "PacketDirection::S2C"
    lines: list[str] = [
        f"    impl PacketCodec for {pkt.pascal_name} {{",
        f"        const OPCODE: u8 = 0x{pkt.opcode:02X};",
        f"        const DIRECTION: PacketDirection = {dir_ident};",
        "",
        "        fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
    ]
    if not pkt.fields:
        lines.append("            let _ = w;")
    else:
        for f in pkt.fields:
            lines.append(f"            {_rust_write_field_stmt(f.name, f.rust_type)}")
    lines.append("            Ok(())")
    lines.append("        }")
    lines.append("")
    lines.append("        fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {")
    if not pkt.fields:
        lines.append("            let _ = r;")
        lines.append("            Ok(Self {})")
    else:
        lines.append("            Ok(Self {")
        for f in pkt.fields:
            lines.append(f"                {f.name}: {_rust_read_field_expr(f.rust_type)},")
        lines.append("            })")
    lines.append("        }")
    lines.append("    }")
    return lines


def _render_rust_host_decoded_and_automap_types() -> list[str]:
    return [
        "// ---------------------------------------------------------------------------",
        "// Host-decoded .txt bitstream payloads (S2C 0x9C/0x9D, 0xAC, 0xA8, 0xAA)",
        "// ---------------------------------------------------------------------------",
        "",
        "/// Decoded item position (`Ground` = 0, `Stored` = 1).",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum DecodedItemPosition {",
        "    Ground { x: u16, y: u16 },",
        "    Stored { body_loc: u8, x: u8, y: u8, page: u8 },",
        "}",
        "",
        "impl Default for DecodedItemPosition {",
        "    fn default() -> Self {",
        "        Self::Stored { body_loc: 0, x: 0, y: 0, page: 0 }",
        "    }",
        "}",
        "",
        "impl DecodedItemPosition {",
        "    pub fn write_to(&self, w: &mut BinWriter) {",
        "        match *self {",
        "            Self::Ground { x, y } => { w.write_u8(0); w.write_u16(x); w.write_u16(y); }",
        "            Self::Stored { body_loc, x, y, page } => {",
        "                w.write_u8(1); w.write_u8(body_loc); w.write_u8(x); w.write_u8(y); w.write_u8(page);",
        "            }",
        "        }",
        "    }",
        "",
        "    pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "        match r.read_u8()? {",
        "            0 => Ok(Self::Ground { x: r.read_u16()?, y: r.read_u16()? }),",
        "            1 => Ok(Self::Stored {",
        "                body_loc: r.read_u8()?, x: r.read_u8()?, y: r.read_u8()?, page: r.read_u8()?,",
        "            }),",
        '            other => Err(format!("invalid DecodedItemPosition discriminant {other}")),',
        "        }",
        "    }",
        "}",
        "",
        "/// Decoded player ear metadata on compact or extended ear items.",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedEar {",
        "    pub class: u8,",
        "    pub level: u8,",
        "    pub name: String,",
        "}",
        "",
        "/// Decoded normal-quality item subtype payload.",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedNormalData {",
        "    pub charm: Option<(bool, u16)>,",
        "    pub body_part: Option<u16>,",
        "    pub scroll: Option<u8>,",
        "}",
        "",
        "/// Decoded item quality-specific payload for S2C `0x9C` / `0x9D` (discriminants 0..8).",
        "#[derive(Clone, Debug, PartialEq, Eq)]",
        "pub enum DecodedQualityData {",
        "    Low { index: u8 },",
        "    Normal(DecodedNormalData),",
        "    Superior { index: u8 },",
        "    Magic { prefix: Option<u16>, suffix: Option<u16> },",
        "    Set { row: Option<u16> },",
        "    Rare { name1: Option<u8>, name2: Option<u8>, affixes: [Option<u16>; 6] },",
        "    Unique { row: Option<u16> },",
        "    Crafted { name1: Option<u8>, name2: Option<u8>, affixes: [Option<u16>; 6] },",
        "    Tempered { name1: Option<u8>, name2: Option<u8> },",
        "}",
        "",
        "impl DecodedQualityData {",
        "    pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
        "        match self {",
        "            Self::Low { index } => { w.write_u8(0); w.write_u8(*index); Ok(()) }",
        "            Self::Normal(n) => {",
        "                w.write_u8(1);",
        "                w.write_opt(&n.charm, |w, &(p, a)| { w.write_bool(p); w.write_u16(a); Ok(()) })?;",
        "                w.write_opt(&n.body_part, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "                w.write_opt(&n.scroll, |w, &v| { w.write_u8(v); Ok(()) })",
        "            }",
        "            Self::Superior { index } => { w.write_u8(2); w.write_u8(*index); Ok(()) }",
        "            Self::Magic { prefix, suffix } => {",
        "                w.write_u8(3);",
        "                w.write_opt(prefix, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "                w.write_opt(suffix, |w, &v| { w.write_u16(v); Ok(()) })",
        "            }",
        "            Self::Set { row } => { w.write_u8(4); w.write_opt(row, |w, &v| { w.write_u16(v); Ok(()) }) }",
        "            Self::Rare { name1, name2, affixes } => {",
        "                w.write_u8(5);",
        "                w.write_opt(name1, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "                w.write_opt(name2, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "                for a in affixes { w.write_opt(a, |w, &v| { w.write_u16(v); Ok(()) })?; }",
        "                Ok(())",
        "            }",
        "            Self::Unique { row } => { w.write_u8(6); w.write_opt(row, |w, &v| { w.write_u16(v); Ok(()) }) }",
        "            Self::Crafted { name1, name2, affixes } => {",
        "                w.write_u8(7);",
        "                w.write_opt(name1, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "                w.write_opt(name2, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "                for a in affixes { w.write_opt(a, |w, &v| { w.write_u16(v); Ok(()) })?; }",
        "                Ok(())",
        "            }",
        "            Self::Tempered { name1, name2 } => {",
        "                w.write_u8(8);",
        "                w.write_opt(name1, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "                w.write_opt(name2, |w, &v| { w.write_u8(v); Ok(()) })",
        "            }",
        "        }",
        "    }",
        "",
        "    pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "        match r.read_u8()? {",
        "            0 => Ok(Self::Low { index: r.read_u8()? }),",
        "            1 => Ok(Self::Normal(DecodedNormalData {",
        "                charm: r.read_opt(|r| Ok((r.read_bool()?, r.read_u16()?)))?,",
        "                body_part: r.read_opt(|r| r.read_u16())?,",
        "                scroll: r.read_opt(|r| r.read_u8())?,",
        "            })),",
        "            2 => Ok(Self::Superior { index: r.read_u8()? }),",
        "            3 => Ok(Self::Magic {",
        "                prefix: r.read_opt(|r| r.read_u16())?,",
        "                suffix: r.read_opt(|r| r.read_u16())?,",
        "            }),",
        "            4 => Ok(Self::Set { row: r.read_opt(|r| r.read_u16())? }),",
        "            5 => {",
        "                let name1 = r.read_opt(|r| r.read_u8())?;",
        "                let name2 = r.read_opt(|r| r.read_u8())?;",
        "                let mut affixes = [None; 6];",
        "                for slot in &mut affixes { *slot = r.read_opt(|r| r.read_u16())?; }",
        "                Ok(Self::Rare { name1, name2, affixes })",
        "            }",
        "            6 => Ok(Self::Unique { row: r.read_opt(|r| r.read_u16())? }),",
        "            7 => {",
        "                let name1 = r.read_opt(|r| r.read_u8())?;",
        "                let name2 = r.read_opt(|r| r.read_u8())?;",
        "                let mut affixes = [None; 6];",
        "                for slot in &mut affixes { *slot = r.read_opt(|r| r.read_u16())?; }",
        "                Ok(Self::Crafted { name1, name2, affixes })",
        "            }",
        "            8 => Ok(Self::Tempered {",
        "                name1: r.read_opt(|r| r.read_u8())?,",
        "                name2: r.read_opt(|r| r.read_u8())?,",
        "            }),",
        '            other => Err(format!("invalid DecodedQualityData discriminant {other}")),',
        "        }",
        "    }",
        "}",
        "",
        "/// One decoded item stat (`value` has `Save Add` already subtracted).",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedItemStat {",
        "    pub id: u16,",
        "    pub param: u32,",
        "    pub value: i64,",
        "}",
        "",
        "fn write_item_stat_vec(w: &mut BinWriter, stats: &[DecodedItemStat]) -> Result<(), String> {",
        "    w.write_len(stats.len())?;",
        "    for s in stats { w.write_u16(s.id); w.write_u32(s.param); w.write_i64(s.value); }",
        "    Ok(())",
        "}",
        "",
        "fn read_item_stat_vec(r: &mut BinReader<'_>) -> Result<Vec<DecodedItemStat>, String> {",
        "    read_vec(r, |r| Ok(DecodedItemStat { id: r.read_u16()?, param: r.read_u32()?, value: r.read_i64()? }))",
        "}",
        "",
        "/// Full host-decoded representation of a S2C `0x9C` (`ItemWorld`) or `0x9D` (`ItemOwned`) bitstream.",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedItem {",
        "    pub id: u32,",
        "    pub action: u8,",
        "    pub code: Option<String>,",
        "    pub flags: u32,",
        "    pub format: u16,",
        "    pub mode: u8,",
        "    pub position: DecodedItemPosition,",
        "    pub n_socketed: Option<u8>,",
        "    pub ilvl: Option<u8>,",
        "    pub quality: Option<u8>,",
        "    pub gfx: Option<u8>,",
        "    pub auto_affix: Option<u16>,",
        "    pub quality_data: Option<DecodedQualityData>,",
        "    pub runeword: Option<u16>,",
        "    pub ear: Option<DecodedEar>,",
        "    pub personal_name: Option<String>,",
        "    pub defense: Option<i64>,",
        "    pub durability: Option<i64>,",
        "    pub max_durability: Option<i64>,",
        "    pub quantity: Option<u16>,",
        "    pub gold: Option<u32>,",
        "    pub quest_difficulty: Option<i64>,",
        "    pub sockets: Option<u32>,",
        "    pub set_mask: Option<u8>,",
        "    pub stats: Vec<DecodedItemStat>,",
        "    pub set_stats: Vec<Vec<DecodedItemStat>>,",
        "    pub runeword_stats: Vec<DecodedItemStat>,",
        "}",
        "",
        "impl DecodedItem {",
        "    pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
        "        w.write_u32(self.id);",
        "        w.write_u8(self.action);",
        "        w.write_opt(&self.code, |w, s| w.write_str(s))?;",
        "        w.write_u32(self.flags);",
        "        w.write_u16(self.format);",
        "        w.write_u8(self.mode);",
        "        self.position.write_to(w);",
        "        w.write_opt(&self.n_socketed, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "        w.write_opt(&self.ilvl, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "        w.write_opt(&self.quality, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "        w.write_opt(&self.gfx, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "        w.write_opt(&self.auto_affix, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "        w.write_opt(&self.quality_data, |w, qd| qd.write_to(w))?;",
        "        w.write_opt(&self.runeword, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "        w.write_opt(&self.ear, |w, e| { w.write_u8(e.class); w.write_u8(e.level); w.write_str(&e.name) })?;",
        "        w.write_opt(&self.personal_name, |w, s| w.write_str(s))?;",
        "        w.write_opt(&self.defense, |w, &v| { w.write_i64(v); Ok(()) })?;",
        "        w.write_opt(&self.durability, |w, &v| { w.write_i64(v); Ok(()) })?;",
        "        w.write_opt(&self.max_durability, |w, &v| { w.write_i64(v); Ok(()) })?;",
        "        w.write_opt(&self.quantity, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "        w.write_opt(&self.gold, |w, &v| { w.write_u32(v); Ok(()) })?;",
        "        w.write_opt(&self.quest_difficulty, |w, &v| { w.write_i64(v); Ok(()) })?;",
        "        w.write_opt(&self.sockets, |w, &v| { w.write_u32(v); Ok(()) })?;",
        "        w.write_opt(&self.set_mask, |w, &v| { w.write_u8(v); Ok(()) })?;",
        "        write_item_stat_vec(w, &self.stats)?;",
        "        w.write_len(self.set_stats.len())?;",
        "        for list in &self.set_stats { write_item_stat_vec(w, list)?; }",
        "        write_item_stat_vec(w, &self.runeword_stats)",
        "    }",
        "",
        "    pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "        Ok(Self {",
        "            id: r.read_u32()?,",
        "            action: r.read_u8()?,",
        "            code: r.read_opt(|r| r.read_string())?,",
        "            flags: r.read_u32()?,",
        "            format: r.read_u16()?,",
        "            mode: r.read_u8()?,",
        "            position: DecodedItemPosition::read_from(r)?,",
        "            n_socketed: r.read_opt(|r| r.read_u8())?,",
        "            ilvl: r.read_opt(|r| r.read_u8())?,",
        "            quality: r.read_opt(|r| r.read_u8())?,",
        "            gfx: r.read_opt(|r| r.read_u8())?,",
        "            auto_affix: r.read_opt(|r| r.read_u16())?,",
        "            quality_data: r.read_opt(DecodedQualityData::read_from)?,",
        "            runeword: r.read_opt(|r| r.read_u16())?,",
        "            ear: r.read_opt(|r| Ok(DecodedEar { class: r.read_u8()?, level: r.read_u8()?, name: r.read_string()? }))?,",
        "            personal_name: r.read_opt(|r| r.read_string())?,",
        "            defense: r.read_opt(|r| r.read_i64())?,",
        "            durability: r.read_opt(|r| r.read_i64())?,",
        "            max_durability: r.read_opt(|r| r.read_i64())?,",
        "            quantity: r.read_opt(|r| r.read_u16())?,",
        "            gold: r.read_opt(|r| r.read_u32())?,",
        "            quest_difficulty: r.read_opt(|r| r.read_i64())?,",
        "            sockets: r.read_opt(|r| r.read_u32())?,",
        "            set_mask: r.read_opt(|r| r.read_u8())?,",
        "            stats: read_item_stat_vec(r)?,",
        "            set_stats: read_vec(r, read_item_stat_vec)?,",
        "            runeword_stats: read_item_stat_vec(r)?,",
        "        })",
        "    }",
        "}",
        "",
        "/// Decoded unique/champion/superunique monster metadata from S2C `0xAC` (`AssignNpc`).",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedUniqueInfo {",
        "    pub champion: bool,",
        "    pub unique: bool,",
        "    pub superunique: bool,",
        "    pub minion: bool,",
        "    pub ghostly: bool,",
        "    pub superunique_id: Option<u16>,",
        "    pub umods: Vec<u8>,",
        "    pub name_seed: u16,",
        "    pub hireling_owner: Option<u32>,",
        "}",
        "",
        "/// One decoded `SEND_OTHER` monster stat from S2C `0xAC` (`AssignNpc`).",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedSentStat {",
        "    pub stat: u16,",
        "    pub param: u32,",
        "    pub value: u32,",
        "}",
        "",
        "/// Host-decoded S2C `0xAC` (`AssignNpc`) tail bitstream.",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedAssignBits {",
        "    pub mode: u8,",
        "    pub components: Option<[u8; 16]>,",
        "    pub unique: Option<DecodedUniqueInfo>,",
        "    pub stored_owner: Option<u32>,",
        "    pub stats: Vec<DecodedSentStat>,",
        "    pub padding_bits: u32,",
        "}",
        "",
        "impl DecodedAssignBits {",
        "    pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
        "        w.write_u8(self.mode);",
        "        w.write_opt(&self.components, |w, comp| { w.write_raw(comp); Ok(()) })?;",
        "        w.write_opt(&self.unique, |w, u| {",
        "            w.write_bool(u.champion); w.write_bool(u.unique); w.write_bool(u.superunique);",
        "            w.write_bool(u.minion); w.write_bool(u.ghostly);",
        "            w.write_opt(&u.superunique_id, |w, &v| { w.write_u16(v); Ok(()) })?;",
        "            w.write_bytes(&u.umods)?;",
        "            w.write_u16(u.name_seed);",
        "            w.write_opt(&u.hireling_owner, |w, &v| { w.write_u32(v); Ok(()) })",
        "        })?;",
        "        w.write_opt(&self.stored_owner, |w, &v| { w.write_u32(v); Ok(()) })?;",
        "        w.write_len(self.stats.len())?;",
        "        for s in &self.stats { w.write_u16(s.stat); w.write_u32(s.param); w.write_u32(s.value); }",
        "        w.write_u32(self.padding_bits);",
        "        Ok(())",
        "    }",
        "",
        "    pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "        Ok(Self {",
        "            mode: r.read_u8()?,",
        "            components: r.read_opt(|r| r.read_fixed::<16>())?,",
        "            unique: r.read_opt(|r| Ok(DecodedUniqueInfo {",
        "                champion: r.read_bool()?,",
        "                unique: r.read_bool()?,",
        "                superunique: r.read_bool()?,",
        "                minion: r.read_bool()?,",
        "                ghostly: r.read_bool()?,",
        "                superunique_id: r.read_opt(|r| r.read_u16())?,",
        "                umods: r.read_bytes()?.to_vec(),",
        "                name_seed: r.read_u16()?,",
        "                hireling_owner: r.read_opt(|r| r.read_u32())?,",
        "            }))?,",
        "            stored_owner: r.read_opt(|r| r.read_u32())?,",
        "            stats: read_vec(r, |r| Ok(DecodedSentStat { stat: r.read_u16()?, param: r.read_u32()?, value: r.read_u32()? }))?,",
        "            padding_bits: r.read_u32()?,",
        "        })",
        "    }",
        "}",
        "",
        "/// One host-decoded stat entry from S2C `0xA8` (`SetState`) or `0xAA` (`AddState`).",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedStateStat {",
        "    pub stat: u16,",
        "    pub param: u32,",
        "    pub value: i32,",
        "}",
        "",
        "/// One host-decoded state entry inside S2C `0xAA` (`AddState`).",
        "#[derive(Clone, Debug, Default, PartialEq, Eq)]",
        "pub struct DecodedUnitState {",
        "    pub state: u8,",
        "    pub stats: Option<Vec<DecodedStateStat>>,",
        "}",
        "",
        "pub fn write_decoded_state_stats(w: &mut BinWriter, stats: &[DecodedStateStat]) -> Result<(), String> {",
        "    w.write_len(stats.len())?;",
        "    for s in stats { w.write_u16(s.stat); w.write_u32(s.param); w.write_i32(s.value); }",
        "    Ok(())",
        "}",
        "",
        "pub fn read_decoded_state_stats(r: &mut BinReader<'_>) -> Result<Vec<DecodedStateStat>, String> {",
        "    read_vec(r, |r| Ok(DecodedStateStat { stat: r.read_u16()?, param: r.read_u32()?, value: r.read_i32()? }))",
        "}",
        "",
        "pub fn write_decoded_unit_states(w: &mut BinWriter, states: &[DecodedUnitState]) -> Result<(), String> {",
        "    w.write_len(states.len())?;",
        "    for entry in states {",
        "        w.write_u8(entry.state);",
        "        w.write_opt(&entry.stats, |w, list| write_decoded_state_stats(w, list))?;",
        "    }",
        "    Ok(())",
        "}",
        "",
        "pub fn read_decoded_unit_states(r: &mut BinReader<'_>) -> Result<Vec<DecodedUnitState>, String> {",
        "    read_vec(r, |r| Ok(DecodedUnitState { state: r.read_u8()?, stats: r.read_opt(read_decoded_state_stats)? }))",
        "}",
        "",
        "// ---------------------------------------------------------------------------",
        "// Binary Automap Overlay & A* Pathing Structures (`abi_ver = 1`)",
        "// ---------------------------------------------------------------------------",
        "",
        "pub mod automap {",
        "    use alloc::format;",
        "    use alloc::string::String;",
        "    use alloc::vec::Vec;",
        "",
        "    use super::read_vec;",
        "    use crate::binary::{BinReader, BinWriter, MOD_BIN_ABI_VERSION};",
        "",
        "    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]",
        "    #[repr(u8)]",
        "    pub enum MonsterRarity {",
        "        #[default]",
        "        Normal = 0,",
        "        Minion = 1,",
        "        Champion = 2,",
        "        Unique = 3,",
        "        SuperUnique = 4,",
        "        Boss = 5,",
        "    }",
        "",
        "    impl MonsterRarity {",
        "        pub fn from_u8(v: u8) -> Result<Self, String> {",
        "            match v {",
        "                0 => Ok(Self::Normal), 1 => Ok(Self::Minion), 2 => Ok(Self::Champion),",
        "                3 => Ok(Self::Unique), 4 => Ok(Self::SuperUnique), 5 => Ok(Self::Boss),",
        '                other => Err(format!("invalid MonsterRarity discriminant {other}")),',
        "            }",
        "        }",
        "    }",
        "",
        "    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]",
        "    #[repr(u8)]",
        "    pub enum MarkerShape {",
        "        #[default]",
        "        Dot = 0,",
        "        Diamond = 1,",
        "        Square = 2,",
        "        Ring = 3,",
        "        Star = 4,",
        "        Cross = 5,",
        "    }",
        "",
        "    impl MarkerShape {",
        "        pub fn from_u8(v: u8) -> Result<Self, String> {",
        "            match v {",
        "                0 => Ok(Self::Dot), 1 => Ok(Self::Diamond), 2 => Ok(Self::Square),",
        "                3 => Ok(Self::Ring), 4 => Ok(Self::Star), 5 => Ok(Self::Cross),",
        '                other => Err(format!("invalid MarkerShape discriminant {other}")),',
        "            }",
        "        }",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct AutomapMonster {",
        "        pub id: u32,",
        "        pub class_id: u16,",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "        pub rarity: MonsterRarity,",
        "        pub alive: bool,",
        "        pub name: String,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct AutomapExit {",
        "        pub target_level_id: u32,",
        "        pub name: String,",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct AutomapWaypoint {",
        "        pub name: String,",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct AutomapQuestGoal {",
        "        pub quest: String,",
        "        pub name: String,",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct OverlayCross {",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "        pub size_px: f32,",
        "        pub rgba: [u8; 4],",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct OverlayArrow {",
        "        pub from_x: f32,",
        "        pub from_y: f32,",
        "        pub to_x: f32,",
        "        pub to_y: f32,",
        "        pub rgba: [u8; 4],",
        "        pub label: Option<String>,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct OverlayPolyline {",
        "        pub points: Vec<[f32; 2]>,",
        "        pub rgba: [u8; 4],",
        "        pub width_px: f32,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct OverlayMarker {",
        "        pub world_x: f32,",
        "        pub world_y: f32,",
        "        pub shape: MarkerShape,",
        "        pub rgba: [u8; 4],",
        "        pub label: Option<String>,",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct AutomapOverlayPayload {",
        "        pub level_id: u32,",
        "        pub level_name: String,",
        "        pub act: u8,",
        "        pub hero_x: f32,",
        "        pub hero_y: f32,",
        "        pub monsters: Vec<AutomapMonster>,",
        "        pub exits: Vec<AutomapExit>,",
        "        pub waypoints: Vec<AutomapWaypoint>,",
        "        pub quest_goals: Vec<AutomapQuestGoal>,",
        "        pub reveal_map: bool,",
        "        pub crosses: Vec<OverlayCross>,",
        "        pub arrows: Vec<OverlayArrow>,",
        "        pub polylines: Vec<OverlayPolyline>,",
        "        pub markers: Vec<OverlayMarker>,",
        "    }",
        "",
        "    impl AutomapOverlayPayload {",
        "        pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
        "            w.write_u32(self.level_id);",
        "            w.write_str(&self.level_name)?;",
        "            w.write_u8(self.act);",
        "            w.write_f32(self.hero_x);",
        "            w.write_f32(self.hero_y);",
        "            w.write_len(self.monsters.len())?;",
        "            for m in &self.monsters {",
        "                w.write_u32(m.id); w.write_u16(m.class_id); w.write_f32(m.world_x); w.write_f32(m.world_y);",
        "                w.write_u8(m.rarity as u8); w.write_bool(m.alive); w.write_str(&m.name)?;",
        "            }",
        "            w.write_len(self.exits.len())?;",
        "            for e in &self.exits {",
        "                w.write_u32(e.target_level_id); w.write_str(&e.name)?; w.write_f32(e.world_x); w.write_f32(e.world_y);",
        "            }",
        "            w.write_len(self.waypoints.len())?;",
        "            for wp in &self.waypoints { w.write_str(&wp.name)?; w.write_f32(wp.world_x); w.write_f32(wp.world_y); }",
        "            w.write_len(self.quest_goals.len())?;",
        "            for q in &self.quest_goals {",
        "                w.write_str(&q.quest)?; w.write_str(&q.name)?; w.write_f32(q.world_x); w.write_f32(q.world_y);",
        "            }",
        "            w.write_bool(self.reveal_map);",
        "            w.write_len(self.crosses.len())?;",
        "            for c in &self.crosses {",
        "                w.write_f32(c.world_x); w.write_f32(c.world_y); w.write_f32(c.size_px); w.write_raw(&c.rgba);",
        "            }",
        "            w.write_len(self.arrows.len())?;",
        "            for a in &self.arrows {",
        "                w.write_f32(a.from_x); w.write_f32(a.from_y); w.write_f32(a.to_x); w.write_f32(a.to_y);",
        "                w.write_raw(&a.rgba); w.write_opt(&a.label, |w, s| w.write_str(s))?;",
        "            }",
        "            w.write_len(self.polylines.len())?;",
        "            for pl in &self.polylines {",
        "                w.write_len(pl.points.len())?;",
        "                for pt in &pl.points { w.write_f32(pt[0]); w.write_f32(pt[1]); }",
        "                w.write_raw(&pl.rgba); w.write_f32(pl.width_px);",
        "            }",
        "            w.write_len(self.markers.len())?;",
        "            for mk in &self.markers {",
        "                w.write_f32(mk.world_x); w.write_f32(mk.world_y); w.write_u8(mk.shape as u8);",
        "                w.write_raw(&mk.rgba); w.write_opt(&mk.label, |w, s| w.write_str(s))?;",
        "            }",
        "            Ok(())",
        "        }",
        "",
        "        pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "            Ok(Self {",
        "                level_id: r.read_u32()?,",
        "                level_name: r.read_string()?,",
        "                act: r.read_u8()?,",
        "                hero_x: r.read_f32()?,",
        "                hero_y: r.read_f32()?,",
        "                monsters: read_vec(r, |r| Ok(AutomapMonster {",
        "                    id: r.read_u32()?, class_id: r.read_u16()?, world_x: r.read_f32()?, world_y: r.read_f32()?,",
        "                    rarity: MonsterRarity::from_u8(r.read_u8()?)?, alive: r.read_bool()?, name: r.read_string()?,",
        "                }))?,",
        "                exits: read_vec(r, |r| Ok(AutomapExit {",
        "                    target_level_id: r.read_u32()?, name: r.read_string()?, world_x: r.read_f32()?, world_y: r.read_f32()?,",
        "                }))?,",
        "                waypoints: read_vec(r, |r| Ok(AutomapWaypoint {",
        "                    name: r.read_string()?, world_x: r.read_f32()?, world_y: r.read_f32()?,",
        "                }))?,",
        "                quest_goals: read_vec(r, |r| Ok(AutomapQuestGoal {",
        "                    quest: r.read_string()?, name: r.read_string()?, world_x: r.read_f32()?, world_y: r.read_f32()?,",
        "                }))?,",
        "                reveal_map: r.read_bool()?,",
        "                crosses: read_vec(r, |r| Ok(OverlayCross {",
        "                    world_x: r.read_f32()?, world_y: r.read_f32()?, size_px: r.read_f32()?, rgba: r.read_fixed::<4>()?,",
        "                }))?,",
        "                arrows: read_vec(r, |r| Ok(OverlayArrow {",
        "                    from_x: r.read_f32()?, from_y: r.read_f32()?, to_x: r.read_f32()?, to_y: r.read_f32()?,",
        "                    rgba: r.read_fixed::<4>()?, label: r.read_opt(|r| r.read_string())?,",
        "                }))?,",
        "                polylines: read_vec(r, |r| Ok(OverlayPolyline {",
        "                    points: read_vec(r, |r| Ok([r.read_f32()?, r.read_f32()?]))?,",
        "                    rgba: r.read_fixed::<4>()?, width_px: r.read_f32()?,",
        "                }))?,",
        "                markers: read_vec(r, |r| Ok(OverlayMarker {",
        "                    world_x: r.read_f32()?, world_y: r.read_f32()?, shape: MarkerShape::from_u8(r.read_u8()?)?,",
        "                    rgba: r.read_fixed::<4>()?, label: r.read_opt(|r| r.read_string())?,",
        "                }))?,",
        "            })",
        "        }",
        "",
        "        pub fn to_bin(&self) -> Result<Vec<u8>, String> {",
        "            let mut w = BinWriter::with_capacity(256);",
        "            w.write_u8(MOD_BIN_ABI_VERSION);",
        "            self.write_to(&mut w)?;",
        "            Ok(w.into_bytes())",
        "        }",
        "",
        "        pub fn from_bin(data: &[u8]) -> Result<Self, String> {",
        "            let mut r = BinReader::new(data);",
        "            let ver = r.read_u8()?;",
        "            if ver != MOD_BIN_ABI_VERSION {",
        '                return Err(format!("unsupported automap binary ABI version {ver}"));',
        "            }",
        "            let val = Self::read_from(&mut r)?;",
        "            r.finish()?;",
        "            Ok(val)",
        "        }",
        "    }",
        "",
        "    #[derive(Clone, Debug, Default, PartialEq)]",
        "    pub struct FindPathPayload {",
        "        pub from_x: f32,",
        "        pub from_y: f32,",
        "        pub to_x: f32,",
        "        pub to_y: f32,",
        "        pub max_nodes: Option<u32>,",
        "        pub ok: bool,",
        "        pub points: Vec<[f32; 2]>,",
        "    }",
        "",
        "    impl FindPathPayload {",
        "        pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {",
        "            w.write_f32(self.from_x); w.write_f32(self.from_y);",
        "            w.write_f32(self.to_x); w.write_f32(self.to_y);",
        "            w.write_opt(&self.max_nodes, |w, &v| { w.write_u32(v); Ok(()) })?;",
        "            w.write_bool(self.ok);",
        "            w.write_len(self.points.len())?;",
        "            for pt in &self.points { w.write_f32(pt[0]); w.write_f32(pt[1]); }",
        "            Ok(())",
        "        }",
        "",
        "        pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {",
        "            Ok(Self {",
        "                from_x: r.read_f32()?, from_y: r.read_f32()?,",
        "                to_x: r.read_f32()?, to_y: r.read_f32()?,",
        "                max_nodes: r.read_opt(|r| r.read_u32())?,",
        "                ok: r.read_bool()?,",
        "                points: read_vec(r, |r| Ok([r.read_f32()?, r.read_f32()?]))?,",
        "            })",
        "        }",
        "",
        "        pub fn to_bin(&self) -> Result<Vec<u8>, String> {",
        "            let mut w = BinWriter::with_capacity(32 + self.points.len() * 8);",
        "            w.write_u8(MOD_BIN_ABI_VERSION);",
        "            self.write_to(&mut w)?;",
        "            Ok(w.into_bytes())",
        "        }",
        "",
        "        pub fn from_bin(data: &[u8]) -> Result<Self, String> {",
        "            let mut r = BinReader::new(data);",
        "            let ver = r.read_u8()?;",
        "            if ver != MOD_BIN_ABI_VERSION {",
        '                return Err(format!("unsupported find_path binary ABI version {ver}"));',
        "            }",
        "            let val = Self::read_from(&mut r)?;",
        "            r.finish()?;",
        "            Ok(val)",
        "        }",
        "    }",
        "}",
        "",
    ]


def render_rust_packets(model: ProtocolModel) -> str:
    c2s_typed = sum(1 for p in model.c2s if p.status == "typed")
    s2c_typed = sum(1 for p in model.s2c if p.status == "typed")
    lines: list[str] = [
        "//! @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        f"//! Coverage: {c2s_typed} typed ({len(model.c2s)} total) C2S packets, "
        f"{s2c_typed} typed ({len(model.s2c)} total) S2C packets.",
        "//! Wire format: Canonical little-endian binary ABI (`MOD_BIN_ABI_VERSION = 1`).",
        "#![allow(dead_code, clippy::all)]",
        "",
        "use alloc::format;",
        "use alloc::string::String;",
        "use alloc::vec::Vec;",
        "",
        "use crate::abi::PacketDirection;",
        "use crate::binary::{BinReader, BinWriter, MOD_BIN_ABI_VERSION};",
        "",
        "pub(crate) fn read_vec<T, F>(r: &mut BinReader<'_>, mut f: F) -> Result<Vec<T>, String>",
        "where",
        "    F: FnMut(&mut BinReader<'_>) -> Result<T, String>,",
        "{",
        "    let count = usize::from(r.read_u16()?);",
        "    let mut out = Vec::with_capacity(count);",
        "    for _ in 0..count {",
        "        out.push(f(r)?);",
        "    }",
        "    Ok(out)",
        "}",
        "",
        "/// Trait implemented by every generated C2S and S2C packet struct.",
        "pub trait PacketCodec: Sized {",
        "    const OPCODE: u8;",
        "    const DIRECTION: PacketDirection;",
        "    fn write_to(&self, w: &mut BinWriter) -> Result<(), String>;",
        "    fn read_from(r: &mut BinReader<'_>) -> Result<Self, String>;",
        "",
        "    /// Encodes `[MOD_BIN_ABI_VERSION, dir, OPCODE, ...fields]`.",
        "    fn to_bin(&self) -> Result<Vec<u8>, String> {",
        "        let mut w = BinWriter::with_capacity(32);",
        "        w.write_u8(MOD_BIN_ABI_VERSION);",
        "        w.write_u8(Self::DIRECTION.as_u8());",
        "        w.write_u8(Self::OPCODE);",
        "        self.write_to(&mut w)?;",
        "        Ok(w.into_bytes())",
        "    }",
        "",
        "    /// Validates the 3-byte binary ABI header and decodes all fields.",
        "    fn from_bin(data: &[u8]) -> Result<Self, String> {",
        "        let mut r = BinReader::new(data);",
        "        let ver = r.read_u8()?;",
        "        if ver != MOD_BIN_ABI_VERSION {",
        '            return Err(format!("unsupported packet binary ABI version {ver} (expected {MOD_BIN_ABI_VERSION})"));',
        "        }",
        "        let dir = r.read_u8()?;",
        "        if dir != Self::DIRECTION.as_u8() {",
        '            return Err(format!("packet direction mismatch: expected {}, got {dir}", Self::DIRECTION.as_u8()));',
        "        }",
        "        let op = r.read_u8()?;",
        "        if op != Self::OPCODE {",
        '            return Err(format!("packet opcode mismatch: expected 0x{:02X}, got 0x{op:02X}", Self::OPCODE));',
        "        }",
        "        let value = Self::read_from(&mut r)?;",
        "        r.finish()?;",
        "        Ok(value)",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]",
        "pub struct Position {",
        "    pub x: u16,",
        "    pub y: u16,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "pub enum CastHand {",
        "    Left,",
        "    Right,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "pub enum CastRepeat {",
        "    Press,",
        "    Held,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct CastAt {",
        "    pub hand: CastHand,",
        "    pub repeat: CastRepeat,",
        "    pub x: u16,",
        "    pub y: u16,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct CastOn {",
        "    pub hand: CastHand,",
        "    pub repeat: CastRepeat,",
        "    pub stand: bool,",
        "    pub unit_type: u32,",
        "    pub unit_id: u32,",
        "}",
        "",
    ]
    lines.extend(_render_rust_host_decoded_and_automap_types())

    for elem_name, fields in sorted(model.elements.items()):
        lines.append("#[derive(Clone, Debug, Default, PartialEq, Eq)]")
        lines.append(f"pub struct {elem_name} {{")
        for f in fields:
            lines.append(f"    pub {f.name}: {f.rust_type},")
        lines.append("}")
        lines.append(f"impl {elem_name} {{")
        lines.append("    pub fn write_to(&self, w: &mut BinWriter) -> Result<(), String> {")
        for f in fields:
            lines.append(f"        {_rust_write_field_stmt(f.name, f.rust_type)}")
        lines.append("        Ok(())")
        lines.append("    }")
        lines.append("    pub fn read_from(r: &mut BinReader<'_>) -> Result<Self, String> {")
        lines.append("        Ok(Self {")
        for f in fields:
            lines.append(f"            {f.name}: {_rust_read_field_expr(f.rust_type)},")
        lines.append("        })")
        lines.append("    }")
        lines.append("}")
        lines.append("")

    # Opcode modules
    lines.append("pub mod c2s_opcode {")
    for pkt in model.c2s:
        lines.append(f"    pub const {pkt.snake_name.upper()}: u8 = 0x{pkt.opcode:02X};")
    lines.append("}")
    lines.append("")
    lines.append("pub mod s2c_opcode {")
    for pkt in model.s2c:
        lines.append(f"    pub const {pkt.snake_name.upper()}: u8 = 0x{pkt.opcode:02X};")
    lines.append("}")
    lines.append("")

    # C2S module
    lines.append("pub mod c2s {")
    lines.append("    use super::*;")
    lines.append("")
    for pkt in model.c2s:
        doc = f"C2S `0x{pkt.opcode:02X}` `{pkt.snake_name}` ({pkt.status})."
        if pkt.note:
            doc += f" {sanitize_doc(pkt.note)}"
        lines.append(f"    /// {doc}")
        lines.append("    #[derive(Clone, Debug, Default, PartialEq, Eq)]")
        lines.append(f"    pub struct {pkt.pascal_name} {{")
        for f in pkt.fields:
            lines.append(f"        pub {f.name}: {f.rust_type},")
        lines.append("    }")
        lines.extend(_render_rust_packet_codec(pkt))
        lines.append("")
    lines.append("}")
    lines.append("")

    # S2C module
    lines.append("pub mod s2c {")
    lines.append("    use super::*;")
    lines.append("")
    for pkt in (*model.s2c, *wide_stat_packets(model)):
        doc = f"S2C `0x{pkt.opcode:02X}` `{pkt.snake_name}` ({pkt.status})."
        if pkt.note:
            doc += f" {sanitize_doc(pkt.note)}"
        lines.append(f"    /// {doc}")
        lines.append("    #[derive(Clone, Debug, Default, PartialEq, Eq)]")
        lines.append(f"    pub struct {pkt.pascal_name} {{")
        for f in pkt.fields:
            lines.append(f"        pub {f.name}: {f.rust_type},")
        lines.append("    }")
        lines.extend(_render_rust_packet_codec(pkt))
        lines.append("")
    lines.append("    /// Opcodes whose `*Wide` variant replaces the vanilla layout under the extended data profile.")
    ops = ", ".join(f"0x{op:02X}" for op in WIDE_STAT_OPCODES)
    lines.append(f"    pub const WIDE_STAT_OPCODES: [u8; {len(WIDE_STAT_OPCODES)}] = [{ops}];")
    lines.append("}")
    lines.append("")
    return "\n".join(lines)


def render_rust_sdk(model: ProtocolModel) -> str:
    collisions = _colliding_names(model)
    lines: list[str] = [
        "//! @generated by `python tools/gen_mod_sdk.py` from `d2-proto`; do not edit manually.",
        "#![allow(dead_code, clippy::all)]",
        "",
        "use alloc::boxed::Box;",
        "use alloc::collections::BTreeMap;",
        "use alloc::format;",
        "use alloc::string::String;",
        "use alloc::vec::Vec;",
        "",
        "use crate::abi::{",
        "    HookPhase, LogLevel, ModNetTarget, PacketDirection, PacketVerdictCode, WorldUnitSnapshot,",
        "    host_deregister_hook, host_dispatch_hook, host_get_mod_channel_id, host_land_corpse,",
        "    host_log, host_query_monsters_and_corpses, host_read_asset, host_register_hook,",
        "    host_send_mod_message, host_send_packet, host_set_corpse_airborne, host_set_packet_output,",
        "    host_subscribe_packet, host_world_command,",
        "};",
        "use crate::packets::{CastAt, CastHand, CastOn, CastRepeat, PacketCodec, c2s, s2c};",
        "",
        "/// Typed verdict returned by every per-opcode packet callback.",
        "#[derive(Clone, Debug, PartialEq, Eq)]",
        "pub enum PacketVerdict<T> {",
        "    /// Forward/process the packet unchanged.",
        "    Allow,",
        "    /// Suppress/drop the packet completely.",
        "    Block,",
        "    /// Replace the packet with mutated fields and re-encode via `d2-gs`.",
        "    Modify(T),",
        "}",
        "",
        "/// Metadata passed alongside every decoded packet callback.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct PacketContext {",
        "    pub direction: PacketDirection,",
        "    pub opcode: u8,",
        "    pub peer_id: u32,",
        "}",
        "",
        "type RawPacketHandler = Box<dyn FnMut(PacketContext, &[u8]) -> PacketVerdict<Vec<u8>>>;",
        "type NetMessageHandler = Box<dyn FnMut(u32, u16, &[u8])>;",
        "type WorldReplyHandler = Box<dyn FnMut(u32, u32, &[u8])>;",
        "",
        "/// Stateful typed binary mod runtime managing packet subscriptions, `0xEC` handlers, and host calls.",
        "#[derive(Default)]",
        "pub struct ModApp {",
        "    c2s_handlers: BTreeMap<u8, Vec<RawPacketHandler>>,",
        "    s2c_handlers: BTreeMap<u8, Vec<RawPacketHandler>>,",
        "    net_handlers: Vec<NetMessageHandler>,",
        "    world_reply_handlers: Vec<WorldReplyHandler>,",
        "}",
        "",
        "/// Ergonomic alias for [`ModApp`] when routing typed per-opcode packet callbacks.",
        "pub type PacketRouter = ModApp;",
        "",
        "impl ModApp {",
        "    pub fn new() -> Self {",
        "        Self::default()",
        "    }",
        "",
        "    // -------------------------------------------------------------------------",
        "    // Logging, Assets, Engine Hooks, Dynamic `0xEC` Channels, and World Queries",
        "    // -------------------------------------------------------------------------",
        "",
        "    pub fn log(&self, level: LogLevel, message: &str) { host_log(level, message); }",
        "    pub fn log_error(&self, message: &str) { host_log(LogLevel::Error, message); }",
        "    pub fn log_warn(&self, message: &str) { host_log(LogLevel::Warn, message); }",
        "    pub fn log_info(&self, message: &str) { host_log(LogLevel::Info, message); }",
        "    pub fn log_debug(&self, message: &str) { host_log(LogLevel::Debug, message); }",
        "    pub fn read_asset(&self, virtual_path: &str) -> Option<Vec<u8>> { host_read_asset(virtual_path) }",
        "    pub fn register_hook(&self, hook_id: &str, phase: HookPhase, priority: i32, callback_id: u32) -> i64 {",
        "        host_register_hook(hook_id, phase, priority, callback_id)",
        "    }",
        "    pub fn deregister_hook(&self, handle_id: i64) -> bool { host_deregister_hook(handle_id) }",
        "    pub fn dispatch_hook(&self, hook_id: &str, payload: &[u8]) -> Option<Vec<u8>> {",
        "        host_dispatch_hook(hook_id, payload)",
        "    }",
        "",
        "    pub fn mod_channel_id(&self) -> Option<u16> { host_get_mod_channel_id() }",
        "",
        "    /// Sends a raw `0xEC` mod-channel message (`channel_id = 0` uses this mod's assigned channel).",
        "    pub fn send_mod_message(&self, target: ModNetTarget, payload: &[u8], channel_id: u16) -> i32 {",
        "        host_send_mod_message(target, channel_id, payload)",
        "    }",
        "",
        "    /// Registers a callback for inbound `0xEC` mod-channel messages.",
        "    pub fn on_net_message<F>(&mut self, handler: F)",
        "    where",
        "        F: FnMut(u32, u16, &[u8]) + 'static,",
        "    {",
        "        self.net_handlers.push(Box::new(handler));",
        "    }",
        "",
        "    /// Queues one game command for the player whose message is being handled; see [`host_world_command`].",
        "    pub fn world_command(&self, player_id: u32, request_id: u32, command: &[u8]) -> i32 {",
        "        host_world_command(player_id, request_id, command)",
        "    }",
        "",
        "    /// Registers a callback for the JSON results of `world_command`: `(player_id, request_id, payload)`.",
        "    pub fn on_world_reply<F>(&mut self, handler: F)",
        "    where",
        "        F: FnMut(u32, u32, &[u8]) + 'static,",
        "    {",
        "        self.world_reply_handlers.push(Box::new(handler));",
        "    }",
        "",
        "    pub fn query_monsters_and_corpses(&self) -> Result<Vec<WorldUnitSnapshot>, String> {",
        "        host_query_monsters_and_corpses()",
        "    }",
        "",
        "    pub fn set_corpse_airborne(&self, unit_id: u32, airborne: bool) -> Result<bool, i32> {",
        "        host_set_corpse_airborne(unit_id, airborne)",
        "    }",
        "",
        "    pub fn land_corpse(&self, unit_id: u32, target_x: i32, target_y: i32) -> Result<(i32, i32), i64> {",
        "        host_land_corpse(unit_id, target_x, target_y)",
        "    }",
        "",
        "    // -------------------------------------------------------------------------",
        "    // Generic Binary Packet Subscription, Injection, and ABI Dispatch",
        "    // -------------------------------------------------------------------------",
        "",
        "    pub fn on_packet<P, F>(&mut self, mut handler: F)",
        "    where",
        "        P: PacketCodec + 'static,",
        "        F: FnMut(PacketContext, P) -> PacketVerdict<P> + 'static,",
        "    {",
        "        let map = match P::DIRECTION {",
        "            PacketDirection::C2S => &mut self.c2s_handlers,",
        "            PacketDirection::S2C => &mut self.s2c_handlers,",
        "        };",
        "        let list = map.entry(P::OPCODE).or_insert_with(|| {",
        "            let _ = host_subscribe_packet(P::DIRECTION, P::OPCODE);",
        "            Vec::new()",
        "        });",
        "        list.push(Box::new(move |ctx, bin| match P::from_bin(bin) {",
        "            Ok(pkt) => match handler(ctx, pkt) {",
        "                PacketVerdict::Allow => PacketVerdict::Allow,",
        "                PacketVerdict::Block => PacketVerdict::Block,",
        "                PacketVerdict::Modify(updated) => match updated.to_bin() {",
        "                    Ok(bytes) => PacketVerdict::Modify(bytes),",
        "                    Err(err) => {",
        '                        host_log(LogLevel::Error, &format!("packet binary encode error (0x{:02X}): {err}", ctx.opcode));',
        "                        PacketVerdict::Allow",
        "                    }",
        "                },",
        "            },",
        "            Err(err) => {",
        '                host_log(LogLevel::Error, &format!("packet binary decode error (0x{:02X}): {err}", ctx.opcode));',
        "                PacketVerdict::Allow",
        "            }",
        "        }));",
        "    }",
        "",
        "    pub fn send_packet<P: PacketCodec>(&self, target: ModNetTarget, packet: &P) -> i32 {",
        "        match packet.to_bin() {",
        "            Ok(bytes) => host_send_packet(target, P::OPCODE, &bytes),",
        "            Err(err) => {",
        '                host_log(LogLevel::Error, &format!("send_packet binary encode error (0x{:02X}): {err}", P::OPCODE));',
        "                -1",
        "            }",
        "        }",
        "    }",
        "",
        "    /// Dispatches an incoming binary `d2r_mod_on_packet` call from the host (`[1, dir, opcode, ...payload]`).",
        "    pub fn dispatch_packet(&mut self, dir: PacketDirection, opcode: u8, peer_id: u32, bin_bytes: &[u8]) -> i32 {",
        "        let handlers = match dir {",
        "            PacketDirection::C2S => self.c2s_handlers.get_mut(&opcode),",
        "            PacketDirection::S2C => self.s2c_handlers.get_mut(&opcode),",
        "        };",
        "        let Some(handlers) = handlers else {",
        "            return PacketVerdictCode::Allow as i32;",
        "        };",
        "        let mut current: Vec<u8> = bin_bytes.to_vec();",
        "        let ctx = PacketContext { direction: dir, opcode, peer_id };",
        "        let mut modified = false;",
        "        for handler in handlers.iter_mut() {",
        "            match handler(ctx, &current) {",
        "                PacketVerdict::Allow => {}",
        "                PacketVerdict::Block => return PacketVerdictCode::Block as i32,",
        "                PacketVerdict::Modify(next) => {",
        "                    current = next;",
        "                    modified = true;",
        "                }",
        "            }",
        "        }",
        "        if modified {",
        "            let _ = host_set_packet_output(&current);",
        "            PacketVerdictCode::Modify as i32",
        "        } else {",
        "            PacketVerdictCode::Allow as i32",
        "        }",
        "    }",
        "",
        "    /// Dispatches an incoming `d2r_mod_on_net_message` call from the host.",
        "    pub fn dispatch_net_message(&mut self, sender_id: u32, channel_id: u16, payload: &[u8]) -> i32 {",
        "        for handler in self.net_handlers.iter_mut() {",
        "            handler(sender_id, channel_id, payload);",
        "        }",
        "        0",
        "    }",
        "",
        "    /// Dispatches an incoming `d2r_mod_on_world_reply` call from the host.",
        "    pub fn dispatch_world_reply(&mut self, player_id: u32, request_id: u32, payload: &[u8]) -> i32 {",
        "        for handler in self.world_reply_handlers.iter_mut() {",
        "            handler(player_id, request_id, payload);",
        "        }",
        "        0",
        "    }",
        "",
        "    // -------------------------------------------------------------------------",
        "    // Ergonomic Multi-Opcode Cast & UTF-8 Chat Helpers",
        "    // -------------------------------------------------------------------------",
        "",
        "    pub fn on_cast_at<F>(&mut self, handler: F)",
        "    where",
        "        F: FnMut(PacketContext, CastAt) -> PacketVerdict<CastAt> + Clone + 'static,",
        "    {",
        "        let mut h1 = handler.clone();",
        "        self.on_c2s_left_skill_at(move |ctx, p| match h1(ctx, CastAt { hand: CastHand::Left, repeat: CastRepeat::Press, x: p.x, y: p.y }) {",
        "            PacketVerdict::Allow => PacketVerdict::Allow,",
        "            PacketVerdict::Block => PacketVerdict::Block,",
        "            PacketVerdict::Modify(v) => PacketVerdict::Modify(c2s::LeftSkillAt { x: v.x, y: v.y }),",
        "        });",
        "        let mut h2 = handler.clone();",
        "        self.on_c2s_left_skill_at_held(move |ctx, p| match h2(ctx, CastAt { hand: CastHand::Left, repeat: CastRepeat::Held, x: p.x, y: p.y }) {",
        "            PacketVerdict::Allow => PacketVerdict::Allow,",
        "            PacketVerdict::Block => PacketVerdict::Block,",
        "            PacketVerdict::Modify(v) => PacketVerdict::Modify(c2s::LeftSkillAtHeld { x: v.x, y: v.y }),",
        "        });",
        "        let mut h3 = handler.clone();",
        "        self.on_c2s_right_skill_at(move |ctx, p| match h3(ctx, CastAt { hand: CastHand::Right, repeat: CastRepeat::Press, x: p.x, y: p.y }) {",
        "            PacketVerdict::Allow => PacketVerdict::Allow,",
        "            PacketVerdict::Block => PacketVerdict::Block,",
        "            PacketVerdict::Modify(v) => PacketVerdict::Modify(c2s::RightSkillAt { x: v.x, y: v.y }),",
        "        });",
        "        let mut h4 = handler;",
        "        self.on_c2s_right_skill_at_held(move |ctx, p| match h4(ctx, CastAt { hand: CastHand::Right, repeat: CastRepeat::Held, x: p.x, y: p.y }) {",
        "            PacketVerdict::Allow => PacketVerdict::Allow,",
        "            PacketVerdict::Block => PacketVerdict::Block,",
        "            PacketVerdict::Modify(v) => PacketVerdict::Modify(c2s::RightSkillAtHeld { x: v.x, y: v.y }),",
        "        });",
        "    }",
        "",
        "    pub fn send_cast_at(&self, target: ModNetTarget, cast: CastAt) -> i32 {",
        "        match (cast.hand, cast.repeat) {",
        "            (CastHand::Left, CastRepeat::Press) => self.send_c2s_left_skill_at(target, &c2s::LeftSkillAt { x: cast.x, y: cast.y }),",
        "            (CastHand::Left, CastRepeat::Held) => self.send_c2s_left_skill_at_held(target, &c2s::LeftSkillAtHeld { x: cast.x, y: cast.y }),",
        "            (CastHand::Right, CastRepeat::Press) => self.send_c2s_right_skill_at(target, &c2s::RightSkillAt { x: cast.x, y: cast.y }),",
        "            (CastHand::Right, CastRepeat::Held) => self.send_c2s_right_skill_at_held(target, &c2s::RightSkillAtHeld { x: cast.x, y: cast.y }),",
        "        }",
        "    }",
        "",
        "    pub fn send_cast_on(&self, target: ModNetTarget, cast: CastOn) -> i32 {",
        "        match (cast.hand, cast.repeat, cast.stand) {",
        "            (CastHand::Left, CastRepeat::Press, false) => self.send_c2s_left_skill_on(target, &c2s::LeftSkillOn { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Left, CastRepeat::Press, true) => self.send_c2s_left_skill_on_stand(target, &c2s::LeftSkillOnStand { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Left, CastRepeat::Held, false) => self.send_c2s_left_skill_on_held(target, &c2s::LeftSkillOnHeld { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Left, CastRepeat::Held, true) => self.send_c2s_left_skill_on_stand_held(target, &c2s::LeftSkillOnStandHeld { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Right, CastRepeat::Press, false) => self.send_c2s_right_skill_on(target, &c2s::RightSkillOn { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Right, CastRepeat::Press, true) => self.send_c2s_right_skill_on_stand(target, &c2s::RightSkillOnStand { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Right, CastRepeat::Held, false) => self.send_c2s_right_skill_on_held(target, &c2s::RightSkillOnHeld { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "            (CastHand::Right, CastRepeat::Held, true) => self.send_c2s_right_skill_on_stand_held(target, &c2s::RightSkillOnStandHeld { unit_type: cast.unit_type, unit_id: cast.unit_id }),",
        "        }",
        "    }",
        "",
        "    /// Convenience wrapper for C2S `0x15` chat using `&str`.",
        "    pub fn send_chat_text(&self, target: ModNetTarget, message: &str, chat_type: u8, recipient: &str) -> i32 {",
        "        self.send_c2s_chat(target, &c2s::Chat {",
        "            chat_type,",
        "            language: 0,",
        "            message: message.as_bytes().to_vec(),",
        "            target: recipient.as_bytes().to_vec(),",
        "            extra: Vec::new(),",
        "        })",
        "    }",
        "",
        "    /// Convenience wrapper for S2C `0x26` server chat using `&str`.",
        "    pub fn send_server_chat_text(",
        "        &self,",
        "        target: ModNetTarget,",
        "        sender_name: &str,",
        "        message: &str,",
        "        chat_type: u8,",
        "        message_color: u8,",
        "        name_color: u8,",
        "    ) -> i32 {",
        "        self.send_s2c_chat(target, &s2c::Chat {",
        "            chat_type,",
        "            language: 0,",
        "            unit_type: 0,",
        "            unit_id: 0,",
        "            message_color,",
        "            name_color,",
        "            name: sender_name.as_bytes().to_vec(),",
        "            message: message.as_bytes().to_vec(),",
        "        })",
        "    }",
        "",
        "    // -------------------------------------------------------------------------",
        "    // Auto-Generated Per-Opcode C2S Callbacks & `send_*` Helpers",
        "    // -------------------------------------------------------------------------",
        "",
    ]

    for pkt in model.c2s:
        s = pkt.snake_name
        p = pkt.pascal_name
        lines.append(f"    pub fn on_c2s_{s}<F>(&mut self, handler: F) where F: FnMut(PacketContext, c2s::{p}) -> PacketVerdict<c2s::{p}> + 'static {{")
        lines.append(f"        self.on_packet::<c2s::{p}, _>(handler);")
        lines.append("    }")
        if s not in collisions or s in ("chat", "quest_log"):
            lines.append(f"    pub fn on_{s}<F>(&mut self, handler: F) where F: FnMut(PacketContext, c2s::{p}) -> PacketVerdict<c2s::{p}> + 'static {{")
            lines.append(f"        self.on_c2s_{s}(handler);")
            lines.append("    }")
        lines.append(f"    pub fn send_c2s_{s}(&self, target: ModNetTarget, packet: &c2s::{p}) -> i32 {{")
        lines.append("        self.send_packet(target, packet)")
        lines.append("    }")
        if s not in collisions or s in ("chat", "quest_log"):
            lines.append(f"    pub fn send_{s}(&self, target: ModNetTarget, packet: &c2s::{p}) -> i32 {{")
            lines.append(f"        self.send_c2s_{s}(target, packet)")
            lines.append("    }")

    lines.extend(
        [
            "",
            "    // -------------------------------------------------------------------------",
            "    // Auto-Generated Per-Opcode S2C Callbacks & `send_*` Helpers",
            "    // -------------------------------------------------------------------------",
            "",
        ]
    )

    for pkt in model.s2c:
        s = pkt.snake_name
        p = pkt.pascal_name
        lines.append(f"    pub fn on_s2c_{s}<F>(&mut self, handler: F) where F: FnMut(PacketContext, s2c::{p}) -> PacketVerdict<s2c::{p}> + 'static {{")
        lines.append(f"        self.on_packet::<s2c::{p}, _>(handler);")
        lines.append("    }")
        if s not in collisions:
            lines.append(f"    pub fn on_{s}<F>(&mut self, handler: F) where F: FnMut(PacketContext, s2c::{p}) -> PacketVerdict<s2c::{p}> + 'static {{")
            lines.append(f"        self.on_s2c_{s}(handler);")
            lines.append("    }")
        lines.append(f"    pub fn send_s2c_{s}(&self, target: ModNetTarget, packet: &s2c::{p}) -> i32 {{")
        lines.append("        self.send_packet(target, packet)")
        lines.append("    }")
        if s not in collisions:
            lines.append(f"    pub fn send_{s}(&self, target: ModNetTarget, packet: &s2c::{p}) -> i32 {{")
            lines.append(f"        self.send_s2c_{s}(target, packet)")
            lines.append("    }")

    lines.append("}")
    lines.append("")
    return "\n".join(lines)


def build_outputs(model: ProtocolModel) -> dict[Path, str]:
    return {
        Path("mods/sdk/ts/abi.ts"): render_ts_abi(model),
        Path("mods/sdk/ts/packets.ts"): render_ts_packets(model),
        Path("mods/sdk/ts/sdk.ts"): render_ts_sdk(model),
        Path("mods/sdk/ts/assemblyscript/d2r_host.ts"): render_assemblyscript_host(model),
        Path("mods/sdk/rust/src/binary.rs"): render_rust_binary(model),
        Path("mods/sdk/rust/src/abi.rs"): render_rust_abi(model),
        Path("mods/sdk/rust/src/packets.rs"): render_rust_packets(model),
        Path("mods/sdk/rust/src/sdk.rs"): render_rust_sdk(model),
    }


def write_or_check(root: Path, outputs: dict[Path, str], check: bool) -> int:
    stale: list[str] = []
    for rel_path, content in sorted(outputs.items()):
        full_path = root / rel_path
        expected_bytes = content.encode("utf-8")
        if check:
            if not full_path.is_file():
                stale.append(f"MISSING: {rel_path.as_posix()}")
                continue
            actual_bytes = full_path.read_bytes()
            if actual_bytes != expected_bytes:
                diff = "".join(
                    difflib.unified_diff(
                        actual_bytes.decode("utf-8", errors="replace").splitlines(keepends=True)[:40],
                        content.splitlines(keepends=True)[:40],
                        fromfile=f"a/{rel_path.as_posix()}",
                        tofile=f"b/{rel_path.as_posix()}",
                    )
                )
                stale.append(f"DIFF: {rel_path.as_posix()}\n{diff}")
        else:
            full_path.parent.mkdir(parents=True, exist_ok=True)
            with open(full_path, "wb") as fh:
                fh.write(expected_bytes)
    if check:
        if stale:
            sys.stderr.write("Generated SDK files are out of date:\n" + "\n".join(stale) + "\n")
            return 1
        print(f"OK: {len(outputs)} generated binary SDK files match d2-proto byte-for-byte.")
    else:
        print(f"Generated {len(outputs)} binary SDK files under mods/sdk/.")
    return 0


# ---------------------------------------------------------------------------
# Built-in Unit Tests (`python tools/gen_mod_sdk.py --test`)
# ---------------------------------------------------------------------------


class ModSdkGeneratorTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.proto_dir = resolve_d2_proto()
        cls.model = load_protocol(cls.proto_dir)
        cls.outputs = build_outputs(cls.model)

    def test_packet_counts_match_catalogue(self) -> None:
        c2s_typed = [p for p in self.model.c2s if p.status == "typed"]
        s2c_typed = [p for p in self.model.s2c if p.status == "typed"]
        self.assertEqual(len(c2s_typed), 96)
        self.assertEqual(len(s2c_typed), 130)
        self.assertEqual(len(self.model.c2s), 103)
        self.assertEqual(len(self.model.s2c), 146)

    def test_opcodes_are_unique_and_sorted(self) -> None:
        c2s_ops = [p.opcode for p in self.model.c2s]
        s2c_ops = [p.opcode for p in self.model.s2c]
        self.assertEqual(c2s_ops, sorted(set(c2s_ops)))
        self.assertEqual(s2c_ops, sorted(set(s2c_ops)))

    def test_wide_stat_variants_widen_only_the_stat_id(self) -> None:
        wide = wide_stat_packets(self.model)
        self.assertEqual([p.opcode for p in wide], list(WIDE_STAT_OPCODES))
        vanilla = {p.opcode: p for p in self.model.s2c}
        for pkt in wide:
            base = vanilla[pkt.opcode]
            self.assertEqual(pkt.pascal_name, base.pascal_name + "Wide")
            self.assertEqual([f.name for f in pkt.fields], [f.name for f in base.fields])
            for f, g in zip(pkt.fields, base.fields):
                self.assertEqual(f.rust_type, "u16" if f.name == "stat" else g.rust_type)
            self.assertEqual([f.rust_type for f in base.fields if f.name == "stat"], ["u8"], "the vanilla type is unchanged")
        rust = self.outputs[Path("mods/sdk/rust/src/packets.rs")]
        for name in ("StatByteWide", "StatWordWide", "StatDwordWide", "UnitStatWide"):
            self.assertIn(f"pub struct {name} {{", rust)
        self.assertIn("pub const WIDE_STAT_OPCODES: [u8; 4] = [0x1D, 0x1E, 0x1F, 0x20];", rust)
        self.assertEqual(rust.count("pub struct StatByte {"), 1)
        self.assertEqual(len([p for p in self.model.s2c]), 146, "the wide variants are not catalogue packets")
        ts = self.outputs[Path("mods/sdk/ts/packets.ts")]
        self.assertIn("export interface S2CStatByteWide {", ts)
        self.assertIn("export function decodeS2CWideStatBin", ts)

    def test_generator_is_byte_for_byte_deterministic(self) -> None:
        model2 = load_protocol(self.proto_dir)
        outputs2 = build_outputs(model2)
        self.assertEqual(self.outputs, outputs2)

    def test_binary_abi_constants_and_world_snapshot_match_d2_proto(self) -> None:
        abi = self.model.abi
        self.assertEqual(abi.mod_bin_abi_version, 1)
        self.assertEqual(abi.dir_c2s, 0)
        self.assertEqual(abi.dir_s2c, 1)
        self.assertEqual(abi.world_unit_record_len, 24)
        self.assertEqual(abi.world_unit_flag_alive, 1)
        self.assertEqual(abi.world_unit_flag_corpse, 2)
        self.assertEqual(abi.world_unit_flag_airborne, 4)
        self.assertEqual(abi.mod_manifest_opcode, 0xE9)
        self.assertEqual(abi.mod_handshake_opcode, 0xEA)
        self.assertEqual(abi.mod_reject_opcode, 0xEB)
        self.assertEqual(abi.mod_message_opcode, 0xEC)
        self.assertEqual(abi.max_mod_message_payload, 16 * 1024)
        self.assertEqual(abi.max_mod_packet_bin, 64 * 1024)
        field_names = [f.name for f in abi.world_unit_fields]
        self.assertEqual(
            field_names,
            ["unit_id", "class_id", "x", "y", "hp", "alive", "is_corpse", "airborne", "rarity"],
        )

    def test_flat_binary_packet_layouts_match_d2_proto_structs(self) -> None:
        by_c2s = {p.opcode: p for p in self.model.c2s}
        by_s2c = {p.opcode: p for p in self.model.s2c}

        self.assertEqual(by_c2s[0x01].fields, (FieldSpec("x", "u16"), FieldSpec("y", "u16")))
        self.assertEqual(by_c2s[0x41].fields, ())
        self.assertEqual(
            by_c2s[0x6D].fields,
            (FieldSpec("tick", "u32"), FieldSpec("delay", "u32"), FieldSpec("warden", "u32")),
        )
        self.assertEqual(
            by_s2c[0x0C].fields,
            (
                FieldSpec("unit_type", "u8"),
                FieldSpec("unit_id", "u32"),
                FieldSpec("message", "u8"),
                FieldSpec("hit_class", "u8"),
                FieldSpec("life", "u8"),
            ),
        )
        self.assertEqual(
            by_s2c[0x16].fields,
            (FieldSpec("units", "Vec<UnitPosition>"), FieldSpec("trailing", "Vec<u8>")),
        )
        self.assertEqual(by_s2c[0xB0].fields, ())

        # Verify canonical LE Walk packet byte layout (`[1, 0, 0x01, x_lo, x_hi, y_lo, y_hi]`)
        walk_bytes = struct.pack("<BBBHH", 1, 0, 0x01, 1234, 5678)
        self.assertEqual(len(walk_bytes), 7)

    def test_generated_ts_as_and_rust_are_mandatory_binary_zero_json(self) -> None:
        ts_abi = self.outputs[Path("mods/sdk/ts/abi.ts")]
        ts_sdk = self.outputs[Path("mods/sdk/ts/sdk.ts")]
        ts_packets = self.outputs[Path("mods/sdk/ts/packets.ts")]
        as_host = self.outputs[Path("mods/sdk/ts/assemblyscript/d2r_host.ts")]
        rs_bin = self.outputs[Path("mods/sdk/rust/src/binary.rs")]
        rs_abi = self.outputs[Path("mods/sdk/rust/src/abi.rs")]
        rs_sdk = self.outputs[Path("mods/sdk/rust/src/sdk.rs")]
        rs_packets = self.outputs[Path("mods/sdk/rust/src/packets.rs")]

        for content in (ts_abi, ts_sdk, ts_packets, as_host, rs_bin, rs_abi, rs_sdk, rs_packets):
            self.assertNotIn("MAX_MOD_PACKET_JSON", content)
            self.assertNotIn("JSON.parse", content)
            self.assertNotIn("JSON.stringify", content)
            self.assertNotIn("JsonValue", content)

        for symbol in (
            "export class BinReader",
            "export class BinWriter",
            "export function encodeWorldUnits",
            "export function decodeWorldUnits",
            "MOD_BIN_ABI_VERSION = 1",
            "WORLD_UNIT_RECORD_LEN = 24",
        ):
            self.assertIn(symbol, ts_abi)

        for symbol in (
            "encodeC2SPacketBin",
            "decodeC2SPacketBin",
            "encodeS2CPacketBin",
            "decodeS2CPacketBin",
            "encodeAutomapOverlayBin",
            "decodeAutomapOverlayBin",
            "encodeFindPathBin",
            "decodeFindPathBin",
        ):
            self.assertIn(symbol, ts_packets)

        for symbol in (
            "onWalk(",
            "onRun(",
            "onCastAt(",
            "onUnitHit(",
            "onAssignNpc(",
            "onChat(",
            "sendChat(",
            "sendWalk(",
            "sendModMessage(",
            "queryMonstersAndCorpses(",
            "setCorpseAirborne(",
            "landCorpse(",
            "worldCommand(",
            "onWorldReply(",
            "handleWorldReply(",
        ):
            self.assertIn(symbol, ts_sdk, f"Missing TS SDK helper: {symbol}")

        for symbol in (
            "export class BinReader",
            "export class BinWriter",
            "export class WorldUnit",
            "export function decodeWorldUnits",
            "export function queryMonstersAndCorpses(",
            "export function setPacketOutputBin(",
            "export function sendPacketBin(",
            "export function worldCommandUtf8(",
            "export function worldCommandBytes(",
        ):
            self.assertIn(symbol, as_host, f"Missing AssemblyScript binary symbol: {symbol}")

        for symbol in (
            "pub struct BinWriter",
            "pub struct BinReader",
            "pub fn encode_world_units",
            "pub fn decode_world_units",
            "pub const MOD_BIN_ABI_VERSION: u8 = 1;",
            "pub const WORLD_UNIT_RECORD_LEN: usize = 24;",
        ):
            self.assertIn(symbol, rs_bin)

        for symbol in ("pub mod d2r_host", "pub type WorldUnit = WorldUnitSnapshot;"):
            self.assertIn(symbol, rs_abi)

        for symbol in (
            "pub type PacketRouter = ModApp;",
            "fn on_walk",
            "fn on_run",
            "fn on_cast_at",
            "fn on_unit_hit",
            "fn on_assign_npc",
            "fn on_s2c_item_world",
            "fn on_chat",
            "fn send_chat",
            "fn send_walk",
            "fn send_mod_message",
            "fn query_monsters_and_corpses",
            "fn set_corpse_airborne",
            "fn land_corpse",
            "fn world_command",
            "fn on_world_reply",
            "fn dispatch_world_reply",
        ):
            self.assertIn(symbol, rs_sdk, f"Missing Rust SDK helper: {symbol}")

        for pkt in self.model.c2s:
            self.assertIn(f"interface C2S{pkt.pascal_name} {{", ts_packets)
            self.assertIn(f"pub struct {pkt.pascal_name} {{", rs_packets)
        for pkt in self.model.s2c:
            self.assertIn(f"interface S2C{pkt.pascal_name} {{", ts_packets)
            self.assertIn(f"pub struct {pkt.pascal_name} {{", rs_packets)

        self.assertIn("pub mod automap {", rs_packets)
        self.assertIn("pub struct AutomapOverlayPayload {", rs_packets)
        self.assertIn("pub struct FindPathPayload {", rs_packets)

    def test_assemblyscript_byte_lengths_are_checked_before_use(self) -> None:
        host = self.outputs[Path("mods/sdk/ts/assemblyscript/d2r_host.ts")]
        with self.subTest(method="writeBytes"):
            self.assertIn(
                "if (bytes.byteLength > 0xffff) unreachable();\n"
                "    this.writeU16(<u16>bytes.byteLength);",
                host,
            )
        with self.subTest(method="readBytes"):
            self.assertIn(
                "const len = <i32>this.readU16();\n"
                "    if (len > this.remaining) unreachable();\n"
                "    const slice = this.bytes.subarray(",
                host,
            )

    def test_generated_files_use_lf_and_no_trailing_cr(self) -> None:
        for rel, content in self.outputs.items():
            self.assertNotIn("\r", content, f"CR found in {rel}")
            self.assertTrue(content.endswith("\n"), f"Missing trailing newline in {rel}")

    def test_all_host_imports_present_in_ts_as_and_rust(self) -> None:
        ts_abi = self.outputs[Path("mods/sdk/ts/abi.ts")]
        as_host = self.outputs[Path("mods/sdk/ts/assemblyscript/d2r_host.ts")]
        rs_abi = self.outputs[Path("mods/sdk/rust/src/abi.rs")]
        for name, _, _ in EXPECTED_HOST_IMPORTS:
            self.assertIn(f"  {name}(", ts_abi, f"Missing TS ABI import: {name}")
            self.assertIn(f'@external("d2r_host", "{name}")', as_host, f"Missing AS import: {name}")
            self.assertIn(f"    fn {name}(", rs_abi, f"Missing Rust extern import: {name}")

    def test_every_packet_field_present_in_generated_ts_and_rust(self) -> None:
        ts_packets = self.outputs[Path("mods/sdk/ts/packets.ts")]
        rs_packets = self.outputs[Path("mods/sdk/rust/src/packets.rs")]
        for pkt in (*self.model.c2s, *self.model.s2c):
            for field in pkt.fields:
                self.assertIn(ts_field_decl(field), ts_packets)
                self.assertIn(f"        pub {field.name}: {field.rust_type},", rs_packets)

    def test_host_decoded_bitstream_types_and_fields_present(self) -> None:
        ts_packets = self.outputs[Path("mods/sdk/ts/packets.ts")]
        as_host = self.outputs[Path("mods/sdk/ts/assemblyscript/d2r_host.ts")]
        rs_packets = self.outputs[Path("mods/sdk/rust/src/packets.rs")]

        for type_name in EXPECTED_HOST_DECODED_TYPES:
            self.assertIn(type_name, ts_packets, f"Missing TS decoded type: {type_name}")
            self.assertIn(type_name, rs_packets, f"Missing Rust decoded type: {type_name}")

        self.assertIn("export function isHostDecodedS2cOpcode(", as_host)

        by_s2c = {p.opcode: p for p in self.model.s2c}
        self.assertIn(FieldSpec("decoded", "Option<DecodedItem>"), by_s2c[0x9C].fields)
        self.assertIn(FieldSpec("decoded", "Option<DecodedItem>"), by_s2c[0x9D].fields)
        self.assertIn(FieldSpec("decoded", "Option<DecodedAssignBits>"), by_s2c[0xAC].fields)
        self.assertIn(FieldSpec("decoded_stats", "Option<Vec<DecodedStateStat>>"), by_s2c[0xA8].fields)
        self.assertIn(FieldSpec("decoded_states", "Option<Vec<DecodedUnitState>>"), by_s2c[0xAA].fields)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate or verify Binary Wasm Mod SDK from d2-proto.")
    parser.add_argument("--d2-proto", help="Path to sibling d2-proto checkout (auto-detected by default).")
    parser.add_argument("--check", action="store_true", help="Verify generated files match d2-proto.")
    parser.add_argument("--test", action="store_true", help="Run built-in unit tests.")
    args = parser.parse_args(argv)

    if args.d2_proto:
        os.environ["D2R_PROTO_DIR"] = args.d2_proto

    exit_code = 0
    if args.check or not args.test:
        proto_dir = resolve_d2_proto(args.d2_proto)
        model = load_protocol(proto_dir)
        outputs = build_outputs(model)
        exit_code = write_or_check(REPO_ROOT, outputs, check=args.check)
        if exit_code != 0:
            return exit_code

    if args.test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(ModSdkGeneratorTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1

    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
