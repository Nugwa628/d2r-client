#!/usr/bin/env python3
"""Deterministic Markdown + static HTML Mod Wiki generator for d2r-client.

Introspects live protocol specifications and source files from `d2-proto` and
`d2r-client` (zero external Python dependencies; standard library only):
  - `tools/gen_mod_sdk.py` (protocol catalogue model, ABI verification, SDK names)
  - `../d2-proto/spec/d2gs/*.toml` (catalogue, 0xE9-0xEC mod frames, monster status)
  - `../d2-proto/crates/d2-mod/src/{wasm_host,net,hooks,plugin,data_patch}.rs`
  - `../d2-proto/crates/d2-gs/src/{d2r,d2r_events,d2r_mods,d2gs,skill_casts}.rs`
  - `../d2-proto/crates/d2-items/src/{items,item_codec}.rs`
  - `../d2-proto/crates/d2-bnet/src/mcp_client.rs`
  - `../d2-proto/crates/d2-save/src/d2r.rs`
  - `src/ui/{automap_wasm_bridge,automap_overlay_draw}.rs`
  - `src/mods/ragdoll_physics.rs`
  - `mods/{maphack,ragdoll-physics,sdk/examples/*}/mod.toml`

Generates:
  - Agent- and GitHub-readable Markdown pages under `docs/mod-wiki/*.md`
  - Self-contained, offline-browsable, GitHub Pages-ready HTML site under
    `docs/mod-wiki/html/` (including `.nojekyll`, `search-index.json`, and `assets/`)

Usage:
  python tools/gen_mod_wiki.py            # Regenerate all Markdown + HTML pages
  python tools/gen_mod_wiki.py --check    # Verify outputs match byte-for-byte
  python tools/gen_mod_wiki.py --test     # Run link, anchor, search, and determinism tests
"""
from __future__ import annotations

import argparse
import difflib
import html
import json
import re
import sys
import tomllib
import unittest
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
WIKI_DIR = REPO_ROOT / "docs" / "mod-wiki"
HTML_DIR = WIKI_DIR / "html"

if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import gen_mod_sdk as sdk  # noqa: E402


# ---------------------------------------------------------------------------
# Wiki Page Sitemap & Hierarchical Sidebar Tree
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class PageMeta:
    slug: str
    title: str
    nav_label: str
    group: str
    summary: str


@dataclass(frozen=True)
class SidebarSubentry:
    label: str
    href: str  # Strictly relative HTML href (e.g. "./opcodes-c2s.html#subsystem-movement")
    md_href: str  # Corresponding relative Markdown href (e.g. "opcodes-c2s.md#subsystem-movement")


@dataclass(frozen=True)
class SidebarCategory:
    id: str
    title: str
    page_slugs: tuple[str, ...]
    primary_href: str
    primary_md: str
    summary: str
    subentries: tuple[SidebarSubentry, ...]


PAGES: tuple[PageMeta, ...] = (
    PageMeta(
        slug="index",
        title="D2R Modding Wiki",
        nav_label="Overview & Architecture",
        group="Getting Started",
        summary="3-tier mod system, mandatory binary Wasm ABI v1, Rust & TS/AS SDKs, and quickstart.",
    ),
    PageMeta(
        slug="api-wasm-abi",
        title="Core Wasm Binary ABI & Host Imports",
        nav_label="Core Wasm ABI (v1)",
        group="Wasm ABI & Mod Protocol",
        summary="Mandatory binary ABI v1 layout, 13 d2r_host imports, 8 guest exports, 24-byte WorldUnit records, and 256-bit masks.",
    ),
    PageMeta(
        slug="api-mod-protocol",
        title="D2R Mod Protocol (0xE9-0xEC)",
        nav_label="Mod Protocol (0xE9-0xEC)",
        group="Wasm ABI & Mod Protocol",
        summary="Native D2RX negotiation, 0xE9/0xEA/0xEB handshake, dynamic u16 0xEC channels, and ragdoll sub-opcodes.",
    ),
    PageMeta(
        slug="api-automap-and-world",
        title="Automap, World & Pathfinding API",
        nav_label="Automap & World API",
        group="Automap & World API",
        summary="Binary automap.overlay & pathfinding ABI v1, mod:automap.* host services, 6-tier rarity, A* pathing, and overlay primitives.",
    ),
    PageMeta(
        slug="opcodes-c2s",
        title="C2S Opcodes Reference",
        nav_label="C2S Opcodes (103)",
        group="C2S Opcodes & Callbacks",
        summary="All 96 typed (103 total) client-to-server D2GS opcodes grouped by subsystem with binary ABI v1 layouts and Rust/TS SDK callbacks.",
    ),
    PageMeta(
        slug="opcodes-s2c",
        title="S2C Opcodes Reference",
        nav_label="S2C Opcodes (146)",
        group="S2C Opcodes & Callbacks",
        summary="All 130 typed (146 total) server-to-client D2GS opcodes grouped by subsystem with binary ABI v1 layouts and Rust/TS SDK callbacks.",
    ),
    PageMeta(
        slug="value-tables-and-enums",
        title="Value Tables & Protocol Enums",
        nav_label="Value Tables & Enums",
        group="Value Tables & Enums",
        summary="Protocol enums, item flags/qualities/modes/body-locs, capabilities, classes, and immunities.",
    ),
    PageMeta(
        slug="showcase-mods",
        title="Showcase Mods & Binary SDK Examples",
        nav_label="Showcase Mods & SDKs",
        group="Showcase Mods & Examples",
        summary="Walkthroughs of ragdoll-physics, maphack, and the Rust (d2r-mod-sdk) & TypeScript/AssemblyScript binary SDK examples.",
    ),
)

PAGE_SLUGS: frozenset[str] = frozenset(p.slug for p in PAGES)


def _sub(label: str, slug: str, anchor: str = "") -> SidebarSubentry:
    frag = f"#{anchor}" if anchor else ""
    return SidebarSubentry(label=label, href=f"./{slug}.html{frag}", md_href=f"{slug}.md{frag}")


SIDEBAR_TREE: tuple[SidebarCategory, ...] = (
    SidebarCategory(
        id="getting-started",
        title="Getting Started",
        page_slugs=("index",),
        primary_href="./index.html",
        primary_md="index.md",
        summary="Unified 3-tier mod architecture, 2-layer Wasm SDK model, and package quickstart.",
        subentries=(
            _sub("Overview", "index", "at-a-glance"),
            _sub("3-Tier Architecture", "index", "architecture-3-tier-mod-system"),
            _sub("2-Layer Wasm Model", "index", "architecture-2-layer-wasm-mod-model"),
            _sub("Quickstart", "index", "quickstart-minimal-wasm-mod-package"),
        ),
    ),
    SidebarCategory(
        id="wasm-abi-protocol",
        title="Wasm ABI & Mod Protocol",
        page_slugs=("api-wasm-abi", "api-mod-protocol"),
        primary_href="./api-wasm-abi.html",
        primary_md="api-wasm-abi.md",
        summary="Low-level Core Wasm imports/exports, 256-bit masks, 0xE9-0xEB negotiation, and 0xEC channels.",
        subentries=(
            _sub("Binary ABI v1 Layout", "api-wasm-abi", "mandatory-binary-abi-v1-encoding"),
            _sub("Host Imports (13)", "api-wasm-abi", "host-imports-module-d2r_host"),
            _sub("Guest Exports (8)", "api-wasm-abi", "guest-exports"),
            _sub("Verdicts & 256-Bit Masks", "api-wasm-abi", "verdicts-and-256-bit-opcode-masks"),
            _sub("24-Byte WorldUnit Records", "api-wasm-abi", "worldunit-binary-layout-query_monsters_and_corpses"),
            _sub("Execution Limits", "api-wasm-abi", "execution-limits-and-sandboxing"),
            _sub("0xE9-0xEB Handshake", "api-mod-protocol", "handshake-sequence"),
            _sub("0xEC Channels", "api-mod-protocol", "dynamic-u16-modmessage-0xec-channels"),
            _sub("Corpse Transport (0x01-0x03)", "api-mod-protocol", "corpse-transport-walkthrough"),
        ),
    ),
    SidebarCategory(
        id="automap-world",
        title="Automap & World API",
        page_slugs=("api-automap-and-world",),
        primary_href="./api-automap-and-world.html",
        primary_md="api-automap-and-world.md",
        summary="Full automap reveal, live monster rarity queries, DRLG objectives, A* pathing, and vector overlays.",
        subentries=(
            _sub("Full Reveal & Host Services", "api-automap-and-world", "full-reveal-and-host-services"),
            _sub("Monster & Corpse Queries", "api-automap-and-world", "monster-and-rarity-queries"),
            _sub("Exits & Quest Goals", "api-automap-and-world", "exits-waypoints-and-quest-goals"),
            _sub("A* Pathfinding", "api-automap-and-world", "a-star-pathfinding"),
            _sub("Overlay Primitives", "api-automap-and-world", "overlay-primitives"),
        ),
    ),
    SidebarCategory(
        id="c2s-opcodes",
        title="C2S Opcodes & Callbacks",
        page_slugs=("opcodes-c2s",),
        primary_href="./opcodes-c2s.html",
        primary_md="opcodes-c2s.md",
        summary="All 96 typed (103 total) Client-to-Server packets with binary ABI v1 layouts and Rust/TS SDK callbacks.",
        subentries=(
            _sub("Movement", "opcodes-c2s", "subsystem-movement"),
            _sub("Skills & Combat", "opcodes-c2s", "subsystem-skills-and-combat"),
            _sub("Items & Inventory", "opcodes-c2s", "subsystem-items-and-inventory"),
            _sub("NPC, Vendor & Trade", "opcodes-c2s", "subsystem-npc-vendor-and-trade"),
            _sub("Party & Chat", "opcodes-c2s", "subsystem-party-and-chat"),
            _sub("Quests & Waypoints", "opcodes-c2s", "subsystem-quests-and-waypoints"),
            _sub("Session & D2R 3.4 Native", "opcodes-c2s", "subsystem-d2r-34-native"),
        ),
    ),
    SidebarCategory(
        id="s2c-opcodes",
        title="S2C Opcodes & Callbacks",
        page_slugs=("opcodes-s2c",),
        primary_href="./opcodes-s2c.html",
        primary_md="opcodes-s2c.md",
        summary="All 130 typed (146 total) Server-to-Client packets with binary ABI v1 layouts and Rust/TS SDK callbacks.",
        subentries=(
            _sub("World & Rooms", "opcodes-s2c", "subsystem-world-and-rooms"),
            _sub("Monsters & Units", "opcodes-s2c", "subsystem-monsters-and-units"),
            _sub("Combat, Skills & States", "opcodes-s2c", "subsystem-combat-skills-and-states"),
            _sub("Items & Equipment", "opcodes-s2c", "subsystem-items-and-equipment"),
            _sub("NPC, Vendor & Trade", "opcodes-s2c", "subsystem-npc-vendor-and-trade"),
            _sub("Party, Chat & Quests", "opcodes-s2c", "subsystem-party-chat-and-quests"),
            _sub("Session & D2R 3.4 Native", "opcodes-s2c", "subsystem-d2r-34-native"),
            _sub("Host-Decoded Bitstreams", "opcodes-s2c", "host-decoded-bitstream-schemas"),
        ),
    ),
    SidebarCategory(
        id="value-tables",
        title="Value Tables & Enums",
        page_slugs=("value-tables-and-enums",),
        primary_href="./value-tables-and-enums.html",
        primary_md="value-tables-and-enums.md",
        summary="Protocol enums, item bitfields, rarity tiers, immunity masks, capabilities, and classes.",
        subentries=(
            _sub("Unit Types", "value-tables-and-enums", "unit-types"),
            _sub("Item Actions", "value-tables-and-enums", "item-actions"),
            _sub("Item Flags", "value-tables-and-enums", "item-flags"),
            _sub("Item Qualities", "value-tables-and-enums", "item-qualities"),
            _sub("Item Modes & BodyLocs", "value-tables-and-enums", "item-modes"),
            _sub("Monster Rarity", "value-tables-and-enums", "monster-rarity"),
            _sub("Immunity Bits", "value-tables-and-enums", "immunity-bits"),
            _sub("Capabilities", "value-tables-and-enums", "capabilities"),
            _sub("Classes, Difficulties & Editions", "value-tables-and-enums", "classes-difficulties-and-editions"),
            _sub("Mod Protocol Codes", "value-tables-and-enums", "mod-protocol-codes"),
        ),
    ),
    SidebarCategory(
        id="showcase-mods",
        title="Showcase Mods & SDKs",
        page_slugs=("showcase-mods",),
        primary_href="./showcase-mods.html",
        primary_md="showcase-mods.md",
        summary="Walkthroughs of ragdoll-physics (Idea by 4Spartah), maphack (Dr0), and the Rust & TypeScript/AssemblyScript binary SDK examples.",
        subentries=(
            _sub("ragdoll-physics", "showcase-mods", "ragdoll-physics"),
            _sub("maphack (Tier 2 Wasm)", "showcase-mods", "maphack"),
            _sub("Rust Wasm SDK (d2r-mod-sdk)", "showcase-mods", "rust-wasm-sdk-d2r-mod-sdk"),
            _sub("TS / AssemblyScript Binary SDK", "showcase-mods", "typescript-and-assemblyscript-binary-sdk"),
        ),
    ),
)


# ---------------------------------------------------------------------------
# Subsystem Classification for C2S (103) and S2C (146) Opcodes
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SubsystemSpec:
    key: str
    heading: str
    description: str


C2S_SUBSYSTEMS: tuple[SubsystemSpec, ...] = (
    SubsystemSpec("movement", "Subsystem: Movement", "Walking, running, entity interaction, door closing, resurrection, stamina, and position updates."),
    SubsystemSpec("skills-and-combat", "Subsystem: Skills and Combat", "Left/right skill casts (point & unit, held & Shift-stand), skill selection, stat/skill points, hotkeys, and weapon switch."),
    SubsystemSpec("items-and-inventory", "Subsystem: Items and Inventory", "Item pickup/drop, inventory/belt/body/cube transfers, socketing, identification, stacking, and gold drops."),
    SubsystemSpec("npc-vendor-and-trade", "Subsystem: NPC, Vendor and Trade", "NPC dialogs, buying/selling, Cain identify, repair, gambling, trade/UI buttons, and mercenary hiring/resurrection."),
    SubsystemSpec("party-and-chat", "Subsystem: Party and Chat", "Chat messages, overhead text, character voice phrases, squelch/hostile toggles, and party actions."),
    SubsystemSpec("quests-and-waypoints", "Subsystem: Quests and Waypoints", "Quest logs, quest messages, town portal actions, and waypoint travel."),
    SubsystemSpec("d2r-34-native", "Subsystem: D2R 3.4 Native", "Session lifecycle, reserved/diagnostic frames, and native D2R 3.4 C2S extensions (0xE8, 0xEA, 0xEC)."),
)

S2C_SUBSYSTEMS: tuple[SubsystemSpec, ...] = (
    SubsystemSpec("world-and-rooms", "Subsystem: World and Rooms", "Game bootstrap, act loading, room add/remove, world objects, warps, portals, waypoints, and automap updates."),
    SubsystemSpec("monsters-and-units", "Subsystem: Monsters and Units", "Unit spawns/removals, movement, NPC state/actions, corpses, pets, mercenaries, and monster precaching."),
    SubsystemSpec("combat-skills-and-states", "Subsystem: Combat, Skills and States", "Hits, skill casts, missiles, vitals, experience, character stats, overlays, and timed unit states."),
    SubsystemSpec("items-and-equipment", "Subsystem: Items and Equipment", "Ground/owned item packets (0x9C/0x9D), item stats/flags, stackables, scrolls, weapon switch, and runes."),
    SubsystemSpec("npc-vendor-and-trade", "Subsystem: NPC, Vendor and Trade", "NPC menus, shop transactions, mercenary hire rosters, trade window state, and trade gold updates."),
    SubsystemSpec("party-chat-and-quests", "Subsystem: Party, Chat and Quests", "Server chat, game events, player join/leave, party rosters, hostility relations, and quest logs/updates."),
    SubsystemSpec("d2r-34-native", "Subsystem: D2R 3.4 Native", "Session handshake/keepalive/save chunks, reserved opcodes, and native D2R 3.4 S2C extensions (0xE0-0xEC)."),
)

_C2S_SUBSYSTEM_BY_OP: dict[int, str] = {
    # Movement
    **{op: "movement" for op in (0x01, 0x02, 0x03, 0x04, 0x13, 0x2D, 0x3D, 0x41, 0x47, 0x48, 0x4B, 0x53, 0x54, 0x59, 0x5F)},
    # Skills & Combat
    **{op: "skills-and-combat" for op in (*range(0x05, 0x13), 0x3A, 0x3B, 0x3C, 0x51, 0x60)},
    # Items & Inventory
    **{op: "items-and-inventory" for op in (*range(0x16, 0x2B), 0x3E, 0x44, 0x4C, 0x50, 0x61, 0x63)},
    # NPC, Vendor & Trade
    **{op: "npc-vendor-and-trade" for op in (0x2F, 0x30, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x46, 0x4D, 0x4F, 0x62)},
    # Party & Chat
    **{op: "party-and-chat" for op in (0x14, 0x15, 0x3F, 0x5D, 0x5E)},
    # Quests & Waypoints
    **{op: "quests-and-waypoints" for op in (0x31, 0x40, 0x45, 0x49, 0x58)},
    # Session, Reserved & D2R 3.4 Native
    **{op: "d2r-34-native" for op in (0x2E, 0x42, 0x43, 0x52, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x6F, 0x70, 0xFF)},
}

_S2C_SUBSYSTEM_BY_OP: dict[int, str] = {
    # World & Rooms
    **{op: "world-and-rooms" for op in (0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0E, 0x51, 0x53, 0x5F, 0x60, 0x61, 0x63, 0x82, 0x89, 0x90)},
    # Monsters & Units
    **{op: "monsters-and-units" for op in (0x0A, 0x0F, 0x15, 0x16, 0x2C, 0x47, 0x48, 0x57, 0x58, 0x59, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x74, 0x76, 0x7A, 0x7E, 0x81, 0x8E, 0x96, 0x98, 0x9E, 0x9F, 0xA0, 0xA1, 0xA2, 0xA4, 0xAC)},
    # Combat, Skills & States
    **{op: "combat-skills-and-states" for op in (0x0C, 0x0D, 0x10, 0x11, 0x18, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x2B, 0x4C, 0x4D, 0x65, 0x73, 0x7B, 0x93, 0x94, 0x95, 0x99, 0x9A, 0xA3, 0xA5, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB)},
    # Items & Equipment
    **{op: "items-and-equipment" for op in (0x19, 0x3E, 0x3F, 0x40, 0x42, 0x7C, 0x7D, 0x97, 0x9C, 0x9D, 0xA6)},
    # NPC, Vendor & Trade
    **{op: "npc-vendor-and-trade" for op in (0x27, 0x2A, 0x4E, 0x4F, 0x62, 0x77, 0x78, 0x79, 0x8A, 0x91, 0x92, 0x9B)},
    # Party, Chat & Quests
    **{op: "party-chat-and-quests" for op in (0x26, 0x28, 0x29, 0x50, 0x52, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x75, 0x7F, 0x8B, 0x8C, 0x8D)},
    # Session, Reserved & D2R 3.4 Native
    **{op: "d2r-34-native" for op in (0x0B, 0x12, 0x13, 0x14, 0x24, 0x25, 0x45, 0x54, 0x66, 0x6E, 0x6F, 0x70, 0x71, 0x72, 0x8F, 0xAD, 0xAE, 0xAF, 0xB0, 0xB1, 0xB2, 0xB3, 0xB4)},
}


def classify_packet_subsystem(direction: str, opcode: int) -> str:
    table = _C2S_SUBSYSTEM_BY_OP if direction == "c2s" else _S2C_SUBSYSTEM_BY_OP
    return table.get(opcode, "d2r-34-native")


# ---------------------------------------------------------------------------
# Source Introspection
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class EnumVariant:
    name: str
    value: str
    note: str = ""


@dataclass(frozen=True)
class ConstEntry:
    name: str
    rust_type: str
    value: str
    numeric: int | None
    note: str = ""


@dataclass(frozen=True)
class HookEntry:
    struct_name: str
    hook_id: str
    payload_type: str
    doc: str


@dataclass(frozen=True)
class WasmLimitsModel:
    init_fuel: int
    fuel_per_call: int
    cleanup_fuel: int
    max_memory_bytes: int
    max_table_elements: int
    max_custom_dispatch_depth: int


@dataclass(frozen=True)
class WireField:
    name: str
    field_type: str
    constraints: str
    doc: str


@dataclass(frozen=True)
class WireFrameSpec:
    spec_id: str
    opcode: int
    doc: str
    sections: tuple[tuple[str, tuple[WireField, ...]], ...]


@dataclass(frozen=True)
class WikiModel:
    protocol: sdk.ProtocolModel
    wasm_limits: WasmLimitsModel
    builtin_hooks: tuple[HookEntry, ...]
    mod_frames: dict[str, WireFrameSpec]
    mod_protocol_limits: tuple[ConstEntry, ...]
    d2r_capabilities: tuple[ConstEntry, ...]
    d2r_profile_consts: tuple[ConstEntry, ...]
    d2r_event_opcodes: tuple[ConstEntry, ...]
    mod_reject_reasons: tuple[EnumVariant, ...]
    mod_sides: tuple[EnumVariant, ...]
    table_patch_ops: tuple[EnumVariant, ...]
    hook_phases: tuple[EnumVariant, ...]
    hook_flows: tuple[EnumVariant, ...]
    log_levels: tuple[EnumVariant, ...]
    item_actions: tuple[EnumVariant, ...]
    item_wire_flags: tuple[ConstEntry, ...]
    item_save_flags: tuple[ConstEntry, ...]
    item_qualities: tuple[ConstEntry, ...]
    item_modes: tuple[ConstEntry, ...]
    body_locs: tuple[EnumVariant, ...]
    inv_pages: tuple[EnumVariant, ...]
    skill_hands: tuple[EnumVariant, ...]
    cast_repeats: tuple[EnumVariant, ...]
    monster_rarities: tuple[EnumVariant, ...]
    marker_shapes: tuple[EnumVariant, ...]
    immunity_doc: str
    mcp_classes: tuple[ConstEntry, ...]
    warlock_class_id: int
    editions: tuple[ConstEntry, ...]
    mcp_difficulties: tuple[ConstEntry, ...]
    mcp_char_flags: tuple[ConstEntry, ...]
    boss_class_ids: tuple[tuple[str, str], ...]
    automap_hooks: dict[str, str]
    automap_structs: dict[str, tuple[sdk.FieldSpec, ...]]
    overlay_structs: dict[str, tuple[sdk.FieldSpec, ...]]
    ragdoll_hooks: dict[str, str]
    ragdoll_subops: tuple[ConstEntry, ...]
    ragdoll_impulses: tuple[EnumVariant, ...]
    maphack_manifest: dict[str, Any]
    ragdoll_manifest: dict[str, Any]
    ts_example_manifest: dict[str, Any]
    rust_example_manifest: dict[str, Any]
    maphack_colors: tuple[tuple[str, str, str, str], ...]


def _eval_int_expr(expr: str) -> int | None:
    cleaned = expr.strip().replace("_", "")
    if not re.fullmatch(r"(?:0x[0-9a-fA-F]+|\d+|\s|<<|>>|\*|\+|\||&|\(|\))+", cleaned):
        return None
    try:
        return int(eval(cleaned, {"__builtins__": {}}, {}))
    except Exception:
        return None


def _extract_enum_variants(src: str, enum_name: str) -> tuple[EnumVariant, ...]:
    m = re.search(rf"pub enum {re.escape(enum_name)}\s*\{{([^}}]*)\}}", src, re.S)
    if not m:
        raise ValueError(f"Enum {enum_name} not found")
    body = m.group(1)
    variants: list[EnumVariant] = []
    doc_buf: list[str] = []
    idx = 0
    for line in body.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("///"):
            doc_buf.append(stripped[3:].strip())
            continue
        if stripped.startswith("//") or stripped.startswith("#["):
            continue
        vm = re.match(r"(\w+)(?:\([^)]*\))?(?:\s*=\s*([^,]+))?,", stripped)
        if vm:
            vname = vm.group(1)
            if vname.startswith("Other"):
                doc_buf.clear()
                continue
            vval = vm.group(2).strip() if vm.group(2) else str(idx)
            variants.append(EnumVariant(vname, vval, " ".join(doc_buf)))
            idx += 1
            doc_buf.clear()
    return tuple(variants)


def _extract_consts_in_block(block: str, prefix: str = "") -> tuple[ConstEntry, ...]:
    entries: list[ConstEntry] = []
    doc_buf: list[str] = []
    for line in block.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("///"):
            doc_buf.append(stripped[3:].strip())
            continue
        if stripped.startswith("//") or stripped.startswith("#["):
            continue
        cm = re.match(r"pub const (\w+):\s*([^=]+?)\s*=\s*([^;]+);", stripped)
        if cm:
            cname, ctype, cval = cm.group(1), cm.group(2).strip(), cm.group(3).strip()
            if prefix and not cname.startswith(prefix):
                doc_buf.clear()
                continue
            entries.append(ConstEntry(cname, ctype, cval, _eval_int_expr(cval), " ".join(doc_buf)))
            doc_buf.clear()
        else:
            doc_buf.clear()
    return tuple(entries)


def _extract_impl_consts(src: str, type_name: str) -> tuple[ConstEntry, ...]:
    m = re.search(rf"impl {re.escape(type_name)}\s*\{{(.*?)\n\}}", src, re.S)
    if not m:
        raise ValueError(f"impl {type_name} not found")
    return _extract_consts_in_block(m.group(1))


def _extract_mod_consts(src: str, mod_name: str) -> tuple[ConstEntry, ...]:
    m = re.search(rf"pub mod {re.escape(mod_name)}\s*\{{([^}}]*)\}}", src, re.S)
    if not m:
        raise ValueError(f"pub mod {mod_name} not found")
    return _extract_consts_in_block(m.group(1))


def _parse_wasm_limits(wasm_host_rs: str) -> WasmLimitsModel:
    m = re.search(r"impl Default for WasmLimits\s*\{(.*?)\n\}", wasm_host_rs, re.S)
    if not m:
        raise ValueError("impl Default for WasmLimits not found")
    body = m.group(1)

    def grab(field: str) -> int:
        fm = re.search(rf"{field}:\s*([^,\n]+),", body)
        if not fm:
            raise ValueError(f"WasmLimits.{field} not found")
        val = _eval_int_expr(fm.group(1))
        if val is None:
            raise ValueError(f"Could not evaluate WasmLimits.{field}: {fm.group(1)}")
        return val

    dm = re.search(r"const MAX_CUSTOM_DISPATCH_DEPTH:\s*u32\s*=\s*(\d+);", wasm_host_rs)
    depth = int(dm.group(1)) if dm else 8
    return WasmLimitsModel(
        init_fuel=grab("init_fuel"),
        fuel_per_call=grab("fuel_per_call"),
        cleanup_fuel=grab("cleanup_fuel"),
        max_memory_bytes=grab("max_memory_bytes"),
        max_table_elements=grab("max_table_elements"),
        max_custom_dispatch_depth=depth,
    )


def _parse_define_hooks(hooks_rs: str) -> tuple[HookEntry, ...]:
    # Match the real top-level `define_hooks! { ... }` invocation (not the doc-comment example).
    m = re.search(r"^define_hooks!\s*\{(.*?)\n\}", hooks_rs, re.S | re.M)
    if not m:
        raise ValueError("define_hooks! block not found in hooks.rs")
    entries: list[HookEntry] = []
    doc_buf: list[str] = []
    for line in m.group(1).splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("///"):
            doc_buf.append(stripped[3:].strip())
            continue
        hm = re.match(r'pub struct (\w+)\s*=>\s*"([^"]+)"\s*:\s*([^;]+);', stripped)
        if hm:
            entries.append(HookEntry(hm.group(1), hm.group(2), hm.group(3).strip(), " ".join(doc_buf)))
            doc_buf.clear()
    if not entries:
        raise ValueError("Parsed 0 built-in hooks from define_hooks! block in hooks.rs")
    return tuple(entries)


def _parse_wire_frame(toml_path: Path) -> WireFrameSpec:
    data = tomllib.loads(toml_path.read_text(encoding="utf-8"))
    spec_id = str(data["meta"]["id"])
    doc = " ".join(str(data.get("doc", "")).split())
    opcode = 0

    def parse_seq(seq_list: list[dict[str, Any]]) -> tuple[WireField, ...]:
        nonlocal opcode
        fields: list[WireField] = []
        for item in seq_list:
            fid = str(item["id"])
            if "contents" in item:
                raw_bytes = item["contents"]
                if fid == "opcode" and raw_bytes:
                    opcode = int(raw_bytes[0])
                ftype = "u8 fixed (" + ", ".join(f"0x{int(b):02X}" for b in raw_bytes) + ")"
            elif "type" in item:
                t = str(item["type"])
                tmap = {"u1": "u8", "u2": "u16 LE", "u4": "u32 LE", "u8": "u64 LE"}
                ftype = tmap.get(t, t)
                if item.get("repeat") == "expr":
                    ftype = f"{ftype}[{item.get('repeat-expr')}]"
            elif "size" in item:
                ftype = f"bytes[{item['size']}]"
            else:
                ftype = "bytes"
            constraints: list[str] = []
            if "valid" in item and isinstance(item["valid"], dict):
                v = item["valid"]
                if "min" in v:
                    constraints.append(f"min={v['min']}")
                if "max" in v:
                    constraints.append(f"max={v['max']}")
            fields.append(
                WireField(
                    name=fid,
                    field_type=ftype,
                    constraints=", ".join(constraints) if constraints else "-",
                    doc=" ".join(str(item.get("doc", "")).split()),
                )
            )
        return tuple(fields)

    sections: list[tuple[str, tuple[WireField, ...]]] = []
    if "seq" in data:
        sections.append(("Top-level sequence", parse_seq(data["seq"])))
    for tname, tbody in data.get("types", {}).items():
        if "seq" in tbody:
            sections.append((f"Type `{tname}`", parse_seq(tbody["seq"])))
    return WireFrameSpec(spec_id=spec_id, opcode=opcode, doc=doc, sections=tuple(sections))


def _parse_boss_classes(bridge_rs: str) -> tuple[tuple[str, str], ...]:
    m = re.search(r"pub fn is_boss_monster_class.*?matches!\s*\(\s*class_id,(.*?)\n\s*\)", bridge_rs, re.S)
    if not m:
        raise ValueError("is_boss_monster_class not found")
    rows: list[tuple[str, str]] = []
    for line in m.group(1).splitlines():
        bm = re.search(r"(\d+(?:\.\.=\d+)?)\s*//\s*(.+)", line)
        if bm:
            rows.append((bm.group(1).strip(), bm.group(2).strip()))
    return tuple(rows)


def _parse_maphack_colors(maphack_rs: str) -> tuple[tuple[str, str, str, str], ...]:
    m = re.search(r"fn monster_style\(.*?\)\s*->.*?\{(.*?)\n\}", maphack_rs, re.S)
    if not m:
        raise ValueError("monster_style not found in mods/maphack/src/lib.rs")
    variant_names = {
        "Boss": "boss",
        "SuperUnique": "super_unique",
        "Unique": "unique",
        "Champion": "champion",
        "Minion": "minion",
        "Normal": "normal",
    }
    rows: list[tuple[str, str, str, str]] = []
    for line in m.group(1).splitlines():
        cm = re.search(
            r'(?:"([^"]+)"|Rarity::([A-Za-z]+)|_)\s*=>\s*\(\[(\d+,\s*\d+,\s*\d+,\s*\d+)\],\s*([\d.]+),\s*(Some\("([^"]+)"\)|None)\)',
            line,
        )
        if cm:
            rarity = cm.group(1) or variant_names.get(cm.group(2) or "", "normal")
            rgba = f"[{cm.group(3)}]"
            raw_size = cm.group(4)
            size_px = f"{raw_size} px" if "." in raw_size else f"{int(raw_size) / 10.0:.1f} px"
            badge = cm.group(6) or "-"
            rows.append((rarity, rgba, size_px, badge))
    return tuple(rows)


def load_wiki_model(proto_dir: Path) -> WikiModel:
    protocol = sdk.load_protocol(proto_dir)

    wasm_host_rs = (proto_dir / "crates" / "d2-mod" / "src" / "wasm_host.rs").read_text(encoding="utf-8")
    hooks_rs = (proto_dir / "crates" / "d2-mod" / "src" / "hooks.rs").read_text(encoding="utf-8")
    plugin_rs = (proto_dir / "crates" / "d2-mod" / "src" / "plugin.rs").read_text(encoding="utf-8")
    data_patch_rs = (proto_dir / "crates" / "d2-mod" / "src" / "data_patch.rs").read_text(encoding="utf-8")
    d2r_rs = (proto_dir / "crates" / "d2-gs" / "src" / "d2r.rs").read_text(encoding="utf-8")
    d2r_events_rs = (proto_dir / "crates" / "d2-gs" / "src" / "d2r_events.rs").read_text(encoding="utf-8")
    d2r_mods_rs = (proto_dir / "crates" / "d2-gs" / "src" / "d2r_mods.rs").read_text(encoding="utf-8")
    d2gs_rs = (proto_dir / "crates" / "d2-gs" / "src" / "d2gs.rs").read_text(encoding="utf-8")
    skill_casts_rs = (proto_dir / "crates" / "d2-gs" / "src" / "skill_casts.rs").read_text(encoding="utf-8")
    items_rs = (proto_dir / "crates" / "d2-items" / "src" / "items.rs").read_text(encoding="utf-8")
    item_codec_rs = (proto_dir / "crates" / "d2-items" / "src" / "item_codec.rs").read_text(encoding="utf-8")
    mcp_client_rs = (proto_dir / "crates" / "d2-bnet" / "src" / "mcp_client.rs").read_text(encoding="utf-8")
    save_d2r_rs = (proto_dir / "crates" / "d2-save" / "src" / "d2r.rs").read_text(encoding="utf-8")
    monster_status_toml = tomllib.loads(
        (proto_dir / "spec" / "d2gs" / "d2r_monster_status.toml").read_text(encoding="utf-8")
    )

    bridge_rs = (REPO_ROOT / "src" / "ui" / "automap_wasm_bridge.rs").read_text(encoding="utf-8")
    overlay_rs = (REPO_ROOT / "src" / "ui" / "automap_overlay_draw.rs").read_text(encoding="utf-8")
    ragdoll_rs = (REPO_ROOT / "src" / "mods" / "ragdoll_physics.rs").read_text(encoding="utf-8")
    maphack_rs = (REPO_ROOT / "mods" / "maphack" / "src" / "lib.rs").read_text(encoding="utf-8")

    mod_frames = {
        key: _parse_wire_frame(proto_dir / "spec" / "d2gs" / fname)
        for key, fname in (
            ("manifest", "d2r_mod_manifest.toml"),
            ("handshake", "d2r_mod_handshake.toml"),
            ("reject", "d2r_mod_reject.toml"),
            ("message", "d2r_mod_message.toml"),
        )
    }

    d2r_top_consts = _extract_consts_in_block(d2r_rs)
    d2r_caps = tuple(c for c in d2r_top_consts if c.name.startswith("CAP_"))
    d2r_profile = tuple(
        c
        for c in d2r_top_consts
        if c.name in ("PROFILE_LEN", "PROTOCOL_VERSION", "SAVE_VERSION", "LAYOUT_VERSION")
    )
    d2r_events = _extract_consts_in_block(d2r_events_rs)
    mod_limits = _extract_consts_in_block(d2r_mods_rs, prefix="MAX_")

    item_codec_consts = _extract_consts_in_block(item_codec_rs)
    item_save_flags = tuple(c for c in item_codec_consts if c.name.startswith("F_"))
    item_qualities = tuple(c for c in item_codec_consts if c.name.startswith("Q_"))
    item_modes = tuple(c for c in item_codec_consts if c.name.startswith("MODE_"))

    imm_doc = ""
    for field in monster_status_toml.get("seq", []):
        if field.get("id") == "immunities":
            imm_doc = str(field.get("doc", "")).strip()

    wm = re.search(r"const WARLOCK_CLASS:\s*u8\s*=\s*(\d+);", save_d2r_rs)
    warlock_class_id = int(wm.group(1)) if wm else 7

    automap_hooks = dict(re.findall(r'pub const ((?:HOOK|SERVICE)_\w+):\s*&str\s*=\s*"([^"]+)";', bridge_rs))
    ragdoll_hooks = dict(re.findall(r'pub const (HOOK_\w+|MOD_ID|ENV_VAR):\s*&str\s*=\s*"([^"]+)";', ragdoll_rs))
    ragdoll_subops = _extract_consts_in_block(ragdoll_rs, prefix="SUBOP_")

    return WikiModel(
        protocol=protocol,
        wasm_limits=_parse_wasm_limits(wasm_host_rs),
        builtin_hooks=_parse_define_hooks(hooks_rs),
        mod_frames=mod_frames,
        mod_protocol_limits=mod_limits,
        d2r_capabilities=d2r_caps,
        d2r_profile_consts=d2r_profile,
        d2r_event_opcodes=d2r_events,
        mod_reject_reasons=_extract_enum_variants(d2r_mods_rs, "ModRejectReason"),
        mod_sides=_extract_enum_variants(data_patch_rs, "ModSide"),
        table_patch_ops=_extract_enum_variants(data_patch_rs, "TablePatchOp"),
        hook_phases=_extract_enum_variants(hooks_rs, "Phase"),
        hook_flows=_extract_enum_variants(hooks_rs, "HookFlow"),
        log_levels=_extract_enum_variants(plugin_rs, "LogLevel"),
        item_actions=_extract_enum_variants(items_rs, "ItemAction"),
        item_wire_flags=_extract_impl_consts(items_rs, "ItemFlags"),
        item_save_flags=item_save_flags,
        item_qualities=item_qualities,
        item_modes=item_modes,
        body_locs=_extract_enum_variants(items_rs, "BodyLoc"),
        inv_pages=_extract_enum_variants(items_rs, "InvPage"),
        skill_hands=_extract_enum_variants(d2gs_rs, "SkillHand"),
        cast_repeats=_extract_enum_variants(skill_casts_rs, "CastRepeat"),
        monster_rarities=_extract_enum_variants(bridge_rs, "MonsterRarity"),
        marker_shapes=_extract_enum_variants(overlay_rs, "MarkerShape"),
        immunity_doc=imm_doc,
        mcp_classes=_extract_mod_consts(mcp_client_rs, "class"),
        warlock_class_id=warlock_class_id,
        editions=_extract_mod_consts(save_d2r_rs, "game_version"),
        mcp_difficulties=_extract_mod_consts(mcp_client_rs, "difficulty"),
        mcp_char_flags=_extract_mod_consts(mcp_client_rs, "char_flags"),
        boss_class_ids=_parse_boss_classes(bridge_rs),
        automap_hooks=automap_hooks,
        automap_structs=sdk._parse_rust_structs(bridge_rs),
        overlay_structs=sdk._parse_rust_structs(overlay_rs),
        ragdoll_hooks=ragdoll_hooks,
        ragdoll_subops=ragdoll_subops,
        ragdoll_impulses=_extract_enum_variants(ragdoll_rs, "CorpseImpulseKind"),
        maphack_manifest=tomllib.loads((REPO_ROOT / "mods" / "maphack" / "mod.toml").read_text(encoding="utf-8")),
        ragdoll_manifest=tomllib.loads((REPO_ROOT / "mods" / "ragdoll-physics" / "mod.toml").read_text(encoding="utf-8")),
        ts_example_manifest=tomllib.loads(
            (REPO_ROOT / "mods" / "sdk" / "examples" / "ts-combat-toolkit" / "mod.toml").read_text(encoding="utf-8")
        ),
        rust_example_manifest=tomllib.loads(
            (REPO_ROOT / "mods" / "sdk" / "examples" / "rust-combat-toolkit" / "mod.toml").read_text(encoding="utf-8")
        ),
        maphack_colors=_parse_maphack_colors(maphack_rs),
    )


# ---------------------------------------------------------------------------
# Helpers for Markdown Formatting & Binary ABI v1 Layout Synthesis
# ---------------------------------------------------------------------------


def md_escape(text: str) -> str:
    return text.replace("|", "\\|").replace("\n", " ").strip()


def slugify_heading(text: str) -> str:
    """GitHub-compatible deterministic heading anchor slug."""
    s = text.strip().lower()
    s = re.sub(r"`([^`]*)`", r"\1", s)
    s = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", s)
    s = re.sub(r"[^a-z0-9 _\-]", "", s)
    s = s.replace(" ", "-")
    return s


_SCALAR_BIN_SIZES: dict[str, int] = {
    "bool": 1,
    "u8": 1,
    "i8": 1,
    "u16": 2,
    "i16": 2,
    "u32": 4,
    "i32": 4,
    "u64": 8,
    "i64": 8,
    "f32": 4,
    "f64": 8,
}


def _describe_bin_field(rust_type: str) -> str:
    if rust_type == "bool":
        return "u8 (0|1)"
    if rust_type in ("u8", "i8"):
        return rust_type
    if rust_type in ("u16", "i16", "u32", "i32", "u64", "i64", "f32", "f64"):
        return f"{rust_type} LE"
    if rust_type == "Vec<u8>":
        return "u16 LE len + bytes"
    if rust_type == "String":
        return "u16 LE len + UTF-8"
    opt_m = re.fullmatch(r"Option<(.+)>", rust_type)
    if opt_m:
        return f"u8 (0|1) + {opt_m.group(1)}"
    vec_m = re.fullmatch(r"Vec<(.+)>", rust_type)
    if vec_m:
        return f"u16 LE count + {vec_m.group(1)}[]"
    return rust_type


def synthesize_binary_layout(pkt: sdk.PacketSpec) -> str:
    dir_byte = 0 if pkt.direction == "c2s" else 1
    dir_name = "C2S" if pkt.direction == "c2s" else "S2C"
    header = f"[0] abi_ver: u8 = 1 | [1] dir: u8 = {dir_byte} ({dir_name}) | [2] opcode: u8 = 0x{pkt.opcode:02X}"
    if not pkt.fields:
        return f"{header}\nTotal size: 3 bytes (header only)"
    lines = [header]
    offset: int | None = 3
    for f in pkt.fields:
        sz = _SCALAR_BIN_SIZES.get(f.rust_type)
        if offset is not None and sz is not None:
            pos_str = f"[{offset}..{offset + sz}]" if sz > 1 else f"[{offset}]"
            offset += sz
        else:
            pos_str = f"[{offset}+]" if offset is not None else "[var]"
            offset = None
        lines.append(f"  {pos_str} {f.name}: {_describe_bin_field(f.rust_type)}")
    if offset is not None:
        lines.append(f"Total size: {offset} bytes (fixed little-endian)")
    else:
        lines.append("Total size: variable-length little-endian (header + fields above)")
    return "\n".join(lines)


def _sdk_methods_for_packet(pkt: sdk.PacketSpec, collisions: set[str]) -> tuple[str, str, str, str]:
    """Returns (ts_on, ts_send, rust_on, rust_send) strings matching `tools/gen_mod_sdk.py`."""
    p = pkt.pascal_name
    s = pkt.snake_name
    if pkt.direction == "c2s":
        has_short = (s not in collisions) or (s in ("chat", "quest_log"))
        ts_on = f"`on{p}` / `onC2S{p}`" if has_short else f"`onC2S{p}`"
        ts_send = f"`send{p}` / `sendC2S{p}`" if has_short else f"`sendC2S{p}`"
        rust_on = f"`on_{s}` / `on_c2s_{s}`" if has_short else f"`on_c2s_{s}`"
        rust_send = f"`send_{s}` / `send_c2s_{s}`" if has_short else f"`send_c2s_{s}`"
    else:
        has_short = s not in collisions
        ts_on = f"`on{p}` / `onS2C{p}`" if has_short else f"`onS2C{p}`"
        ts_send = f"`send{p}` / `sendS2C{p}`" if has_short else f"`sendS2C{p}`"
        rust_on = f"`on_{s}` / `on_s2c_{s}`" if has_short else f"`on_s2c_{s}`"
        rust_send = f"`send_{s}` / `send_s2c_{s}`" if has_short else f"`send_s2c_{s}`"
    return ts_on, ts_send, rust_on, rust_send


# ---------------------------------------------------------------------------
# Markdown Page Generators
# ---------------------------------------------------------------------------


def render_index_md(model: WikiModel) -> str:
    proto = model.protocol
    c2s_typed = sum(1 for p in proto.c2s if p.status == "typed")
    s2c_typed = sum(1 for p in proto.s2c if p.status == "typed")
    lines = [
        "# D2R Modding Wiki",
        "",
        "Auto-generated developer reference for the unified **`d2-mod`** modding system shared across",
        "`d2r-client`, `d2r-engine`, `d2-server`, and `d2-proto`.",
        "",
        "> Every opcode table, binary ABI layout, host import signature, and constant in this wiki is",
        "> generated deterministically from the live `d2-proto` and `d2r-client` sources by `python tools/gen_mod_wiki.py`.",
        "",
        "## At a Glance",
        "",
        "| Component | Coverage | Source of Truth |",
        "| --- | --- | --- |",
        f"| Core Wasm Host ABI (`d2r_host`) | **{len(sdk.EXPECTED_HOST_IMPORTS)} imports**, **{len(sdk.EXPECTED_GUEST_EXPORTS)} guest exports** | `d2-proto/crates/d2-mod/src/wasm_host.rs` |",
        f"| Built-in Engine/Client Hooks | **{len(model.builtin_hooks)} hooks** + automap & server gameplay hooks | `d2-proto/crates/d2-mod/src/hooks.rs` |",
        f"| C2S D2GS Packet SDK | **{c2s_typed} typed ({len(proto.c2s)} total)** opcodes | `d2-proto/spec/d2gs/catalogue.toml` |",
        f"| S2C D2GS Packet SDK | **{s2c_typed} typed ({len(proto.s2c)} total)** opcodes | `d2-proto/spec/d2gs/catalogue.toml` |",
        f"| Mod Negotiation & Channels | `0x{proto.abi.mod_manifest_opcode:02X}`-`0x{proto.abi.mod_message_opcode:02X}`, **16 KiB** frames, `u16` dynamic channels | `d2-proto/spec/d2gs/d2r_mod_*.toml` |",
        "| Automap & Pathfinding Bridge | `automap.overlay` + **4 synchronous `mod:automap.*` services** | `src/ui/automap_wasm_bridge.rs` |",
        "",
        "## Categorized Wiki Directory",
        "",
        "Browse the full wiki hierarchy below (every category and subentry matches the collapsible left",
        "navigation tree in the rendered HTML site):",
        "",
    ]
    for cat in SIDEBAR_TREE:
        lines.append(f"### [{cat.title}]({cat.primary_md})")
        lines.append("")
        lines.append(cat.summary)
        lines.append("")
        for sub in cat.subentries:
            lines.append(f"- [{sub.label}]({sub.md_href})")
        lines.append("")

    lines.extend(
        [
            "## Architecture: 3-Tier Mod System",
            "",
            "All three tiers register onto the same deterministic `HookRegistry` and execute in strict",
            "`(Phase, priority, registration_seq)` order (`Before -> Replace -> After`). When no mods are",
            "enabled, `d2_mod::has_global_hooks()` short-circuits on a single relaxed atomic load with zero",
            "runtime overhead.",
            "",
            "1. **Tier 1: Data-Driven Patches (`mod.toml`)**: Declarative keyed patches for Excel `.txt` tables",
            "   (`set`, `add`, `mul`, `append`, `remove_row`, `insert_row`), JSON files (key-matched or RFC 6901",
            "   JSON Pointer), localization overrides, raw asset overrides, and named WGSL shader slots.",
            "2. **Tier 2: WebAssembly Plugins (`wasmi`)**: Sandboxed Core `wasm32` modules compiled from",
            "   TypeScript/AssemblyScript, Rust, C/C++, TinyGo, Zig, or C#. Enforces per-call fuel budgets and",
            "   linear memory bounds without requiring JIT or WASI.",
            "3. **Tier 3: Native Rust `ModPlugin` Crates**: Compiled-in toggleable plugins (`builtin_plugin` or",
            "   `client_plugin`) with zero-serialization hook dispatch and direct engine access.",
            "",
            "## Architecture: 2-Layer Wasm Mod Model",
            "",
            "```text",
            "+----------------------------------------------------------------------------+",
            "| Layer 2: Auto-Generated Binary SDKs (`tools/gen_mod_sdk.py`)               |",
            "|   - Rust wasm32 (`no_std` + `alloc`): `mods/sdk/rust/` (`d2r-mod-sdk`)     |",
            "|   - TypeScript / AssemblyScript: `mods/sdk/ts/` + `assemblyscript/`        |",
            "|   - Typed on*/send* helpers, BinReader/BinWriter, auto-subscribe           |",
            "+----------------------------------------------------------------------------+",
            "| Layer 1: Mandatory Binary Core Wasm ABI v1 (`d2-mod::wasm_host`)           |",
            f"|   - {len(sdk.EXPECTED_HOST_IMPORTS)} host imports under module \"d2r_host\"                                |",
            f"|   - {len(sdk.EXPECTED_GUEST_EXPORTS)} guest exports (memory, alloc, init, invoke, on_packet, ...)         |",
            "|   - Zero JSON on the packet/world hot path (`MOD_BIN_ABI_VERSION = 1`)     |",
            "|   - 256-bit lock-free AtomicOpcodeMask (~1 ns unsubscribed fast path)      |",
            "+----------------------------------------------------------------------------+",
            "```",
            "",
            "## Quickstart: Minimal Wasm Mod Package",
            "",
            "Place each mod in its own folder under your mods directory (`--mods-dir <PATH>`, `D2R_MODS_DIR`,",
            "or `<config_root>/mods`):",
            "",
            "```text",
            "mods/my-mod/",
            "|-- mod.toml",
            "`-- mod.wasm",
            "```",
            "",
            "```toml",
            'id = "my-mod"',
            'name = "My Mod"',
            'version = "0.1.0"',
            'min_version = "0.1.0"',
            "required = false",
            'side = "both"           # "both" | "client" | "server"',
            'wasm_module = "mod.wasm"',
            '# permissions = ["world.command"]   # Lets the server part run game commands',
            "",
            "[hooks]",
            "c2s_opcodes = [0x01, 0x15]   # Optional static opcode subscriptions",
            "s2c_opcodes = [0x0C]",
            "```",
            "",
            "## Regenerating & Validating",
            "",
            "```bash",
            "# Regenerate SDK bindings from d2-proto",
            "python tools/gen_mod_sdk.py",
            "",
            "# Regenerate this Markdown wiki, search-index.json, and offline HTML site",
            "python tools/gen_mod_wiki.py",
            "",
            "# Verify byte-for-byte freshness and run all link/anchor/search tests",
            "python tools/gen_mod_wiki.py --check",
            "python tools/gen_mod_wiki.py --test",
            "```",
            "",
        ]
    )
    return "\n".join(lines)


def render_wasm_abi_md(model: WikiModel) -> str:
    abi = model.protocol.abi
    lim = model.wasm_limits
    import_docs: dict[str, str] = {
        "register_hook": "Registers `callback_id` on any built-in or custom hook by UTF-8 string ID (`phase`: `0=Before, 1=Replace, 2=After`). Returns positive handle ID on success; `-1` invalid memory/UTF-8, `-2` invalid phase, `-3` runtime unavailable.",
        "deregister_hook": "Removes a hook handle owned by this mod. Returns `1` if removed, `0` if not found or not owned.",
        "log": "Writes a UTF-8 log message (`level`: `0=Error, 1=Warn, 2=Info, 3=Debug`; max 8192 bytes). Level `0` (`Error`) is surfaced in the in-game Mods panel diagnostics.",
        "read_asset": "Reads unhooked base game asset bytes by virtual `data/...` path. Pass `out_cap = 0` to query required length; else copies bytes and returns length (`-1` missing/unreadable, `-2` buffer too small, `-3` invalid memory/UTF-8).",
        "dispatch_hook": "Emits a custom inter-mod hook (`\"mod:<namespace>.<event>\"`) with a binary or structured payload. Pass `out_cap = 0` to query mutated length; else writes bytes (`-1` invalid memory/UTF-8, `-2` buffer too small, `-3` memory write failed, `-4` non-custom hook ID, `-5` recursion depth > 8).",
        "send_mod_message": f"Sends an outbound `0x{abi.mod_message_opcode:02X}` `ModMessage` frame (max `{abi.max_mod_message_payload}` bytes). `target_kind`: `0=Player(target_id)`, `1=Broadcast`, `2=Server`. Passing `channel_id = 0` routes on this mod's dynamically assigned channel. Returns `0` ok, `-1` bad memory/length, `-2` bad target/channel, `-3` no net sender, `-4` send failed.",
        "get_mod_channel_id": "Returns this mod's dynamically assigned non-zero session channel ID (`1..=65535`), or `0` if unassigned.",
        "subscribe_packet": "Dynamically sets a bit in this mod's 256-bit opcode subscription mask during `d2r_mod_init()` (`dir`: `0=C2S, 1=S2C`, `opcode`: `0..=255`). Returns `0` ok, `-1` invalid arguments.",
        "set_packet_output": f"Stages mutated canonical binary ABI v1 packet bytes (`[1, dir, opcode, ...fields]`, max `{abi.max_mod_packet_bin}` bytes) during `d2r_mod_on_packet` before returning `2` (`Modify`). Returns `0` ok, `-1` invalid memory/length.",
        "send_packet": f"Injects a canonical binary ABI v1 D2GS packet (`[1, dir, opcode, ...fields]`, max `{abi.max_mod_packet_bin}` bytes) encoded through `d2-gs`'s official bit-aligned codec to `target_kind`/`target_id`. Returns `0` ok, `-1` bad memory/length, `-2` bad target/opcode, `-3` no net sender, `-4` encode/send failed.",
        "query_monsters_and_corpses": f"Queries live monsters and corpses in canonical binary ABI v1 format (`[abi_ver=1][count: u16 LE]` + `count` x {abi.world_unit_record_len}-byte LE `WorldUnit` records). Pass `out_cap = 0` to query length; else writes bytes (`-1` no bridge/query error, `-2` buffer too small, `-3` memory write error).",
        "world_command": "Runs a game command, a UTF-8 JSON object with `op`, for the player whose mod message is being handled. Needs `permissions = [\"world.command\"]`. Returns `0` queued, `-1` bad memory/length, `-3` second command in this callback, `-5` not permitted. See [Running Game Commands](#running-game-commands-world_command).",
        "set_corpse_airborne": "Marks (`airborne != 0`) or clears (`0`) the authoritative in-transport airborne flag on a dead monster corpse. Returns `1` updated, `0` not a dead monster corpse, `-2` no world bridge, `-3` bridge error.",
        "land_corpse": "Snaps `(target_x, target_y)` to the nearest walkable tile, updates authoritative corpse coordinates, clears `airborne`, and returns packed `i64`: `>= 0` encodes `((x & 0x7FFF_FFFF) << 32) | (y & 0xFFFF_FFFF)`; `< 0` error (`-1` not a corpse, `-2` no bridge, `-3` bridge error).",
    }

    export_docs: dict[str, str] = {
        "memory": "Guest linear memory (bounded by `WasmLimits.max_memory_bytes`).",
        "d2r_mod_alloc": "Allocates `len` bytes in guest linear memory for host-written binary payloads.",
        "d2r_mod_dealloc": "Releases host-allocated input/output buffers after each callback (`cleanup_fuel`).",
        "d2r_mod_init": "Called once when the mod is enabled (`init_fuel`). Register hooks and packet subscriptions here.",
        "d2r_mod_shutdown": "Called before disabling the mod and deregistering its hooks (`cleanup_fuel`).",
        "d2r_mod_invoke": "Receives hook callbacks registered via `register_hook` (`fuel_per_call`). Returns packed `i64` flow/buffer verdict.",
        "d2r_mod_on_net_message": "Receives inbound `0xEC` mod-channel binary payloads routed to this mod's channel (`>= 0` ok, `< 0` error).",
        "d2r_mod_on_world_reply": "Receives the JSON result of a `world_command` (`fuel_per_call`; `>= 0` ok, `< 0` error). Required to use `world_command`.",
        "d2r_mod_on_packet": "Receives decoded D2GS packets in mandatory canonical binary ABI v1 (`[1, dir, opcode, ...fields]`) for subscribed opcodes. Returns `0` (`Allow`), `1` (`Block`), or `2` (`Modify`).",
    }

    lines = [
        "# Core Wasm Binary ABI & Host Imports",
        "",
        "Tier 2 mods compile to portable Core WebAssembly (`wasm32-unknown-unknown`) executed inside",
        "`wasmi` with strict fuel metering and linear memory limits — no JIT or WASI runtime is required.",
        "All packet hooks, packet injections, and world-unit queries use the **mandatory canonical",
        "little-endian binary ABI (`MOD_BIN_ABI_VERSION = 1`)** with zero JSON overhead.",
        "",
        "## Mandatory Binary ABI v1 Encoding",
        "",
        "Every D2GS packet passed across `d2r_mod_on_packet`, `set_packet_output`, and `send_packet`",
        "starts with a fixed 3-byte header followed immediately by that opcode's flat struct fields in",
        "declaration order (no outer enum wrapper):",
        "",
        "```text",
        "[0] abi_ver: u8  = 1            (MOD_BIN_ABI_VERSION)",
        "[1] dir:     u8  = 0 | 1        (0 = C2S, 1 = S2C)",
        "[2] opcode:  u8  = 0x00..0xFF   (D2GS wire opcode)",
        "[3..] fields...                 (little-endian struct fields in declaration order)",
        "```",
        "",
        "| Type | Binary Encoding (`abi_ver = 1`) |",
        "| --- | --- |",
        "| `bool` | 1 byte (`0` = false, `1` = true) |",
        "| `u8` / `i8` | 1 byte |",
        "| `u16` / `i16` | 2 bytes little-endian |",
        "| `u32` / `i32` / `f32` | 4 bytes little-endian |",
        "| `u64` / `i64` / `f64` | 8 bytes little-endian |",
        "| `Option<T>` | 1-byte tag (`0` = absent, `1` = present followed by `T`) |",
        "| `String` / `Vec<u8>` | `u16 LE` byte length + raw bytes |",
        "| `Vec<T>` | `u16 LE` element count + `count` serialized `T` values |",
        "| `[T; N]` / tuples | `N` elements inline (no length prefix) |",
        "| `enum` | 1-byte `u8` discriminant + variant fields |",
        "",
        "Five bit-packed S2C packets (`0x9C`, `0x9D`, `0xAC`, `0xA8`, `0xAA`) append one trailing",
        "`Option<Decoded...>` right after their struct fields (`0` when game `.txt` tables are absent,",
        "`1` + decoded binary struct when tables are loaded). See [Host-Decoded Bitstreams](opcodes-s2c.md#host-decoded-bitstream-schemas).",
        "",
        "## Host Imports (Module `\"d2r_host\"`)",
        "",
        f"Verified against `d2-proto/crates/d2-mod/src/wasm_host.rs` (**{len(sdk.EXPECTED_HOST_IMPORTS)} imports**):",
        "",
        "| # | Import Name | Wasm Signature | Behavior & Return Codes |",
        "| --- | --- | --- | --- |",
    ]
    for i, (name, params, ret) in enumerate(sdk.EXPECTED_HOST_IMPORTS, 1):
        sig_params = ", ".join(f"{p}: {t}" for p, t in params)
        sig = f"({sig_params}) -> {ret}" if ret != "void" else f"({sig_params})"
        lines.append(f"| {i} | `{name}` | `{sig}` | {import_docs[name]} |")

    lines.extend(
        [
            "",
            "## Guest Exports",
            "",
            "Exported by the guest `.wasm` module and resolved by `d2-mod::wasm_host`:",
            "",
            "| Export Name | Signature | Required | Purpose |",
            "| --- | --- | --- | --- |",
        ]
    )
    for name, sig, required in sdk.EXPECTED_GUEST_EXPORTS:
        req_str = "Yes" if required else "Optional"
        lines.append(f"| `{name}` | `{sig}` | {req_str} | {export_docs[name]} |")

    lines.extend(
        [
            "",
            "## Verdicts and 256-Bit Opcode Masks",
            "",
            "### `d2r_mod_on_packet` Verdict Codes (`PacketVerdict`)",
            "",
            "| Value | Variant | Behavior |",
            "| --- | --- | --- |",
            "| `0` | `Allow` | Forward/process the packet unchanged (zero re-deserialization on the Wasm boundary). |",
            "| `1` | `Block` | Drop/suppress the packet completely. |",
            "| `2` | `Modify` | Read mutated binary ABI v1 bytes staged via `set_packet_output`, validate via `d2-gs`, and re-encode wire bytes. |",
            "",
            "### `d2r_mod_invoke` Packed `i64` Encoding",
            "",
            "- `0`: Payload unchanged, `HookFlow::Continue`.",
            "- `-1`: Payload unchanged, `HookFlow::Cancel` (stops remaining callbacks on this hook).",
            "- `< -1`: Guest error code (isolated to this mod; logged and displayed in Mods panel diagnostics).",
            "- `> 0`: Mutated payload buffer in guest linear memory:",
            "  - Upper 32 bits: `out_ptr` (`u32`)",
            "  - Lower 32 bits: `(cancel_bit << 31) | (out_len & 0x7FFF_FFFF)`",
            "",
            "### `land_corpse` Packed `i64` Return",
            "",
            "- `>= 0`: Landed walkable tile coordinate `(x, y)` where `x = (ret >> 32) & 0x7FFF_FFFF` and `y = (ret & 0xFFFF_FFFF) as i32`.",
            "- `< 0`: Error (`-1` not a dead monster corpse, `-2` no world bridge, `-3` bridge error).",
            "",
            "### 256-Bit `AtomicOpcodeMask` Fast Path",
            "",
            "Packet interception uses two lock-free 256-bit bitmasks (`[AtomicU64; 4]`, one for C2S and one for S2C):",
            "",
            "- Bit index for `opcode: u8`: word `opcode >> 6` (`0..=3`), bit `1u64 << (opcode & 63)`.",
            "- **Unsubscribed bit (`0`)**: hot path skips binary decoding and Wasm invocation completely (`~1 ns`).",
            "- **Subscribed bit (`1`)**: host decodes the wire frame through `d2-gs`, passes canonical binary",
            "  ABI v1 bytes to `d2r_mod_on_packet`, and applies `Allow` / `Block` / `Modify`.",
            "- Subscriptions from `mod.toml` (`[hooks] c2s_opcodes` / `s2c_opcodes`) and dynamic",
            "  `d2r_host.subscribe_packet(dir, opcode)` calls during `d2r_mod_init()` are merged via bitwise OR.",
            "",
            "## Running Game Commands (`world_command`)",
            "",
            "A server-side Wasm mod can run commands in the game: spawn monsters and items, move, heal, set gold or level.",
            "The commands belong to `d2-server`; the mod only passes JSON to them, so no packet or opcode is involved.",
            "",
            "1. Allow it in `mod.toml`, at the top level: `permissions = [\"world.command\"]`. The server reads this from its own",
            "   installed copy of the mod. It is never sent to or accepted from the other side.",
            "2. Export `d2r_mod_on_world_reply`. Without it, every call returns `-5`.",
            "3. In `d2r_mod_on_net_message`, call `world_command(player_id, request_id, ptr, len)` with the sender of that message",
            "   and a UTF-8 JSON object such as `{\"op\":\"heal\"}`. `0` means queued. `request_id` is any number you choose.",
            "4. After the callback returns, the server runs the command and calls `d2r_mod_on_world_reply` once with the same",
            "   `player_id` and `request_id` and the JSON result.",
            "",
            "### Rules",
            "",
            "- Only the player who hosts the game can use it, in an open native D2R game. Guests, realm games and 1.14d",
            "  connections cannot. The command always acts on the sender; a request with `name` is refused.",
            "- One command per `d2r_mod_on_net_message` call. Inside `d2r_mod_on_world_reply`, `d2r_mod_init` and",
            "  `d2r_mod_on_packet`, `world_command` returns `-5`.",
            "- If `d2r_mod_on_net_message` traps or returns a negative value, the queued command is dropped.",
            "- Requests and results have at most 16,380 bytes. That leaves 4 bytes of a mod message for a number of your own.",
            "- The client also loads the Wasm module of a `side = \"both\"` mod. There, every call returns `-5`.",
            "- A `d2-server` or `d2r-client` built without `world_command` cannot load a module that imports it.",
            "- A mod with this permission can change saved characters. Pass on only the commands your mod needs.",
            "",
            "### Return Codes",
            "",
            "| Value | Meaning |",
            "| --- | --- |",
            "| `0` | Queued; the result follows in `d2r_mod_on_world_reply` |",
            "| `-1` | Invalid memory, empty, or longer than 16,380 bytes |",
            "| `-3` | A command is already queued in this callback |",
            "| `-5` | Not permitted: no permission, no reply export, wrong callback, or the sender is not the host |",
            "",
            "### Results and Commands",
            "",
            "A result is `{\"ok\":true, ...}` with the fields below or `{\"ok\":false,\"error\":\"...\"}`. `life` and `max_life` are",
            "1/256 hit points: divide by 256. Ask the running server with `{\"op\":\"commands\"}` instead of relying on a fixed list.",
            "",
            "| `op` | Arguments | Fields of the result |",
            "| --- | --- | --- |",
            "| `commands` | - | `commands`: every operation with a description and a JSON schema of its arguments |",
            "| `player` | - | `guid act level x y life max_life`; `level` is the area |",
            "| `monster` | `guid` | `guid class mode x y level life max_life` |",
            "| `spawn-monster` | `class`; optional `dx`, `dy`, `dead` | as `monster` |",
            "| `spawn-corpse` | optional `class`, `count` (1 to 64), `dx`, `dy` or `x`, `y` | as `monster`, plus `corpse_selectable count guids` |",
            "| `spawn-item` | `code`; optional `quality`, `level` | `guid code x y` |",
            "| `warp` | `level` (area) | as `player` |",
            "| `god` | optional `on` | `on` |",
            "| `gold` | optional `amount`; without it, fills to the limit | `gold` |",
            "| `heal` | - | `healed` |",
            "| `level` | `level` (1 to 255) | `level` |",
            "| `respec` | - | `reset` |",
            "| `killall` | - | `killed` |",
            "| `players` | `count` (1 to 8 or `\"auto\"`) | `count effective` |",
            "",
            "The SDKs wrap this as `world_command` / `on_world_reply` (Rust), `worldCommand` / `onWorldReply` (TypeScript) and",
            "`worldCommandUtf8` (AssemblyScript). Examples are in `docs/modding-sdk.md`; the bundled `mods/devtools/server.wat`",
            "is a complete module.",
            "",
            "## Execution Limits and Sandboxing",
            "",
            "Parsed directly from `WasmLimits::default()` in `d2-proto/crates/d2-mod/src/wasm_host.rs`:",
            "",
            "| Limit | Default Value | Description |",
            "| --- | --- | --- |",
            f"| `init_fuel` | `{lim.init_fuel:,}` | Fuel budget for module startup and `d2r_mod_init()` |",
            f"| `fuel_per_call` | `{lim.fuel_per_call:,}` | Fuel budget per `d2r_mod_invoke`, `d2r_mod_on_packet`, `d2r_mod_on_net_message`, or `d2r_mod_on_world_reply` call |",
            f"| `cleanup_fuel` | `{lim.cleanup_fuel:,}` | Fuel budget for `d2r_mod_shutdown()` and `d2r_mod_dealloc()` |",
            f"| `max_memory_bytes` | `{lim.max_memory_bytes:,}` ({lim.max_memory_bytes // (1024 * 1024)} MiB) | Hard cap on guest linear memory growth |",
            f"| `max_table_elements` | `{lim.max_table_elements:,}` | Hard cap on Wasm function table elements |",
            f"| `MAX_CUSTOM_DISPATCH_DEPTH` | `{lim.max_custom_dispatch_depth}` | Maximum nested `d2r_host.dispatch_hook` recursion depth |",
            f"| `MAX_MOD_MESSAGE_PAYLOAD` | `{abi.max_mod_message_payload:,}` (16 KiB) | Maximum `0x{abi.mod_message_opcode:02X}` payload bytes |",
            f"| `MAX_MOD_PACKET_BIN` | `{abi.max_mod_packet_bin:,}` (64 KiB) | Maximum canonical binary ABI v1 bytes for `set_packet_output` / `send_packet` |",
            "",
            "## `WorldUnit` Binary Layout (`query_monsters_and_corpses`)",
            "",
            f"`query_monsters_and_corpses` returns a 3-byte header `[abi_ver: u8 = {abi.mod_bin_abi_version}][count: u16 LE]` followed by",
            f"`count` fixed **{abi.world_unit_record_len}-byte little-endian records**:",
            "",
            "| Offset | Size | Field | Type | Notes |",
            "| --- | --- | --- | --- | --- |",
            "| `0..4` | 4 | `unit_id` | `u32 LE` | Live server unit GUID |",
            "| `4..6` | 2 | `class_id` | `u16 LE` | Monster class index (`monstats.txt` record ID) |",
            "| `6..7` | 1 | `rarity` | `u8` | `0=Normal, 1=Champion, 2=Unique, 3=SuperUnique, 4=Minion` |",
            f"| `7..8` | 1 | `flags` | `u8` | Bit 0 (`0x0{abi.world_unit_flag_alive:X}`)=`alive`, Bit 1 (`0x0{abi.world_unit_flag_corpse:X}`)=`is_corpse`, Bit 2 (`0x0{abi.world_unit_flag_airborne:X}`)=`airborne` |",
            "| `8..12` | 4 | `x` | `i32 LE` | Authoritative world tile/subtile X coordinate |",
            "| `12..16` | 4 | `y` | `i32 LE` | Authoritative world tile/subtile Y coordinate |",
            "| `16..20` | 4 | `hp` | `i32 LE` | Current hit points (`0` when dead) |",
            "| `20..24` | 4 | `reserved` | `u32 LE` | Reserved (`0`) |",
            "",
            "### Decoded `WorldUnitSnapshot` Struct Fields",
            "",
            "| Field | Rust Type | TypeScript Type | Notes |",
            "| --- | --- | --- | --- |",
        ]
    )
    unit_notes = {
        "unit_id": "Live server unit GUID",
        "class_id": "Monster class index (`monstats.txt` record ID)",
        "x": "Authoritative world tile/subtile X coordinate",
        "y": "Authoritative world tile/subtile Y coordinate",
        "hp": "Current hit points (`0` when dead)",
        "alive": "`true` while living",
        "is_corpse": "`true` when dead and targetable as a corpse",
        "airborne": "`true` while in physics transport (blocks duplicate corpse skills)",
        "rarity": "`0=Normal, 1=Champion, 2=Unique, 3=SuperUnique, 4=Minion`",
    }
    for f in abi.world_unit_fields:
        lines.append(
            f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` | {unit_notes.get(f.name, '-')} |"
        )

    lines.extend(
        [
            "",
            "## Built-in Hook Catalog (`d2-mod`)",
            "",
            "Any Wasm mod can hook these built-in event IDs with `register_hook(id, phase, priority, callback_id)`:",
            "",
            "| Hook ID | Rust Marker | Payload Struct | Purpose |",
            "| --- | --- | --- | --- |",
        ]
    )
    for h in model.builtin_hooks:
        lines.append(f"| `{h.hook_id}` | `{h.struct_name}` | `{h.payload_type}` | {md_escape(h.doc)} |")

    lines.extend(
        [
            "",
            "In addition to the built-in catalog above, `d2r-client` exposes [`automap.overlay`](api-automap-and-world.md)",
            "and `d2-server` exposes five authoritative gameplay hooks (`server.drop.roll`, `server.combat.hit`,",
            "`server.unit.killed`, `server.skill.cast`, `server.cube.transmute`).",
            "",
            "## Raw C Layer 1 Example (`clang --target=wasm32`)",
            "",
            "```c",
            "#include <stdint.h>",
            "",
            '__attribute__((import_module("d2r_host"), import_name("subscribe_packet")))',
            "extern int32_t d2r_subscribe_packet(int32_t dir, uint32_t opcode);",
            "",
            '__attribute__((import_module("d2r_host"), import_name("set_packet_output")))',
            "extern int32_t d2r_set_packet_output(int32_t ptr, int32_t len);",
            "",
            "void d2r_mod_init(void) {",
            "    d2r_subscribe_packet(0 /* C2S */, 0x01 /* Walk */);",
            "}",
            "",
            "int32_t d2r_mod_on_packet(int32_t dir, uint32_t opcode, uint32_t peer_id,",
            "                          int32_t bin_ptr, int32_t bin_len) {",
            "    // C2S 0x01 Walk binary ABI v1: [abi_ver=1][dir=0][opcode=0x01][x: u16 LE][y: u16 LE]",
            "    if (dir == 0 && opcode == 0x01 && bin_len == 7) {",
            "        uint8_t mutated[7] = { 1, 0, 0x01, (uint8_t)(1200 & 0xFF), (uint8_t)(1200 >> 8),",
            "                                           (uint8_t)(3400 & 0xFF), (uint8_t)(3400 >> 8) };",
            "        d2r_set_packet_output((int32_t)(uintptr_t)mutated, 7);",
            "        return 2; // PacketVerdict::Modify",
            "    }",
            "    return 0; // PacketVerdict::Allow",
            "}",
            "```",
            "",
        ]
    )
    return "\n".join(lines)


def render_mod_protocol_md(model: WikiModel) -> str:
    abi = model.protocol.abi
    cap_mod = next((c for c in model.d2r_capabilities if c.name == "CAP_MOD_PROTOCOL"), None)
    cap_val = f"`{cap_mod.value}` (`0x{cap_mod.numeric:04X}`)" if cap_mod and cap_mod.numeric is not None else "`1 << 9`"

    lines = [
        "# D2R Mod Protocol (0xE9-0xEC)",
        "",
        "Native D2R sessions negotiate active server mods and dynamically assign collision-free `u16`",
        "channel IDs before the standard `0xAF` D2GS greeting. Mods **never hardcode global wire opcodes**.",
        "",
        "## Handshake Sequence",
        "",
        f"Mod negotiation runs on the raw TCP stream immediately after D2RX profile negotiation whenever {cap_val} (`CAP_MOD_PROTOCOL`) is active:",
        "",
        "```text",
        "Client                                         Server",
        "  | <----- D2RX Profile HELLO (24 bytes) -------- |",
        "  | ------ D2RX Profile SELECT (24 bytes) ------> |",
        "  | <----- D2RX Profile RESULT (status=0) ------- |",
        "  |",
        "  | <----- 0xE9 ModManifest (channel_id map) ---- |  (only when CAP_MOD_PROTOCOL is set)",
        "  | ------ 0xEA ModHandshake (installed mods) --> |",
        "  | <----- 0xEB ModReject (status=0 accept) ----- |  (status=1 => structured issues + close)",
        "  |",
        "  | <===== 0xAF Standard D2GS Greeting =========> |",
        "  | <===== 0xEC ModMessage (u16 channel_id) ====> |  (bidirectional in-game traffic)",
        "```",
        "",
        "## Protocol Limits & Bounds",
        "",
        "Extracted from `d2-proto/crates/d2-gs/src/d2r_mods.rs`:",
        "",
        "| Constant | Value | Description |",
        "| --- | --- | --- |",
    ]
    for c in model.mod_protocol_limits:
        val_disp = f"`{c.numeric:,}` (`{c.value}`)" if c.numeric is not None and c.value != str(c.numeric) else f"`{c.value}`"
        lines.append(f"| `{c.name}` | {val_disp} | {md_escape(c.note) or '-'} |")

    lines.extend(
        [
            "",
            "## Wire Frame Layouts (`0xE9`-`0xEC`)",
            "",
            "Parsed directly from `d2-proto/spec/d2gs/d2r_mod_*.toml` (little-endian):",
            "",
        ]
    )

    frame_titles = [
        ("manifest", f"0x{abi.mod_manifest_opcode:02X} ModManifest (S2C)"),
        ("handshake", f"0x{abi.mod_handshake_opcode:02X} ModHandshake (C2S)"),
        ("reject", f"0x{abi.mod_reject_opcode:02X} ModReject (S2C)"),
        ("message", f"0x{abi.mod_message_opcode:02X} ModMessage (Bidirectional)"),
    ]
    for key, heading in frame_titles:
        spec = model.mod_frames[key]
        lines.append(f"### {heading}")
        lines.append("")
        if spec.doc:
            lines.append(spec.doc)
            lines.append("")
        for sec_name, fields in spec.sections:
            lines.append(f"**{sec_name}**")
            lines.append("")
            lines.append("| Field | Wire Type | Bounds | Notes |")
            lines.append("| --- | --- | --- | --- |")
            for f in fields:
                lines.append(f"| `{f.name}` | `{f.field_type}` | `{f.constraints}` | {md_escape(f.doc) or '-'} |")
            lines.append("")

    lines.extend(
        [
            "## SemVer Validation & `ModRejectReason`",
            "",
            "The server compares each required mod's `min_version` against the client's reported `version`",
            "using SemVer 2.0.0 precedence (`MAJOR.MINOR[.PATCH][-PRERELEASE][+BUILD]`; build metadata is",
            "ignored, and pre-release tags sort below the release version).",
            "",
            "| Code | Variant | Meaning |",
            "| --- | --- | --- |",
        ]
    )
    reason_notes = {
        "Missing": "Required server mod was not reported in the client's `0xEA` handshake.",
        "Outdated": "Installed client version is lower than the server's `min_version`.",
        "InvalidVersion": "Client reported a version string that failed SemVer parsing.",
        "ClientRefused": "Client populated `refusal_reason` to decline the server's manifest.",
    }
    for v in model.mod_reject_reasons:
        lines.append(f"| `{v.value}` | `{v.name}` | {reason_notes.get(v.name, md_escape(v.note) or '-')} |")

    lines.extend(
        [
            "",
            "## Dynamic `u16` `ModMessage` (`0xEC`) Channels",
            "",
            "- During startup, `ModChannelMap` assigns each active server mod a deterministic non-zero `u16`",
            "  channel ID (`1..=65535`).",
            "- In Wasm or native Rust mods, passing **`channel_id = 0`** to `send_mod_message` automatically",
            "  addresses your own mod's dynamically assigned session channel (or query it via",
            "  `get_mod_channel_id()`).",
            "- To carry multiple message kinds on one channel, prefix payloads with a 1-byte or 2-byte",
            "  mod-local sub-opcode.",
            "",
            "## Corpse Transport Walkthrough",
            "",
            "> **Credits:** Inspired by **4Spartah**'s original",
            "> [D2R Ragdoll Physics Mod](https://www.nexusmods.com/diablo2resurrected/mods/1402) on Nexus Mods (`Author: Idea by 4Spartah`).",
            "",
            "Defined in `src/mods/ragdoll_physics.rs` (`CorpseTransportMessage`), `ragdoll-physics` syncs",
            "thrown or vortex-swirled corpses with zero per-tick traffic using three compact little-endian",
            "sub-opcodes over its dynamic `0xEC` channel:",
            "",
            "| Sub-Opcode | Constant | Direction | Size | Wire Layout |",
            "| --- | --- | --- | --- | --- |",
        ]
    )
    subop_layouts = {
        "SUBOP_CORPSE_AIRBORNE": ("S2C", "8 bytes", "`[0x01][unit_id: u32 LE][impulse_kind: u8][flight_ticks: u16 LE]`"),
        "SUBOP_CORPSE_LANDED": ("S2C", "13 bytes", "`[0x02][unit_id: u32 LE][x: i32 LE][y: i32 LE]`"),
        "SUBOP_REQUEST_CORPSE_TRANSPORT": (
            "C2S",
            "15 bytes",
            "`[0x03][unit_id: u32 LE][target_x: i32 LE][target_y: i32 LE][flight_ticks: u16 LE]`",
        ),
    }
    for c in model.ragdoll_subops:
        direction, size_s, layout_s = subop_layouts.get(c.name, ("-", "-", "-"))
        lines.append(f"| `{c.value}` | `{c.name}` | {direction} | {size_s} | {layout_s} |")

    lines.extend(
        [
            "",
            "### `CorpseImpulseKind` Values (`0x01` Byte 5)",
            "",
            "| Wire Value | Variant |",
            "| --- | --- |",
        ]
    )
    for v in model.ragdoll_impulses:
        lines.append(f"| `{v.value}` | `{v.name}` |")

    lines.extend(
        [
            "",
            "### Lifecycle Flow",
            "",
            "1. **Launch (`0x01` `CorpseAirborne`)**: Server marks the corpse airborne via `set_corpse_airborne`",
            "   and broadcasts `[0x01][unit_id][impulse_kind][flight_ticks]` on the `ragdoll-physics` channel.",
            "   Clients suppress corpse hover/picking while `is_corpse_airborne(unit_id)` is `true`.",
            "2. **Touch-Down (`0x02` `CorpseLanded`)**: Server resolves the nearest valid walkable tile via",
            "   `land_corpse`, updates authoritative coordinates, and broadcasts `[0x02][unit_id][x][y]` once.",
            "   Clients smoothly converge the ragdoll skeleton onto `(x, y)` and re-enable corpse targeting.",
            "3. **Client Request (`0x03` `RequestCorpseTransport`)**: Client sends a validated transport request",
            "   envelope `[0x03][unit_id][target_x][target_y][flight_ticks]` for server-authoritative resolution.",
            "",
        ]
    )
    return "\n".join(lines)


def render_automap_and_world_md(model: WikiModel) -> str:
    hooks = model.automap_hooks
    lines = [
        "# Automap, World & Pathfinding API",
        "",
        "The generic client automap bridge (`src/ui/automap_wasm_bridge.rs` and",
        "`src/ui/automap_overlay_draw.rs`) lets any Tier 2 WebAssembly or Tier 3 native mod request full",
        "level reveal, query live monsters and DRLG objectives, compute walkable collision-grid A* paths,",
        "and emit custom vector overlay geometry across Full Screen, Mini Map Left, and Mini Map Right.",
        "",
        "> When no mod hooks `automap.overlay`, dispatch short-circuits on a single atomic check with zero",
        "> overhead. Disabling a mod immediately clears full-reveal and custom overlays on the next frame.",
        "",
        "## Full Reveal and Host Services",
        "",
        "| Constant | Hook / Service ID | Direction | Purpose |",
        "| --- | --- | --- | --- |",
        f"| `HOOK_AUTOMAP_OVERLAY` | `{hooks['HOOK_AUTOMAP_OVERLAY']}` | Host -> Mod (`register_hook`) | Supplies live world/monster/objective snapshot and collects `reveal_map` + overlay primitives |",
        f"| `SERVICE_FIND_PATH` | `{hooks['SERVICE_FIND_PATH']}` | Mod -> Host (`dispatch_hook`) | 8-directional A* over `CollisionGrid` (with room-graph BFS fallback) |",
        f"| `SERVICE_QUERY_WORLD` | `{hooks['SERVICE_QUERY_WORLD']}` | Mod -> Host (`dispatch_hook`) | Returns the full current `AutomapOverlayPayload` snapshot |",
        f"| `SERVICE_QUERY_MONSTERS` | `{hooks['SERVICE_QUERY_MONSTERS']}` | Mod -> Host (`dispatch_hook`) | Returns `level_id` and all live `AutomapMonster` entries with rarity tiers |",
        f"| `SERVICE_QUERY_OBJECTIVES` | `{hooks['SERVICE_QUERY_OBJECTIVES']}` | Mod -> Host (`dispatch_hook`) | Returns `exits`, `waypoints`, and `quest_goals` in plan-local HD coordinates |",
        "",
        "### `AutomapOverlayPayload` Binary Schema (`abi_ver = 1`)",
        "",
        "All spatial coordinates are **plan-local HD units** (matching the automap WGSL projection).",
        "Binary payloads begin with `[abi_ver: u8 = 1]` followed by the fields below in declaration",
        "order (encode/decode with `d2r_mod_sdk::automap::AutomapOverlayPayload` in Rust or",
        "`encodeAutomapOverlayBin` / `decodeAutomapOverlayBin` in TypeScript):",
        "",
        "| Field | Rust Type | TypeScript Type | Role |",
        "| --- | --- | --- | --- |",
    ]
    overlay_roles = {
        "level_id": "Input: active level ID (`1..=136`)",
        "level_name": "Input: human-readable area name",
        "act": "Input: active act index",
        "hero_x": "Input: local hero X in plan-local HD units",
        "hero_y": "Input: local hero Y in plan-local HD units",
        "monsters": "Input: live hostile monsters (`AutomapMonster[]`)",
        "exits": "Input: level warps and outdoor transitions (`AutomapExit[]`)",
        "waypoints": "Input: discovered waypoints (`AutomapWaypoint[]`)",
        "quest_goals": "Input: DRLG quest landmarks (`AutomapQuestGoal[]`)",
        "reveal_map": "Output: set `true` to reveal the full level automap",
        "crosses": "Output: color-coded cross primitives (`OverlayCross[]`)",
        "arrows": "Output: directional arrows clamped to clip rect (`OverlayArrow[]`)",
        "polylines": "Output: walkable path lines (`OverlayPolyline[]`)",
        "markers": "Output: labeled geometric markers (`OverlayMarker[]`)",
    }
    for f in model.automap_structs["AutomapOverlayPayload"]:
        lines.append(
            f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` | {overlay_roles.get(f.name, '-')} |"
        )

    lines.extend(
        [
            "",
            "## Monster and Rarity Queries",
            "",
            "Live monsters are supplied in `AutomapOverlayPayload.monsters` and on-demand via",
            "`mod:automap.query_monsters` (client-side), while server-side and packet mods query live",
            "monsters and corpses via [`d2r_host.query_monsters_and_corpses`](api-wasm-abi.md#worldunit-binary-layout-query_monsters_and_corpses).",
            "",
            "### `AutomapMonster` Fields",
            "",
            "| Field | Rust Type | TypeScript Type |",
            "| --- | --- | --- |",
        ]
    )
    for f in model.automap_structs["AutomapMonster"]:
        lines.append(f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` |")

    lines.extend(
        [
            "",
            "### 6-Tier `MonsterRarity` Classification",
            "",
            "Encoded as a 1-byte `u8` discriminant (`0..=5`) in binary ABI v1 (`AutomapMonster.rarity`):",
            "",
            "| `u8` Discriminant | Rust Variant | Label |",
            "| --- | --- | --- |",
        ]
    )
    for idx, v in enumerate(model.monster_rarities):
        snake = re.sub(r"(?<!^)(?=[A-Z])", "_", v.name).lower()
        lines.append(f"| `{idx}` | `{v.name}` | `{snake}` |")

    lines.extend(
        [
            "",
            "### Canonical Boss Class IDs (`is_boss_monster_class`)",
            "",
            "Monsters matching these class IDs are always promoted to `\"boss\"`:",
            "",
            "| Class ID(s) | Boss / Group |",
            "| --- | --- |",
        ]
    )
    for cid, label in model.boss_class_ids:
        lines.append(f"| `{cid}` | {md_escape(label)} |")

    lines.extend(
        [
            "",
            "## Exits, Waypoints and Quest Goals",
            "",
            "Extracted from the active `AutomapGrid` / `MapPlan` and exposed both in `automap.overlay` and",
            "on-demand via `mod:automap.query_objectives`:",
            "",
        ]
    )
    for sname in ("AutomapExit", "AutomapWaypoint", "AutomapQuestGoal"):
        lines.append(f"### `{sname}`")
        lines.append("")
        lines.append("| Field | Rust Type | TypeScript Type |")
        lines.append("| --- | --- | --- |")
        for f in model.automap_structs[sname]:
            lines.append(f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` |")
        lines.append("")

    lines.extend(
        [
            "## A-Star Pathfinding",
            "",
            "Mods invoke `d2r_host.dispatch_hook(\"mod:automap.find_path\", payload)` synchronously during",
            "`automap.overlay` (using `d2r_mod_sdk::automap::FindPathPayload` or `encodeFindPathBin` /",
            "`decodeFindPathBin`). The host runs 8-directional octile A* over `CollisionGrid` (blocking flags",
            "`0x0001 | 0x0008 | 0x1000` while keeping doors `0x0800` traversable for route planning, with",
            "adaptive stride 1/2/3 and corner-cut prevention) and falls back to room-graph BFS over",
            "`AutomapGrid` when static collision is not yet resident.",
            "",
            "### `FindPathPayload` Binary Schema (`abi_ver = 1`)",
            "",
            "| Field | Rust Type | TypeScript Type | Direction |",
            "| --- | --- | --- | --- |",
        ]
    )
    fp_dirs = {
        "from_x": "Request (start X in HD units)",
        "from_y": "Request (start Y in HD units)",
        "to_x": "Request (goal X in HD units)",
        "to_y": "Request (goal Y in HD units)",
        "max_nodes": "Request (optional A* expansion budget; default `16_384`, clamped `256..=65_536`)",
        "ok": "Response (`true` when `points.len() >= 2`)",
        "points": "Response (simplified walkable polyline `[[x, y], ...]` in HD units)",
    }
    for f in model.automap_structs["FindPathPayload"]:
        lines.append(
            f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` | {fp_dirs.get(f.name, '-')} |"
        )

    lines.extend(
        [
            "",
            "## Overlay Primitives",
            "",
            "Defined in `src/ui/automap_overlay_draw.rs`. Overlay vertices are capped at `24_576` per frame",
            "and rendered in strict z-order: polylines first, then crosses, arrows, and markers with",
            "projected screen-space labels.",
            "",
        ]
    )
    for sname in ("OverlayCross", "OverlayArrow", "OverlayPolyline", "OverlayMarker"):
        lines.append(f"### `{sname}`")
        lines.append("")
        lines.append("| Field | Rust Type | TypeScript Type |")
        lines.append("| --- | --- | --- |")
        for f in model.overlay_structs[sname]:
            lines.append(f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` |")
        lines.append("")

    lines.extend(
        [
            "### `MarkerShape` Discriminants (`u8`)",
            "",
            "| `u8` Discriminant | Rust Variant | Label |",
            "| --- | --- | --- |",
        ]
    )
    for idx, v in enumerate(model.marker_shapes):
        lines.append(f"| `{idx}` | `{v.name}` | `{v.name.lower()}` |")

    lines.extend(
        [
            "",
            "## Walkthrough: `mods/maphack/` Tier 2 Wasm Showcase",
            "",
            "`mods/maphack/` (**Author: Dr0**) is a zero-dependency Core WebAssembly mod",
            "(`mods/maphack/src/lib.rs` compiled to `mods/maphack/client.wasm`) built on the generic API above:",
            "",
            "1. In `d2r_mod_init()`, calls `d2r_host.register_hook(\"automap.overlay\", 2 /* After */, 0, 1)`.",
            "2. On every `d2r_mod_invoke(1, ...)`, reads `AutomapOverlayPayload` and sets `reveal_map = true`.",
            "3. Emits rarity-colored crosses for every living monster plus labeled `star`/`diamond` badges for",
            "   Bosses and SuperUniques:",
            "",
            "| Rarity | RGBA Color | Cross Size | Marker Badge |",
            "| --- | --- | --- | --- |",
        ]
    )
    for rarity, rgba, size_px, badge in model.maphack_colors:
        lines.append(f"| `{rarity}` | `{rgba}` | `{size_px}` | `{badge}` |")

    lines.extend(
        [
            "",
            "4. Queries `mod:automap.find_path` synchronously for up to 4 quest goals (gold diamond), 6 level",
            "   exits (cyan square), and 2 waypoints (green ring), emitting directional arrows, markers, and",
            "   walkable polylines.",
            "",
            "See [Showcase Mods](showcase-mods.md#maphack) for manifest settings and build commands.",
            "",
        ]
    )
    return "\n".join(lines)


HOST_DECODED_PACKET_NOTES: dict[int, str] = {
    0x9C: "When `.txt` tables are loaded (`ModPacketTables` / `ClientModPacketTables`), trailing `decoded: Option<DecodedItem>` (`0` = absent, `1` + binary [`DecodedItem`](#decoded-decodeditem)) carries full item fields and stats. Mutating `decoded` and returning `PacketVerdict::Modify` re-encodes `bits`, `item_id`, and `action` via `encode_s2c_bytes_from_bin_with_tables`.",
    0x9D: "When `.txt` tables are loaded (`ModPacketTables` / `ClientModPacketTables`), trailing `decoded: Option<DecodedItem>` carries full item fields alongside `owner_type`/`owner_id`. Mutating `decoded` and returning `PacketVerdict::Modify` re-encodes `bits`, `item_id`, and `action` via `encode_s2c_bytes_from_bin_with_tables`.",
    0xAC: "When `AssignTables` (`MonsterCatalog` / `monstats2.txt` + `itemstatcost.txt`) are loaded, trailing `decoded: Option<DecodedAssignBits>` carries [`DecodedAssignBits`](#decoded-decodedassignbits) (`mode`, `components`, `unique`, `stats[]`). Mutating `decoded` and returning `PacketVerdict::Modify` re-encodes `bits` automatically.",
    0xA8: "When `itemstatcost.txt` `SendWidth` tables are loaded, trailing `decoded_stats: Option<Vec<DecodedStateStat>>` carries [`DecodedStateStat`](#decoded-decodedstatestat) entries. Mutating `decoded_stats` and returning `PacketVerdict::Modify` re-encodes `stats` automatically.",
    0xAA: "When `itemstatcost.txt` `SendWidth` tables are loaded, trailing `decoded_states: Option<Vec<DecodedUnitState>>` carries [`DecodedUnitState`](#decoded-decodedunitstate) entries. Mutating `decoded_states` and returning `PacketVerdict::Modify` re-encodes `stats` automatically.",
}

HOST_DECODED_SEARCH_ENTRIES: tuple[tuple[str, str, str], ...] = (
    ("DecodedItem", "Host-decoded 0x9C/0x9D item bitstream (code, flags, quality, defense, sockets, stats[])", "0x9c 0x9d item_world item_owned decoded stats set_stats runeword_stats"),
    ("DecodedItemStat", "Decoded item stat entry (id, param, unbiased value) inside DecodedItem.stats", "0x9c 0x9d item stat save_add"),
    ("DecodedItemPosition", "Tagged item position union (ground x/y or stored body_loc/x/y/page)", "0x9c 0x9d ground stored body_loc page"),
    ("DecodedQualityData", "Tagged item quality payload (low, normal, superior, magic, set, rare, unique, crafted, tempered)", "0x9c 0x9d quality prefix suffix affixes"),
    ("DecodedNormalData", "Normal item subtype payload (charm affix, body_part, scroll/book)", "0x9c 0x9d charm body_part scroll"),
    ("DecodedEar", "Player ear metadata (class, level, name) on 0x9C/0x9D ear items", "0x9c 0x9d ear class level name"),
    ("DecodedAssignBits", "Host-decoded 0xAC AssignNpc tail bitstream (mode, components, unique, stats[])", "0xac assign_npc decoded monster umods"),
    ("DecodedUniqueInfo", "Unique/champion/superunique monster metadata inside 0xAC DecodedAssignBits", "0xac champion unique superunique minion ghostly umods name_seed"),
    ("DecodedSentStat", "Decoded SEND_OTHER monster stat inside 0xAC DecodedAssignBits.stats", "0xac monster stat send_other"),
    ("DecodedStateStat", "Host-decoded stat entry inside 0xA8 SetState.decoded_stats and 0xAA AddState.decoded_states", "0xa8 0xaa set_state add_state decoded_stats state stat"),
    ("DecodedUnitState", "Host-decoded state entry (state id + optional stats[]) inside 0xAA AddState.decoded_states", "0xaa add_state decoded_states state list"),
)


def _render_host_decoded_schemas_md() -> list[str]:
    lines: list[str] = [
        "## Host-Decoded Bitstream Schemas",
        "",
        "Five variable-length S2C packets (`0x9C` `ItemWorld`, `0x9D` `ItemOwned`, `0xAC` `AssignNpc`, `0xA8` `SetState`, and `0xAA` `AddState`) carry bit-packed payloads whose field widths depend on the active `.txt` game tables (`itemstatcost.txt`, `itemtypes.txt`, `weapons.txt`, `armor.txt`, `misc.txt`, and `monstats2.txt`).",
        "",
        "When the host provides `d2_gs::mod_packets::ModPacketTables` (wired in `d2r-client` via `ClientModPacketTables`), subscribed mods receive a trailing binary `Option<Decoded...>` (`0` = absent, `1` + payload = present) automatically via `decode_s2c_frame_to_bin_with_tables`, and returning `PacketVerdict::Modify` re-encodes modified fields back into exact wire bitstreams via `encode_s2c_bytes_from_bin_with_tables`. Unsubscribed opcodes still bypass decoding completely via the 256-bit lock-free `AtomicOpcodeMask` (~1 ns), and sessions without `.txt` tables write `0` (`None`) cleanly.",
        "",
        "| S2C Opcode | Packet | Trailing Binary `Option<T>` Field | Schema Type | Table Source |",
        "| --- | --- | --- | --- | --- |",
        "| [`0x9C`](#s2c-0x9c-itemworld) | `ItemWorld` | `decoded` | [`DecodedItem`](#decoded-decodeditem) | `d2_tables::SaveTables` (`itemstatcost`, `itemtypes`, `weapons`, `armor`, `misc`) |",
        "| [`0x9D`](#s2c-0x9d-itemowned) | `ItemOwned` | `decoded` | [`DecodedItem`](#decoded-decodeditem) | `d2_tables::SaveTables` (`itemstatcost`, `itemtypes`, `weapons`, `armor`, `misc`) |",
        "| [`0xAC`](#s2c-0xac-assignnpc) | `AssignNpc` | `decoded` | [`DecodedAssignBits`](#decoded-decodedassignbits) | `d2_gs::monsters::AssignTables` (`MonsterCatalog` / `monstats2` + `itemstatcost`) |",
        "| [`0xA8`](#s2c-0xa8-setstate) | `SetState` | `decoded_stats` | `Vec<`[`DecodedStateStat`](#decoded-decodedstatestat)`>` | `d2_gs::unit_states::SendWidth` (`itemstatcost` `Send Bits`/`Send Param Bits`/`Signed`) |",
        "| [`0xAA`](#s2c-0xaa-addstate) | `AddState` | `decoded_states` | `Vec<`[`DecodedUnitState`](#decoded-decodedunitstate)`>` | `d2_gs::unit_states::SendWidth` (`itemstatcost` `Send Bits`/`Send Param Bits`/`Signed`) |",
        "",
    ]

    struct_tables: list[tuple[str, str, tuple[tuple[str, str, str, str], ...]]] = [
        (
            "DecodedItem",
            "Full named representation of a `0x9C` (`ItemWorld`) or `0x9D` (`ItemOwned`) client-form item bitstream.",
            (
                ("id", "u32", "number", "Server item unit ID (re-synced onto outer `item_id` on `Modify`)."),
                ("action", "u8", "number", "Wire `ItemAction` byte (re-synced onto outer `action` on `Modify`)."),
                ("code", "Option<String>", "string (optional)", "Trimmed 3-4 character base item code (e.g. `\"cap\"`, `\"gld\"`), omitted on compact ears."),
                ("flags", "u32", "number", "32-bit wire `ItemFlags` bitmask (`0x10` identified, `0x800` socketed, `0x200000` compact, `0x4000000` runeword, etc.)."),
                ("format", "u16", "number", "Item bitstream format version (defaults to `101` when omitted)."),
                ("mode", "u8", "number", "Wire item mode (`0` stored, `1` equipped, `2` belt, `3`/`5` ground, `4` cursor, `6` socketed)."),
                ("position", "DecodedItemPosition", "DecodedItemPosition", "Tagged union: `ground` (`x`, `y`) or `stored` (`body_loc`, `x`, `y`, `page`)."),
                ("n_socketed", "Option<u8>", "number (optional)", "Count of filled socket child items."),
                ("ilvl", "Option<u8>", "number (optional)", "Item level (`1..=99`)."),
                ("quality", "Option<u8>", "number (optional)", "Item quality (`1` low .. `9` tempered)."),
                ("gfx", "Option<u8>", "number (optional)", "Optional alternate inventory graphic index."),
                ("auto_affix", "Option<u16>", "number (optional)", "Optional class-specific auto-affix row."),
                ("quality_data", "Option<DecodedQualityData>", "DecodedQualityData (optional)", "Quality-specific affixes, row IDs, or name indices."),
                ("runeword", "Option<u16>", "number (optional)", "Runeword string ID when `RUNEWORD` flag (`0x4000000`) is set."),
                ("ear", "Option<DecodedEar>", "DecodedEar (optional)", "Player ear class, level, and name when `EAR` flag (`0x10000`) is set."),
                ("personal_name", "Option<String>", "string (optional)", "Personalized owner name when `PERSONALIZED` flag (`0x1000000`) is set."),
                ("defense", "Option<i64>", "number (optional)", "Unbiased armor class (stat `31`, `Save Add` already subtracted)."),
                ("durability", "Option<i64>", "number (optional)", "Current durability (stat `72`, omitted when `max_durability == 0`)."),
                ("max_durability", "Option<i64>", "number (optional)", "Maximum durability (stat `73`)."),
                ("quantity", "Option<u16>", "number (optional)", "Stack count for stackable bases."),
                ("gold", "Option<u32>", "number (optional)", "Gold pile amount for gold items (`\"gld\"`)."),
                ("quest_difficulty", "Option<i64>", "number (optional)", "Quest difficulty value (stat `356`) on compact quest items."),
                ("sockets", "Option<u32>", "number (optional)", "Total socket count when `SOCKETED` flag (`0x800`) is set."),
                ("set_mask", "Option<u8>", "number (optional)", "5-bit mask indicating which partial set bonus stat lists follow (quality `5`)."),
                ("stats", "Vec<DecodedItemStat>", "DecodedItemStat[]", "Primary item stat list (unbiased; grouped damage/cold/poison stats expanded and re-grouped automatically)."),
                ("set_stats", "Vec<Vec<DecodedItemStat>>", "DecodedItemStat[][] (optional)", "Partial set bonus stat lists matching set bits in `set_mask`."),
                ("runeword_stats", "Vec<DecodedItemStat>", "DecodedItemStat[] (optional)", "Runeword bonus stat list when `RUNEWORD` flag is set."),
            ),
        ),
        (
            "DecodedItemStat",
            "One unbiased item stat entry inside `DecodedItem.stats`, `set_stats`, or `runeword_stats`.",
            (
                ("id", "u16", "number", "9-bit `itemstatcost.txt` stat ID (`0..510`; `511` is wire terminator)."),
                ("param", "u32", "number", "Optional stat parameter (`Save Param Bits`), defaults to `0`."),
                ("value", "i64", "number", "Unbiased stat value (`stored - Save Add`). Re-biased automatically on `Modify`."),
            ),
        ),
        (
            "DecodedItemPosition",
            "Binary tagged enum (`u8` discriminant: `0 = Ground`, `1 = Stored`).",
            (
                ("discriminant", "u8", '"ground" | "stored"', "`0` = `Ground { x: u16, y: u16 }`, `1` = `Stored { body_loc: u8, x: u8, y: u8, page: u8 }`."),
                ("x, y", "u16 / u8", "number", "Ground subtile coordinates (`u16 LE`) or container grid column/row (`u8`)."),
                ("body_loc, page", "u8", "number", "Present when discriminant == `1` (`Stored`): equipped `BodyLoc` and inventory `InvPage`."),
            ),
        ),
        (
            "DecodedQualityData",
            "Binary tagged enum (`u8` discriminant `0..=8`: `0=Low, 1=Normal, 2=Superior, 3=Magic, 4=Set, 5=Rare, 6=Unique, 7=Crafted, 8=Tempered`).",
            (
                ("discriminant", "u8", "discriminated union", "`0` Low, `1` Normal, `2` Superior, `3` Magic, `4` Set, `5` Rare, `6` Unique, `7` Crafted, `8` Tempered."),
                ("index", "u8", "number", "Used by `0` (`Low`) and `2` (`Superior`)."),
                ("prefix, suffix", "Option<u16>", "number (optional)", "Used by `3` (`Magic`) — 11-bit affix IDs."),
                ("row", "Option<u16>", "number (optional)", "Used by `4` (`Set`) and `6` (`Unique`) — `setitems` / `uniqueitems` file index."),
                ("name1, name2, affixes", "Option<u8>, [Option<u16>; 6]", "number | (number | null)[]", "Used by `5` (`Rare`), `7` (`Crafted`), and `8` (`Tempered`, `name1`/`name2` only)."),
            ),
        ),
        (
            "DecodedNormalData",
            "Subtype fields flattened into `DecodedQualityData` when `kind == \"normal\"`.",
            (
                ("charm", "Option<(bool, u16)>", "[boolean, number] (optional)", "Charm `(is_prefix, affix_id)` when identified charm."),
                ("body_part", "Option<u16>", "number (optional)", "Monster class ID on monster body-part items."),
                ("scroll", "Option<u8>", "number (optional)", "Scroll/book suffix byte."),
            ),
        ),
        (
            "DecodedEar",
            "Player ear metadata attached to `DecodedItem.ear` when `ITEM_FLAG_EAR` (`0x10000`) is set.",
            (
                ("class", "u8", "number", "Victim character class ID (`0..=7`)."),
                ("level", "u8", "number", "Victim character level."),
                ("name", "String", "string", "7-bit ASCII victim character name."),
            ),
        ),
        (
            "DecodedAssignBits",
            "Host-decoded tail bitstream of S2C `0xAC` (`AssignNpc`).",
            (
                ("mode", "u8", "number", "4-bit monster mode (`mode::NEUTRAL`, `mode::DEAD`, etc.)."),
                ("components", "Option<[u8; 16]>", "number[] (optional)", "16 visual component variant choices sized by `monstats2.txt`."),
                ("unique", "Option<DecodedUniqueInfo>", "DecodedUniqueInfo (optional)", "Present when the monster carries unique/champion/superunique/minion/hireling flags."),
                ("stored_owner", "Option<u32>", "number (optional)", "Optional stored owner unit ID."),
                ("stats", "Vec<DecodedSentStat>", "DecodedSentStat[]", "Monster `SEND_OTHER` stats (e.g. velocity, attack rate, alignment)."),
                ("padding_bits", "u32", "number", "Trailing alignment padding bits preserved across round-trips."),
            ),
        ),
        (
            "DecodedUniqueInfo",
            "Unique/champion/superunique monster metadata inside `DecodedAssignBits.unique`.",
            (
                ("champion, unique, superunique, minion, ghostly", "bool", "boolean", "Monster rank and ghostly flags."),
                ("superunique_id", "Option<u16>", "number (optional)", "Row index in `superuniques.txt` when `superunique == true`."),
                ("umods", "Vec<u8>", "number[]", "List of `monumod.txt` boss modifier IDs."),
                ("name_seed", "u16", "number", "16-bit seed driving random unique monster name generation."),
                ("hireling_owner", "Option<u32>", "number (optional)", "Owner player unit ID for hireling spawns."),
            ),
        ),
        (
            "DecodedSentStat",
            "One `SEND_OTHER` monster stat inside `DecodedAssignBits.stats`.",
            (
                ("stat", "u16", "number", "9-bit `itemstatcost.txt` stat ID."),
                ("param", "u32", "number", "Optional `Send Param Bits` parameter (defaults to `0`)."),
                ("value", "u32", "number", "Unsigned `Send Bits` wire value."),
            ),
        ),
        (
            "DecodedStateStat",
            "One stat entry inside S2C `0xA8` (`SetState.decoded_stats`) and `0xAA` (`AddState.decoded_states[].stats`).",
            (
                ("stat", "u16", "number", "9-bit `itemstatcost.txt` stat ID."),
                ("param", "u32", "number", "Optional `Send Param Bits` parameter (defaults to `0`)."),
                ("value", "i32", "number", "Sign-extended wire stat value clamped to `Send Bits`."),
            ),
        ),
        (
            "DecodedUnitState",
            "One state record inside S2C `0xAA` (`AddState.decoded_states`).",
            (
                ("state", "u8", "number", "8-bit `states.txt` state ID (`0x00..=0xFE`; `0xFF` is wire terminator)."),
                ("stats", "Option<Vec<DecodedStateStat>>", "DecodedStateStat[] (optional)", "`None` / omitted when the state carries no stat list; `Some([...])` otherwise."),
            ),
        ),
    ]

    for tname, desc, rows in struct_tables:
        lines.append(f"### Decoded: `{tname}`")
        lines.append("")
        lines.append(desc)
        lines.append("")
        lines.append("| Field | Rust Type | TypeScript Type | Notes |")
        lines.append("| --- | --- | --- | --- |")
        for fname, rtype, tstype, note in rows:
            lines.append(f"| `{fname}` | `{rtype}` | `{tstype}` | {note} |")
        lines.append("")

    return lines


def render_opcodes_page_md(model: WikiModel, direction: str) -> str:
    proto = model.protocol
    packets = proto.c2s if direction == "c2s" else proto.s2c
    subsystems = C2S_SUBSYSTEMS if direction == "c2s" else S2C_SUBSYSTEMS
    collisions = sdk._colliding_names(proto)
    dir_upper = direction.upper()
    dir_label = "Client-to-Server (C2S)" if direction == "c2s" else "Server-to-Client (S2C)"
    typed_count = sum(1 for p in packets if p.status == "typed")
    total_count = len(packets)
    dir_int = 0 if direction == "c2s" else 1

    grouped: dict[str, list[sdk.PacketSpec]] = {sub.key: [] for sub in subsystems}
    for pkt in packets:
        grouped[classify_packet_subsystem(direction, pkt.opcode)].append(pkt)

    lines = [
        f"# {dir_upper} Opcodes Reference",
        "",
        f"Auto-generated reference for all **{typed_count} typed ({total_count} total)** {dir_label}",
        f"D2GS packets (`PacketDirection::{dir_upper} = {dir_int}`), organized by subsystem and extracted",
        "directly from `d2-proto/spec/d2gs/catalogue.toml`, `d2gs_messages.rs`, `movement.rs`, and `skill_casts.rs`.",
        "",
        "## Subsystem Jump Table",
        "",
        "| Subsystem | Opcodes | Description |",
        "| --- | --- | --- |",
    ]
    for sub in subsystems:
        anchor = slugify_heading(sub.heading)
        cnt = len(grouped[sub.key])
        label = sub.heading.removeprefix("Subsystem: ")
        lines.append(f"| [{label}](#{anchor}) | **{cnt}** | {sub.description} |")

    if direction == "s2c":
        lines.extend(
            [
                "",
        "## Shared Element Structs",
        "",
        "Reusable nested structures referenced by S2C vector fields (`u16 LE` count + elements inline):",
        "",
            ]
        )
        shared_elems: list[tuple[str, tuple[sdk.FieldSpec, ...]]] = sorted(proto.elements.items())
        for ename, efields in shared_elems:
            lines.append(f"### Element: `{ename}`")
            lines.append("")
            lines.append("| Field | Rust Type | TypeScript Type |")
            lines.append("| --- | --- | --- |")
            for f in efields:
                lines.append(f"| `{f.name}` | `{f.rust_type}` | `{sdk.rust_to_ts_type(f.rust_type)}` |")
            lines.append("")

        lines.extend(_render_host_decoded_schemas_md())

    for sub in subsystems:
        sub_packets = grouped[sub.key]
        lines.extend(
            [
                "",
                f"## {sub.heading}",
                "",
                sub.description,
                "",
                "| Opcode | Packet Name | Status | Owner | Fields | TS Callback | Rust Callback |",
                "| --- | --- | --- | --- | --- | --- | --- |",
            ]
        )
        for pkt in sub_packets:
            anchor = slugify_heading(f"{dir_upper} 0x{pkt.opcode:02X}: {pkt.pascal_name}")
            owner = pkt.owner or "direct"
            ts_on, _ts_send, rust_on, _rust_send = _sdk_methods_for_packet(pkt, collisions)
            lines.append(
                f"| [`0x{pkt.opcode:02X}`](#{anchor}) | `{pkt.pascal_name}` (`{pkt.snake_name}`) | `{pkt.status}` | `{owner}` | {len(pkt.fields)} | {ts_on} | {rust_on} |"
            )

        if sub.key == "d2r-34-native":
            lines.append("")
            if direction == "c2s":
                lines.extend(
                    [
                        "### Native D2R 3.4 Extended C2S Frames (`0xE8`, `0xEA`, `0xEC`)",
                        "",
                        "Outside the classic 1.14d catalogue, native D2R sessions (`CAP_MOD_PROTOCOL` / `CAP_DIFFICULTY_SCALING`) also exchange:",
                        "",
                        "| Opcode | Name | Specification |",
                        "| --- | --- | --- |",
                        "| `0xE8` | `DifficultyScaling` request | `d2-proto/spec/d2gs/d2r_difficulty_scaling.toml` (`CAP_DIFFICULTY_SCALING`) |",
                        "| `0xEA` | [`ModHandshake`](api-mod-protocol.md#0xea-modhandshake-c2s) | `d2-proto/spec/d2gs/d2r_mod_handshake.toml` (`CAP_MOD_PROTOCOL`) |",
                        "| `0xEC` | [`ModMessage`](api-mod-protocol.md#0xec-modmessage-bidirectional) | `d2-proto/spec/d2gs/d2r_mod_message.toml` (`u16` dynamic channel, up to 16 KiB) |",
                    ]
                )
            else:
                lines.extend(
                    [
                        "### Native D2R 3.4 Extended S2C Frames (`0xE0`-`0xEC`)",
                        "",
                        "Outside the classic 1.14d catalogue, native D2R sessions emit capability-gated events:",
                        "",
                        "| Opcode | Constant | Capability / Specification |",
                        "| --- | --- | --- |",
                        "| `0xE0` | `TERROR_ZONE` | `CAP_TERROR_ZONES` (`d2r_terror_zone.toml`) |",
                        "| `0xE1` | `WARLOCK_STATE` | `CAP_WARLOCK` (`d2r_warlock_state.toml`) |",
                        "| `0xE2` | `WARLOCK_SKILL_SUCCESS` | `CAP_WARLOCK` (`d2r_warlock_skill_success.toml`) |",
                        "| `0xE3` | `MONSTER_STATUS` | `CAP_MONSTER_STATUS` (`d2r_monster_status.toml`, level + 6-bit immunities) |",
                        "| `0xE7` | `HIRELING_SPEEDS` | `CAP_HIRELING_SPEEDS` (`d2r_hireling_speeds.toml`) |",
                        "| `0xE8` | `DIFFICULTY_SCALING` | `CAP_DIFFICULTY_SCALING` (`d2r_difficulty_scaling.toml`) |",
                        "| `0xE9` | [`MOD_MANIFEST`](api-mod-protocol.md#0xe9-modmanifest-s2c) | `CAP_MOD_PROTOCOL` (`d2r_mod_manifest.toml`) |",
                        "| `0xEB` | [`MOD_REJECT`](api-mod-protocol.md#0xeb-modreject-s2c) | `CAP_MOD_PROTOCOL` (`d2r_mod_reject.toml`) |",
                        "| `0xEC` | [`MOD_MESSAGE`](api-mod-protocol.md#0xec-modmessage-bidirectional) | `CAP_MOD_PROTOCOL` (`d2r_mod_message.toml`, dynamic `u16` channel) |",
                    ]
                )

        lines.append("")
        for pkt in sub_packets:
            ts_on, ts_send, rust_on, rust_send = _sdk_methods_for_packet(pkt, collisions)
            ts_type = f"{dir_upper}{pkt.pascal_name}"
            rust_type = f"{direction}::{pkt.pascal_name}"
            owner = pkt.owner or "direct"
            binary_layout = synthesize_binary_layout(pkt)

            lines.append(f"### {dir_upper} 0x{pkt.opcode:02X}: {pkt.pascal_name}")
            lines.append("")
            meta_parts = [
                f"- **Opcode:** `0x{pkt.opcode:02X}` (`{pkt.opcode}`) | **Snake name:** `{pkt.snake_name}` | **Status:** `{pkt.status}` | **Owner:** `{owner}`",
                f"- **Rust SDK (`d2r-mod-sdk`):** struct `{rust_type}` | callback {rust_on} | helper {rust_send}",
                f"- **TypeScript SDK:** type `{ts_type}` | callback {ts_on} | helper {ts_send}",
            ]
            if pkt.note:
                meta_parts.append(f"- **Catalogue note:** {sdk.sanitize_doc(pkt.note)}")
            if direction == "s2c" and pkt.opcode in HOST_DECODED_PACKET_NOTES:
                meta_parts.append(f"- **Host bitstream decode/re-encode:** {HOST_DECODED_PACKET_NOTES[pkt.opcode]}")
            lines.extend(meta_parts)
            lines.append("")

            if pkt.fields:
                lines.append("| Field | Rust Type | TypeScript Type |")
                lines.append("| --- | --- | --- |")
                for f in pkt.fields:
                    ts_t = sdk.rust_to_ts_type(f.rust_type)
                    if sdk.is_option_rust_type(f.rust_type):
                        ts_cell = f"`{ts_t}` (optional)"
                    else:
                        ts_cell = f"`{ts_t}`"
                    lines.append(f"| `{f.name}` | `{f.rust_type}` | {ts_cell} |")
                lines.append("")
            else:
                lines.append("*No payload fields (3-byte binary header only).*")
                lines.append("")

            lines.append("```text")
            lines.append(binary_layout)
            lines.append("```")
            lines.append("")

    return "\n".join(lines)


def render_value_tables_md(model: WikiModel) -> str:
    lines = [
        "# Value Tables & Protocol Enums",
        "",
        "All constants and enumerations on this page are extracted directly from the live `d2-proto`",
        "and `d2r-client` Rust sources and wire specifications.",
        "",
        "## Unit Types",
        "",
        "Referenced across `d2-gs` packet fields (`unit_type`) and `d2-items` (`NO_OWNER_TYPE`):",
        "",
        "| Value | Name | Usage |",
        "| --- | --- | --- |",
        "| `0` | `Player` | Player characters |",
        "| `1` | `Monster` | Monsters, NPCs, mercenaries, and summons |",
        "| `2` | `Object` | Interactive world objects (waypoints, chests, shrines, doors, portals) |",
        "| `3` | `Missile` | Projectiles and spell missiles |",
        "| `4` | `Item` | Ground, equipped, inventory, and socketed items |",
        "| `5` | `Tile` | Level warp / room entrance tiles |",
        "| `6` | `NoOwner` (`NO_OWNER_TYPE`) | Sentinel owner type in `0x9D` owned-item frames with no owner unit |",
        "",
        "## Mod Protocol Codes",
        "",
        "### `PacketDirection` (`d2-mod::net`)",
        "",
        "| ABI Value | Variant | Direction |",
        "| --- | --- | --- |",
        "| `0` | `C2S` | Client -> Server |",
        "| `1` | `S2C` | Server -> Client |",
        "",
        "### `PacketVerdict` (`d2-mod::net`)",
        "",
        "| ABI Value | Variant | Meaning |",
        "| --- | --- | --- |",
        "| `0` | `Allow` | Forward/process unchanged (zero re-deserialization) |",
        "| `1` | `Block` | Drop/suppress the packet completely |",
        "| `2` | `Modify` | Replace with canonical binary ABI v1 bytes staged via `set_packet_output` and re-encode via `d2-gs` |",
        "",
        "### `ModNetTarget` (`d2-mod::net`)",
        "",
        "| `target_kind` | Variant | `target_id` | Direction |",
        "| --- | --- | --- | --- |",
        "| `0` | `Player(unit_id)` | Live player unit GUID | Server -> single client |",
        "| `1` | `Broadcast` | `0` | Server -> all in-game clients |",
        "| `2` | `Server` | `0` | Client -> server |",
        "",
        "### `Phase` / `HookPhase`, `HookFlow` & `LogLevel`",
        "",
        "| ABI Value | `Phase` Variant | Execution Order |",
        "| --- | --- | --- |",
    ]
    for v in model.hook_phases:
        lines.append(f"| `{v.value}` | `{v.name}` | Runs in strict `Before -> Replace -> After` order |")

    lines.extend(["", "| `HookFlow` Variant | Meaning |", "| --- | --- |"])
    for v in model.hook_flows:
        lines.append(f"| `{v.name}` | {md_escape(v.note) or '-'} |")

    lines.extend(["", "| ABI Value | `LogLevel` Variant |", "| --- | --- |"])
    for v in model.log_levels:
        lines.append(f"| `{v.value}` | `{v.name}` |")

    lines.extend(
        [
            "",
            "### `ModSide`, `TablePatchOp` & `ModRejectReason`",
            "",
            "| `ModSide` (`mod.toml` `side`) | Behavior |",
            "| --- | --- |",
        ]
    )
    for v in model.mod_sides:
        lines.append(f"| `\"{v.name.lower()}\"` (`{v.name}`) | {md_escape(v.note) or '-'} |")

    lines.extend(["", "| `TablePatchOp` (`[[data_patches.tables]]` `op`) | Rust Variant |", "| --- | --- |"])
    for v in model.table_patch_ops:
        snake = re.sub(r"(?<!^)(?=[A-Z])", "_", v.name).lower()
        lines.append(f"| `\"{snake}\"` | `{v.name}` |")

    lines.extend(["", "| Wire Code | `ModRejectReason` (`0xEB`) |", "| --- | --- |"])
    for v in model.mod_reject_reasons:
        lines.append(f"| `{v.value}` | `{v.name}` |")

    lines.extend(
        [
            "",
            "### D2R Extended Event & Mod Opcodes (`0xE0`-`0xEC`)",
            "",
            "| Constant | Opcode | Source |",
            "| --- | --- | --- |",
        ]
    )
    for c in model.d2r_event_opcodes:
        val_hex = f"0x{c.numeric:02X}" if c.numeric is not None else c.value
        lines.append(f"| `{c.name}` | `{val_hex}` | `d2-gs::d2r_events` |")
    abi = model.protocol.abi
    for cname, cop in (
        ("MOD_MANIFEST", abi.mod_manifest_opcode),
        ("MOD_HANDSHAKE", abi.mod_handshake_opcode),
        ("MOD_REJECT", abi.mod_reject_opcode),
        ("MOD_MESSAGE", abi.mod_message_opcode),
    ):
        lines.append(f"| `{cname}` | `0x{cop:02X}` | `d2-gs::d2r_mods` |")

    lines.extend(
        [
            "",
            "## Capabilities",
            "",
            "Extracted from `d2-proto/crates/d2-gs/src/d2r.rs`:",
            "",
            "| Constant | Expression | Hex Mask | Bit |",
            "| --- | --- | --- | --- |",
        ]
    )
    for c in model.d2r_capabilities:
        num = c.numeric or 0
        bit_pos = num.bit_length() - 1 if num > 0 and (num & (num - 1)) == 0 else -1
        bit_str = str(bit_pos) if bit_pos >= 0 else "-"
        lines.append(f"| `{c.name}` | `{c.value}` | `0x{num:04X}` | `{bit_str}` |")

    lines.extend(["", "### Session Profile Constants", "", "| Constant | Type | Value |", "| --- | --- | --- |"])
    for c in model.d2r_profile_consts:
        lines.append(f"| `{c.name}` | `{c.rust_type}` | `{c.value}` |")

    lines.extend(
        [
            "",
            "## Item Actions",
            "",
            "Byte 1 of `0x9C` (`item_world`) and `0x9D` (`item_owned`), from `d2-items::items::ItemAction`:",
            "",
            "| Code | Hex | Variant |",
            "| --- | --- | --- |",
        ]
    )
    for idx, v in enumerate(model.item_actions):
        lines.append(f"| `{idx}` | `0x{idx:02X}` | `{v.name}` |")

    lines.extend(
        [
            "",
            "## Item Flags",
            "",
            "### Wire `ItemFlags` (`d2-items::items::ItemFlags`)",
            "",
            "| Constant | Hex Mask | Notes |",
            "| --- | --- | --- |",
        ]
    )
    for c in model.item_wire_flags:
        hex_str = f"0x{c.numeric:08X}" if c.numeric is not None else c.value
        lines.append(f"| `{c.name}` | `{hex_str}` | {md_escape(c.note) or '-'} |")

    lines.extend(["", "### Save Bitstream Flags (`d2-items::item_codec::F_*`)", "", "| Constant | Hex Mask |", "| --- | --- |"])
    for c in model.item_save_flags:
        hex_str = f"0x{c.numeric:08X}" if c.numeric is not None else c.value
        lines.append(f"| `{c.name}` | `{hex_str}` |")

    lines.extend(
        [
            "",
            "## Item Qualities",
            "",
            "4-bit item quality field (`d2-items::item_codec::Q_*` and `d2-items::items::ItemQuality`):",
            "",
            "| Value | Codec Constant | `ItemQuality` Variant |",
            "| --- | --- | --- |",
        ]
    )
    q_names = {
        1: "Inferior",
        2: "Normal",
        3: "Superior",
        4: "Magic",
        5: "Set",
        6: "Rare",
        7: "Unique",
        8: "Crafted",
        9: "Tempered",
    }
    for c in model.item_qualities:
        num = c.numeric or 0
        lines.append(f"| `{num}` | `{c.name}` | `{q_names.get(num, '-')}` |")

    lines.extend(
        [
            "",
            "## Item Modes",
            "",
            "3-bit item animation/storage mode (`d2-items::item_codec::MODE_*` and `d2-items::items::ItemMode`):",
            "",
            "| Value | Codec Constant | `ItemMode` Variant |",
            "| --- | --- | --- |",
        ]
    )
    mode_map = {c.numeric: c.name for c in model.item_modes if c.numeric is not None}
    for mval, mvar in (
        (0, "Stored"),
        (1, "Equip"),
        (2, "InBelt"),
        (3, "OnGround"),
        (4, "OnCursor"),
        (5, "Dropping"),
        (6, "Socketed"),
    ):
        cname = f"`{mode_map[mval]}`" if mval in mode_map else "-"
        lines.append(f"| `{mval}` | {cname} | `{mvar}` |")

    lines.extend(["", "### `BodyLoc` (4-bit Equipment Slot)", "", "| Code | Variant |", "| --- | --- |"])
    for idx, v in enumerate(model.body_locs):
        lines.append(f"| `{idx}` | `{v.name}` |")

    lines.extend(
        [
            "",
            "### `InvPage` (3-bit Wire Store Page Field)",
            "",
            "Wire field `0` means no page; values `1..=6` map to:",
            "",
            "| Wire Field | Variant | Notes |",
            "| --- | --- | --- |",
        ]
    )
    for idx, v in enumerate(model.inv_pages, 1):
        lines.append(f"| `{idx}` | `{v.name}` | {md_escape(v.note) or '-'} |")

    lines.extend(
        [
            "",
            "## Monster Rarity",
            "",
            "### `MonsterRarity` (Automap 6-Tier) vs `UnitRarity` (Server Snapshot 5-Tier)",
            "",
            "| Automap `MonsterRarity` (`u8` discriminant) | Server `WorldUnitSnapshot.rarity` (`u8`) |",
            "| --- | --- |",
            "| `0` (`Normal`) | `0` (`Normal`) |",
            "| `1` (`Minion`) | `4` (`Minion`) |",
            "| `2` (`Champion`) | `1` (`Champion`) |",
            "| `3` (`Unique`) | `2` (`Unique`) |",
            "| `4` (`SuperUnique`) | `3` (`SuperUnique`) |",
            "| `5` (`Boss`) | `3` (`SuperUnique` / Boss class ID) |",
            "",
            "### `SkillHand` / `CastHand` & `CastRepeat`",
            "",
            "| Enum | Variants |",
            "| --- | --- |",
            "| `SkillHand` / `CastHand` | " + ", ".join(f"`{v.name}`" for v in model.skill_hands) + " |",
            "| `CastRepeat` | " + ", ".join(f"`{v.name}`" for v in model.cast_repeats) + " |",
            "",
            "## Immunity Bits",
            "",
            f"> Spec (`d2r_monster_status.toml`, `0xE3`): {model.immunity_doc}",
            "",
            "| Bit | Mask | Element / Damage Type |",
            "| --- | --- | --- |",
            "| `0` | `0x01` (`1 << 0`) | Physical |",
            "| `1` | `0x02` (`1 << 1`) | Magic |",
            "| `2` | `0x04` (`1 << 2`) | Fire |",
            "| `3` | `0x08` (`1 << 3`) | Lightning |",
            "| `4` | `0x10` (`1 << 4`) | Cold |",
            "| `5` | `0x20` (`1 << 5`) | Poison |",
            "",
            "## Classes, Difficulties and Editions",
            "",
            "### `ClassId` (`0..=7`)",
            "",
            "Classic classes `0..=6` from `d2-bnet::mcp_client::class` plus `WARLOCK_CLASS = 7` from `d2-save::d2r`:",
            "",
            "| Class ID | Name | Edition Scope |",
            "| --- | --- | --- |",
        ]
    )
    for c in model.mcp_classes:
        scope = "Classic & Expansion" if (c.numeric or 0) <= 4 else "Expansion (LoD)"
        lines.append(f"| `{c.value}` | `{c.name.title()}` | {scope} |")
    lines.append(f"| `{model.warlock_class_id}` | `Warlock` | Reign of the Warlock (Edition 3 / `CAP_WARLOCK`) |")

    lines.extend(
        [
            "",
            "### `Difficulty`",
            "",
            "| In-Game `u8` | Name | MCP `CreateGame` Bits (`d2-bnet::mcp_client::difficulty`) |",
            "| --- | --- | --- |",
        ]
    )
    diff_map = {c.name: c.value for c in model.mcp_difficulties}
    lines.append(f"| `0` | Normal | `{diff_map.get('NORMAL', '0x0000')}` |")
    lines.append(f"| `1` | Nightmare | `{diff_map.get('NIGHTMARE', '0x1000')}` |")
    lines.append(f"| `2` | Hell | `{diff_map.get('HELL', '0x2000')}` |")

    lines.extend(["", "### `Edition` (`d2-save::d2r::game_version`)", "", "| Value | Constant | Description |", "| --- | --- | --- |"])
    for c in model.editions:
        lines.append(f"| `{c.value}` | `{c.name}` | {md_escape(c.note) or '-'} |")

    lines.extend(["", "### Character Status Flags (`d2-bnet::mcp_client::char_flags`)", "", "| Constant | Hex Mask |", "| --- | --- |"])
    for c in model.mcp_char_flags:
        lines.append(f"| `{c.name}` | `{c.value}` |")

    lines.append("")
    return "\n".join(lines)


def render_showcase_mods_md(model: WikiModel) -> str:
    mh = model.maphack_manifest
    rg = model.ragdoll_manifest
    ts_ex = model.ts_example_manifest
    rs_ex = model.rust_example_manifest
    rh = model.ragdoll_hooks

    lines = [
        "# Showcase Mods & Binary SDK Examples",
        "",
        "The repository ships bundled showcase mods and copy-pasteable binary Wasm SDK examples",
        "in both **Rust (`mods/sdk/rust/`)** and **TypeScript / AssemblyScript (`mods/sdk/ts/`)**.",
        "",
        "## `ragdoll-physics`",
        "",
        "> **Credits & Original Inspiration:** Full credit goes to **4Spartah**, creator of the original",
        "> [D2R Ragdoll Physics Mod](https://www.nexusmods.com/diablo2resurrected/mods/1402) on Nexus Mods.",
        "",
        "Adds articulated death ragdolls, directional hit-lean recoil, spell blast and vortex force",
        "fields, and reactive world props (`mods/ragdoll-physics/`, implementation in `src/mods/ragdoll_physics.rs`):",
        "",
        "- **Author:** `Idea by 4Spartah` — [D2R Ragdoll Physics Mod (Nexus Mods #1402)](https://www.nexusmods.com/diablo2resurrected/mods/1402)",
        f"- **Manifest ID:** `{rg['id']}` (`version = \"{rg['version']}\"`, `target = \"{rg.get('target', 'client')}\"`, `enabled = {str(rg.get('enabled', False)).lower()}`)",
        f"- **Environment override:** `{rh['ENV_VAR']}` (`1`/`true`/`yes`, `0`/`false`/`no`, or float scale `0.1..=3.0`)",
        "- **Realm & 1.14d safety:** 100% client-side visual physics on classic realms; automatically",
        "  upgrades to server-authoritative corpse transport over dynamic `0xEC` sub-opcodes (`0x01`/`0x02`/`0x03`)",
        "  when connected to a modded D2R server (see [Corpse Transport Walkthrough](api-mod-protocol.md#corpse-transport-walkthrough)).",
        "",
        "### Reusable Inter-Mod Physics Hooks",
        "",
        "When `ragdoll-physics` is enabled, any Rust or Wasm mod can emit impulses, vortices, or live",
        "config overrides through `d2r_host.dispatch_hook`:",
        "",
        "| Constant | Custom Hook ID | Payload Summary |",
        "| --- | --- | --- |",
        f"| `HOOK_IMPULSE` | `{rh['HOOK_IMPULSE']}` | `origin: [x,y,z]`, `direction?`, `radius`, `strength`, `upward_lift?`, `torque?`, `ttl_s?` |",
        f"| `HOOK_VORTEX` | `{rh['HOOK_VORTEX']}` | `id?`, `origin: [x,y,z]`, `velocity?`, `radius`, `swirl_strength`, `inward_pull?`, `upward_lift?`, `remaining_s`, `owner_unit?` |",
        f"| `HOOK_CONFIG` | `{rh['HOOK_CONFIG']}` | Live-patch `gravity`, `impulse_scale`, `air_damping`, `ground_restitution`, `ground_friction`, `wall_restitution`, `max_corpse_drift_hd`, `hit_recoil_scale`, `prop_reaction_scale`, `wind_strength` |",
        f"| `HOOK_CORPSE_LANDING` | `{rh['HOOK_CORPSE_LANDING']}` | `unit_id: u64`, `world_x: f32`, `world_y: f32` (converge airborne corpse onto server landing tile) |",
        "",
        "## Hotkeys",
        "",
        "`[[hotkeys]]` in `mod.toml` lists commands with a default key. They appear in Options > Controls below the",
        "game's commands. The hook `mod:<mod id>.hotkey` gets `{\"hotkey\", \"pressed\"}` for each press and release. A",
        "command with `on_item = true` works on the item under the cursor and may use the right mouse button (`Mouse2`). A",
        "default key never takes a key away from the game or from a mod that was there first. See `docs/modding.md`.",
        "",
        "## `clanker`",
        "",
        "Connects Codex or Claude to the running game by chat or voice (`mods/clanker/`, implementation in",
        "`src/mods/clanker/`). Other mods give it MCP tools, prompts and buttons with a `[clanker]` section in",
        "`mod.toml`:",
        "",
        "- **Tools:** carried out by the hook `mod:<mod id>.clanker` with `{\"tool\", \"arguments\"}`; the mod adds `\"result\"` or `\"error\"`.",
        "- **Prompts:** buttons in the chat, beside the inventory or on the game screen, optional hotkeys in Options > Controls, or the hook `mod:clanker.ask`.",
        "- **Example:** `mods/sdk/examples/rust-clanker-tools`.",
        "- **Default hotkeys:** `Ctrl+Shift+A` opens the window, `Ctrl+Shift+T` held listens.",
        "",
        "The guide for players and mod authors is `docs/clanker.md`.",
        "",
        "## `devtools`",
        "",
        "Commands for testing in a game that the player hosts (`mods/devtools/`, implementation in `src/mods/devtools/`):",
        "",
        "- **Parts:** a native client plugin and the Wasm module `server.wasm`, which passes requests from the mod's",
        "  channel to the host function [`world_command`](api-wasm-abi.md#running-game-commands-world_command).",
        "- **Message:** a request number (u32, little endian) and a JSON object, the same way back.",
        "- **Use:** the chat line, tools for `clanker`, and the GPU harness.",
        "",
        "The guide is `docs/devtools.md`.",
        "",
        "## `theorycrafter`",
        "",
        "Edits items and the hero and shows damage numbers and a damage log in a private local game",
        "(`mods/theorycrafter/`, implementation in `src/mods/theorycrafter/`). It needs `clanker` and gives it tools:",
        "",
        "- **Parts:** a native client plugin and the Wasm module `server.wasm`, which reports applied damage from the",
        "  hooks `server.combat.hit` and `server.unit.killed` in the log of the local game server.",
        "- **Scope:** private local games only. Joined games and realms are never changed.",
        "- **Default hotkeys:** `Ctrl+Shift+E` opens the editor, a right click on an item opens that item.",
        "",
        "The user guide is `docs/theorycrafter.md`.",
        "",
        "## `maphack`",
        "",
        "Reveals the full automap, marks monsters by rarity tier, and draws walkable A* paths to",
        "quest objectives, exits, and waypoints (`mods/maphack/mod.toml`, `mods/maphack/src/lib.rs`, `mods/maphack/client.wasm`):",
        "",
        f"- **Author:** `{mh.get('author', 'Dr0')}`",
        f"- **Manifest ID:** `{mh['id']}` (`version = \"{mh['version']}\"`, `side = \"{mh.get('side', 'client')}\"`, `client_only = {str(mh.get('client_only', True)).lower()}`, `enabled = {str(mh.get('enabled', False)).lower()}`)",
        f"- **Wasm binary:** `{mh['wasm_module']}` (zero external crate dependencies)",
        "",
        "### Features Implemented Inside WebAssembly",
        "",
        "1. Full automap reveal (`reveal_map = true`) while enabled; cleanly clears when disabled.",
        "2. 6-tier color-coded monster rarity crosses plus labeled Boss (`star`) and SuperUnique (`diamond`) markers.",
        "3. Synchronous A* collision-grid pathing via `dispatch_hook(\"mod:automap.find_path\", ...)` with",
        "   directional arrows, destination markers, and polylines toward quest goals, level exits, and waypoints.",
        "",
        "### Rebuilding `mods/maphack/client.wasm`",
        "",
        "```bash",
        "rustc --edition 2024 --target wasm32-unknown-unknown --crate-type cdylib \\",
        "    -C opt-level=s -C panic=abort mods/maphack/src/lib.rs -o mods/maphack/client.wasm",
        "```",
        "",
        "See [Automap & World API](api-automap-and-world.md) for full binary schemas and color tables.",
        "",
        "## Rust Wasm SDK (`d2r-mod-sdk`)",
        "",
        "The standalone **`no_std` + `alloc`** Rust crate at `mods/sdk/rust/` (`d2r-mod-sdk`, MIT-licensed,",
        "zero external dependencies) compiles directly to `wasm32-unknown-unknown` and gives you:",
        "",
        "- `BinReader` / `BinWriter` (`MOD_BIN_ABI_VERSION = 1` little-endian cursor matching `d2-proto` byte-for-byte).",
        "- Typed Rust structs with `read_from` / `write_to` / `to_bin` / `from_bin` for all 103 C2S + 146 S2C packets,",
        "  including `DecodedItem`, `DecodedAssignBits`, `DecodedStateStat`, `DecodedUnitState`, `WorldUnit`, and `automap::*`.",
        "- Namespaced `d2r_host::*` wrappers, `ModApp` / `PacketRouter` per-opcode callbacks (`on_walk`, `on_s2c_item_world`,",
        "  `on_unit_hit`, `on_chat`, ...), and the `export_wasm_mod!(init)` macro.",
        "",
        "```rust",
        "use d2r_mod_sdk::{ModApp, PacketVerdict, export_wasm_mod, log_info, query_monsters_and_corpses};",
        "",
        "fn init(app: &mut ModApp) {",
        "    app.on_walk(|_ctx, mut walk| {",
        "        walk.x &= !1;",
        "        walk.y &= !1;",
        "        PacketVerdict::Modify(walk)",
        "    });",
        "    app.on_s2c_item_world(|_ctx, pkt| {",
        "        if let Some(item) = pkt.decoded {",
        '            log_info(&format!("Ground item id={} code={:?} stats={}", item.id, item.code, item.stats.len()));',
        "        }",
        "        PacketVerdict::Allow",
        "    });",
        "    let _ = query_monsters_and_corpses();",
        "}",
        "",
        "export_wasm_mod!(init);",
        "```",
        "",
        f"Complete runnable example: `mods/sdk/examples/rust-combat-toolkit/` (`id = \"{rs_ex['id']}\"`, `version = \"{rs_ex['version']}\"`):",
        "",
        "```bash",
        "cargo build --manifest-path mods/sdk/examples/rust-combat-toolkit/Cargo.toml \\",
        "    --target wasm32-unknown-unknown --release",
        "```",
        "",
        "## TypeScript and AssemblyScript Binary SDK",
        "",
        "Lives under `mods/sdk/ts/` (`abi.ts`, `packets.ts`, `sdk.ts`, `assemblyscript/d2r_host.ts`) with a",
        f"runnable example at `mods/sdk/examples/ts-combat-toolkit/` (`id = \"{ts_ex['id']}\"`, `version = \"{ts_ex['version']}\"`):",
        "",
        "- Zero JSON on packet or world queries: uses `BinReader` / `BinWriter` (`DataView` + `Uint8Array`),",
        "  `encodeC2SPacketBin` / `decodeC2SPacketBin`, `encodeS2CPacketBin` / `decodeS2CPacketBin`,",
        "  `decodeWorldUnits` (24-byte LE records), and `encodeAutomapOverlayBin` / `decodeAutomapOverlayBin`.",
        "- AssemblyScript bindings in `mods/sdk/ts/assemblyscript/d2r_host.ts` compile directly to Core `wasm32`:",
        "",
        "```typescript",
        "import { BinReader, BinWriter, C2S, MOD_BIN_ABI_VERSION, PACKET_DIR_C2S, VERDICT_ALLOW, VERDICT_MODIFY, readBytes, setPacketOutputBin, subscribePacket } from \"../../ts/assemblyscript/d2r_host\";",
        "",
        "export function d2r_mod_init(): void {",
        "  subscribePacket(PACKET_DIR_C2S, C2S.Walk);",
        "}",
        "",
        "export function d2r_mod_on_packet(dir: i32, opcode: u32, _peerId: u32, binPtr: i32, binLen: i32): i32 {",
        "  const r = new BinReader(readBytes(binPtr, binLen));",
        "  if (r.readU8() != MOD_BIN_ABI_VERSION) return VERDICT_ALLOW;",
        "  r.readU8(); r.readU8();",
        "  if (dir == PACKET_DIR_C2S && opcode == C2S.Walk && r.remaining >= 4) {",
        "    const x = r.readU16() & <u16>0xfffe;",
        "    const y = r.readU16() & <u16>0xfffe;",
        "    const w = new BinWriter(7);",
        "    w.writePacketHeader(<u8>PACKET_DIR_C2S, <u8>C2S.Walk);",
        "    w.writeU16(x); w.writeU16(y);",
        "    setPacketOutputBin(w.toBytes());",
        "    return VERDICT_MODIFY;",
        "  }",
        "  return VERDICT_ALLOW;",
        "}",
        "```",
        "",
        "```bash",
        "asc mods/sdk/examples/ts-combat-toolkit/assemblyscript_mod.ts \\",
        "    -o mods/sdk/examples/ts-combat-toolkit/mod.wasm \\",
        "    --optimize --runtime minimal --exportRuntime --use abort=",
        "```",
        "",
    ]
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Pure-Python Markdown -> HTML Compiler + Syntax Highlighter
# ---------------------------------------------------------------------------


_KEYWORDS: dict[str, frozenset[str]] = {
    "rust": frozenset(
        "fn pub struct enum impl mod use const let mut if else match for while loop return break continue "
        "in where trait type static unsafe extern as ref move true false Some None Ok Err Self self".split()
    ),
    "ts": frozenset(
        "export import from function const let var if else return for of in new class interface enum type "
        "extends implements readonly true false null undefined void number string boolean bigint".split()
    ),
    "c": frozenset(
        "include define void int int32_t uint32_t int64_t uint64_t uintptr_t char const extern if else return sizeof".split()
    ),
    "go": frozenset("package import func var const type struct interface if else return for range byte int32 uint32".split()),
    "bash": frozenset("python cargo rustc asc cd export if then fi for do done".split()),
}


def highlight_code(code: str, lang: str) -> str:
    norm = lang.strip().lower()
    if norm in ("typescript", "assemblyscript", "js", "javascript"):
        norm = "ts"
    elif norm in ("rs",):
        norm = "rust"
    elif norm in ("sh", "shell"):
        norm = "bash"

    if norm == "json":
        def repl_json(m: re.Match[str]) -> str:
            tok = m.group(0)
            if tok.startswith('"'):
                after = code[m.end() :].lstrip()
                cls = "tok-key" if after.startswith(":") else "tok-str"
                return f'<span class="{cls}">{html.escape(tok)}</span>'
            if tok in ("true", "false", "null"):
                return f'<span class="tok-kw">{tok}</span>'
            return f'<span class="tok-num">{tok}</span>'

        return re.sub(r'"(?:\\.|[^"\\])*"|\b(?:true|false|null)\b|-?\d+(?:\.\d+)?', repl_json, code)

    if norm == "toml":
        out_lines: list[str] = []
        for line in code.split("\n"):
            if line.lstrip().startswith("#"):
                out_lines.append(f'<span class="tok-com">{html.escape(line)}</span>')
                continue
            if re.match(r"^\s*\[.*\]\s*$", line):
                out_lines.append(f'<span class="tok-kw">{html.escape(line)}</span>')
                continue
            m = re.match(r"^(\s*[A-Za-z0-9_.-]+)(\s*=\s*)(.*)$", line)
            if m:
                k, eq, rest = m.group(1), m.group(2), m.group(3)
                in_q = False
                cidx = -1
                for i, ch in enumerate(rest):
                    if ch == '"' and (i == 0 or rest[i - 1] != "\\"):
                        in_q = not in_q
                    elif ch == "#" and not in_q:
                        cidx = i
                        break
                val_part = rest[:cidx] if cidx >= 0 else rest
                com_part = rest[cidx:] if cidx >= 0 else ""
                val_hl = re.sub(
                    r'"(?:\\.|[^"\\])*"|\b(?:true|false)\b|0x[0-9a-fA-F_]+|\b\d+(?:\.\d+)?\b',
                    lambda x: (
                        f'<span class="tok-str">{html.escape(x.group(0))}</span>'
                        if x.group(0).startswith('"')
                        else (
                            f'<span class="tok-kw">{html.escape(x.group(0))}</span>'
                            if x.group(0) in ("true", "false")
                            else f'<span class="tok-num">{html.escape(x.group(0))}</span>'
                        )
                    ),
                    val_part,
                )
                com_hl = f'<span class="tok-com">{html.escape(com_part)}</span>' if com_part else ""
                out_lines.append(f'<span class="tok-key">{html.escape(k)}</span>{html.escape(eq)}{val_hl}{com_hl}')
            else:
                out_lines.append(html.escape(line))
        return "\n".join(out_lines)

    kws = _KEYWORDS.get(norm)
    if not kws:
        return html.escape(code)

    token_re = re.compile(
        r'(?P<com>//[^\n]*|/\*[\s\S]*?\*/|#[^\n]*)'
        r'|(?P<str>"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\')'
        r'|(?P<num>\b0x[0-9a-fA-F_]+\b|\b\d+(?:\.\d+)?\b)'
        r'|(?P<id>\b[A-Za-z_][A-Za-z0-9_]*\b)'
    )
    parts: list[str] = []
    pos = 0
    for m in token_re.finditer(code):
        if m.start() > pos:
            parts.append(html.escape(code[pos : m.start()]))
        kind = m.lastgroup
        tok = m.group(0)
        if kind == "com":
            if norm == "c" and tok.startswith("#"):
                parts.append(f'<span class="tok-kw">{html.escape(tok)}</span>')
            elif norm in ("rust", "ts", "c", "go") and tok.startswith("#") and norm != "bash":
                parts.append(html.escape(tok))
            else:
                parts.append(f'<span class="tok-com">{html.escape(tok)}</span>')
        elif kind == "str":
            parts.append(f'<span class="tok-str">{html.escape(tok)}</span>')
        elif kind == "num":
            parts.append(f'<span class="tok-num">{html.escape(tok)}</span>')
        elif kind == "id" and tok in kws:
            parts.append(f'<span class="tok-kw">{html.escape(tok)}</span>')
        else:
            parts.append(html.escape(tok))
        pos = m.end()
    if pos < len(code):
        parts.append(html.escape(code[pos:]))
    return "".join(parts)


def rewrite_md_href_to_html(href: str) -> str:
    """Rewrites relative wiki `.md` links to strictly relative `./*.html` links."""
    if href.startswith("#") or re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", href):
        return href
    path_part, sep, frag = href.partition("#")
    if path_part.endswith(".md"):
        stem = path_part[:-3]
        if "/" not in stem and stem in PAGE_SLUGS:
            out = f"./{stem}.html"
            return f"{out}#{frag}" if sep else out
    return href


def render_inline_md(text: str) -> str:
    # Protect inline code spans with placeholder tokens so bold/italic/link parsing can wrap code spans cleanly.
    code_slots: list[str] = []

    def stash_code(m: re.Match[str]) -> str:
        idx = len(code_slots)
        code_slots.append(f"<code>{html.escape(m.group(1))}</code>")
        return f"\x00CODE{idx}\x00"

    protected = re.sub(r"`([^`]+)`", stash_code, text)

    def render_plain(seg: str) -> str:
        escaped = html.escape(seg)
        escaped = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", escaped)
        escaped = re.sub(r"(?<!\*)\*([^*]+)\*(?!\*)", r"<em>\1</em>", escaped)
        return escaped

    out: list[str] = []
    pos = 0
    for lm in re.finditer(r"\[([^\]]+)\]\(([^)]+)\)", protected):
        out.append(render_plain(protected[pos : lm.start()]))
        label_html = render_plain(lm.group(1))
        href = rewrite_md_href_to_html(lm.group(2).strip())
        out.append(f'<a href="{html.escape(href, quote=True)}">{label_html}</a>')
        pos = lm.end()
    out.append(render_plain(protected[pos:]))
    joined = "".join(out)
    for idx, code_html in enumerate(code_slots):
        joined = joined.replace(f"\x00CODE{idx}\x00", code_html)
    return joined


def _split_table_row(line: str) -> list[str]:
    s = line.strip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|"):
        s = s[:-1]
    cells: list[str] = []
    cur: list[str] = []
    i = 0
    while i < len(s):
        if s[i] == "\\" and i + 1 < len(s) and s[i + 1] == "|":
            cur.append("|")
            i += 2
        elif s[i] == "|":
            cells.append("".join(cur).strip())
            cur = []
            i += 1
        else:
            cur.append(s[i])
            i += 1
    cells.append("".join(cur).strip())
    return cells


@dataclass(frozen=True)
class HeadingEntry:
    level: int
    text: str
    slug: str


def render_markdown_to_html(md_text: str) -> tuple[str, list[HeadingEntry]]:
    lines = md_text.splitlines()
    n = len(lines)
    i = 0
    out: list[str] = []
    headings: list[HeadingEntry] = []
    seen_slugs: dict[str, int] = {}

    def alloc_slug(title: str) -> str:
        base = slugify_heading(title) or "section"
        count = seen_slugs.get(base, 0)
        seen_slugs[base] = count + 1
        return base if count == 0 else f"{base}-{count}"

    while i < n:
        line = lines[i]
        stripped = line.strip()

        if not stripped:
            i += 1
            continue

        fm = re.match(r"^```([A-Za-z0-9_-]*)\s*$", stripped)
        if fm:
            lang = fm.group(1)
            i += 1
            code_lines: list[str] = []
            while i < n and not lines[i].strip().startswith("```"):
                code_lines.append(lines[i])
                i += 1
            if i < n:
                i += 1
            code_str = "\n".join(code_lines)
            hl = highlight_code(code_str, lang)
            lang_badge = f'<span class="code-lang">{html.escape(lang)}</span>' if lang else ""
            out.append(
                f'<div class="code-block">{lang_badge}<pre><code class="lang-{html.escape(lang or "text")}">{hl}</code></pre></div>'
            )
            continue

        hm = re.match(r"^(#{1,6})\s+(.+)$", stripped)
        if hm:
            lvl = len(hm.group(1))
            raw_title = hm.group(2).strip()
            slug = alloc_slug(raw_title)
            plain_title = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", raw_title)
            plain_title = re.sub(r"`([^`]*)`", r"\1", plain_title)
            headings.append(HeadingEntry(lvl, plain_title, slug))
            anchor = f'<a class="heading-anchor" href="#{slug}" aria-label="Link to section">#</a>' if lvl >= 2 else ""
            out.append(f'<h{lvl} id="{slug}">{render_inline_md(raw_title)}{anchor}</h{lvl}>')
            i += 1
            continue

        if re.fullmatch(r"[-*_]{3,}", stripped):
            out.append("<hr>")
            i += 1
            continue

        if stripped.startswith(">"):
            bq_lines: list[str] = []
            while i < n and lines[i].strip().startswith(">"):
                bq_lines.append(lines[i].strip()[1:].lstrip())
                i += 1
            out.append(f"<blockquote><p>{render_inline_md(' '.join(bq_lines))}</p></blockquote>")
            continue

        if "|" in stripped and i + 1 < n and re.match(r"^\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?$", lines[i + 1].strip()):
            headers = _split_table_row(lines[i])
            i += 2
            rows: list[list[str]] = []
            while i < n and lines[i].strip().startswith("|"):
                rows.append(_split_table_row(lines[i]))
                i += 1
            tbuf = ['<div class="table-wrap"><table><thead><tr>']
            for hcell in headers:
                tbuf.append(f"<th>{render_inline_md(hcell)}</th>")
            tbuf.append("</tr></thead><tbody>")
            for row in rows:
                tbuf.append("<tr>")
                for cell in row:
                    tbuf.append(f"<td>{render_inline_md(cell)}</td>")
                tbuf.append("</tr>")
            tbuf.append("</tbody></table></div>")
            out.append("".join(tbuf))
            continue

        if re.match(r"^(?:- |\* |\d+\. )", stripped):
            ordered = bool(re.match(r"^\d+\. ", stripped))
            tag = "ol" if ordered else "ul"
            lbuf = [f"<{tag}>"]
            while i < n:
                cur = lines[i]
                cstrip = cur.strip()
                if not cstrip:
                    break
                lm = re.match(r"^\d+\.\s+(.+)$", cstrip) if ordered else re.match(r"^[-*]\s+(.+)$", cstrip)
                if not lm:
                    break
                item_parts = [lm.group(1)]
                sub_items: list[str] = []
                i += 1
                while i < n:
                    nxt = lines[i]
                    if not nxt.strip():
                        break
                    sub_m = re.match(r"^  +[-*]\s+(.+)$", nxt)
                    if sub_m:
                        sub_items.append(sub_m.group(1))
                        i += 1
                        continue
                    if nxt.startswith("  ") and not re.match(r"^\s*(?:[-*]|\d+\.)\s+", nxt):
                        if sub_items:
                            sub_items[-1] += " " + nxt.strip()
                        else:
                            item_parts.append(nxt.strip())
                        i += 1
                        continue
                    break
                item_html = render_inline_md(" ".join(item_parts))
                if sub_items:
                    item_html += "<ul>" + "".join(f"<li>{render_inline_md(si)}</li>" for si in sub_items) + "</ul>"
                lbuf.append(f"<li>{item_html}</li>")
            lbuf.append(f"</{tag}>")
            out.append("".join(lbuf))
            continue

        p_lines: list[str] = []
        while i < n:
            cur = lines[i].strip()
            if (
                not cur
                or cur.startswith("#")
                or cur.startswith("```")
                or cur.startswith(">")
                or re.fullmatch(r"[-*_]{3,}", cur)
                or re.match(r"^(?:- |\* |\d+\. )", cur)
            ):
                break
            p_lines.append(cur)
            i += 1
        out.append(f"<p>{render_inline_md(' '.join(p_lines))}</p>")

    return "\n".join(out), headings


# ---------------------------------------------------------------------------
# Static HTML Site Shell, Assets & Ranked Client-Side Search Index
# ---------------------------------------------------------------------------


STYLE_CSS = """/* Generated by tools/gen_mod_wiki.py - zero external dependencies */
:root {
  --bg: #0d1016;
  --bg-elev: #141923;
  --bg-code: #0f131c;
  --border: #242c3c;
  --text: #e3e7f0;
  --text-muted: #97a2b8;
  --accent: #d8a657;
  --accent-soft: rgba(216, 166, 87, 0.14);
  --link: #7cb4ff;
  --link-hover: #a8cdff;
  --badge-bg: #1e2738;
  --badge-text: #d8a657;
  --tok-kw: #d68fff;
  --tok-str: #8bd49c;
  --tok-num: #f2b46d;
  --tok-key: #7cc4fa;
  --tok-com: #6d7891;
  --shadow: 0 10px 30px rgba(0, 0, 0, 0.42);
}

:root[data-theme="light"] {
  --bg: #f8f9fc;
  --bg-elev: #ffffff;
  --bg-code: #f1f4f9;
  --border: #d7dde8;
  --text: #1c2230;
  --text-muted: #58637a;
  --accent: #9b6816;
  --accent-soft: rgba(155, 104, 22, 0.11);
  --link: #1c5ec9;
  --link-hover: #134494;
  --badge-bg: #eef2f8;
  --badge-text: #8c5a0d;
  --tok-kw: #7c2ae8;
  --tok-str: #1f7a3e;
  --tok-num: #b85d00;
  --tok-key: #0b5ea8;
  --tok-com: #77829a;
  --shadow: 0 8px 24px rgba(15, 23, 42, 0.09);
}

* { box-sizing: border-box; }
html { scroll-behavior: smooth; }
body {
  margin: 0;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Oxygen, Ubuntu, Cantarell, sans-serif;
  background: var(--bg);
  color: var(--text);
  line-height: 1.6;
  font-size: 15px;
}

.layout {
  display: grid;
  grid-template-columns: 300px minmax(0, 1fr);
  min-height: 100vh;
}

.sidebar {
  position: sticky;
  top: 0;
  height: 100vh;
  overflow-y: auto;
  background: var(--bg-elev);
  border-right: 1px solid var(--border);
  padding: 16px 14px 28px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.brand {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 10px;
  border-bottom: 1px solid var(--border);
}

.brand-title {
  color: var(--accent);
  font-weight: 700;
  font-size: 16px;
  text-decoration: none;
  letter-spacing: 0.02em;
}

.theme-btn {
  background: transparent;
  border: 1px solid var(--border);
  color: var(--text-muted);
  border-radius: 6px;
  padding: 4px 8px;
  font-size: 12px;
  cursor: pointer;
}
.theme-btn:hover { color: var(--text); border-color: var(--accent); }

.search-wrap { position: relative; }
.search-input {
  width: 100%;
  background: var(--bg-code);
  border: 1px solid var(--border);
  border-radius: 7px;
  color: var(--text);
  padding: 8px 10px;
  font-size: 13px;
  outline: none;
}
.search-input:focus { border-color: var(--accent); }

.search-results {
  display: none;
  margin-top: 6px;
  max-height: 400px;
  overflow-y: auto;
  background: var(--bg-code);
  border: 1px solid var(--border);
  border-radius: 8px;
  box-shadow: var(--shadow);
}
.search-results.open { display: block; }
.search-item {
  display: block;
  padding: 8px 10px;
  border-bottom: 1px solid var(--border);
  text-decoration: none;
  color: var(--text);
}
.search-item:last-child { border-bottom: none; }
.search-item:hover, .search-item.selected { background: var(--accent-soft); }
.search-item-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.search-item-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--link);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.search-tag {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--badge-bg);
  color: var(--badge-text);
  flex-shrink: 0;
}
.search-item-snippet {
  font-size: 11.5px;
  color: var(--text-muted);
  margin-top: 2px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.search-empty { padding: 10px; font-size: 12px; color: var(--text-muted); }

/* Collapsible hierarchical category tree */
.nav-tree { display: flex; flex-direction: column; gap: 4px; }
.nav-cat {
  border: 1px solid transparent;
  border-radius: 7px;
}
.nav-cat.active-cat {
  border-color: var(--border);
  background: rgba(255, 255, 255, 0.015);
}
.nav-cat summary {
  list-style: none;
  cursor: pointer;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
  border-radius: 6px;
  user-select: none;
}
.nav-cat summary::-webkit-details-marker { display: none; }
.nav-cat summary::before {
  content: "+";
  display: inline-block;
  width: 14px;
  text-align: center;
  color: var(--accent);
  font-family: ui-monospace, monospace;
  font-weight: 700;
}
.nav-cat[open] summary::before { content: "-"; }
.nav-cat summary:hover { background: var(--accent-soft); color: var(--accent); }
.nav-cat.active-cat summary { color: var(--accent); }

.nav-sublist {
  list-style: none;
  margin: 0 0 6px 0;
  padding: 0 0 0 18px;
  border-left: 1px solid var(--border);
  margin-left: 14px;
}
.nav-sublink {
  display: block;
  padding: 3px 8px;
  border-radius: 5px;
  color: var(--text-muted);
  text-decoration: none;
  font-size: 12.5px;
  margin: 1px 0;
}
.nav-sublink:hover { color: var(--text); background: var(--accent-soft); }
.nav-sublink.active-page { color: var(--link); font-weight: 600; }

.content {
  max-width: 1080px;
  width: 100%;
  margin: 0 auto;
  padding: 26px 36px 64px;
}

.topbar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
  padding-bottom: 14px;
  margin-bottom: 20px;
  border-bottom: 1px solid var(--border);
  font-size: 12.5px;
  color: var(--text-muted);
}
.raw-md-link {
  color: var(--text-muted);
  text-decoration: none;
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 3px 9px;
  font-size: 12px;
}
.raw-md-link:hover { color: var(--accent); border-color: var(--accent); }

/* Landing page quick-jump cards */
.card-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(290px, 1fr));
  gap: 14px;
  margin: 18px 0 26px;
}
.dir-card {
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 15px 16px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dir-card:hover { border-color: var(--accent); }
.dir-card-title {
  font-size: 15.5px;
  font-weight: 700;
  color: var(--accent);
  text-decoration: none;
}
.dir-card-title:hover { text-decoration: underline; }
.dir-card-summary {
  font-size: 12.5px;
  color: var(--text-muted);
  margin: 0;
}
.dir-card-links {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 2px;
}
.dir-pill {
  font-size: 11.5px;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--bg-code);
  border: 1px solid var(--border);
  color: var(--link);
  text-decoration: none;
}
.dir-pill:hover { border-color: var(--accent); color: var(--accent); }

h1, h2, h3, h4 {
  color: var(--text);
  line-height: 1.3;
  scroll-margin-top: 18px;
}
h1 { font-size: 28px; margin-top: 0; color: var(--accent); }
h2 { font-size: 21px; margin-top: 32px; padding-bottom: 6px; border-bottom: 1px solid var(--border); }
h3 { font-size: 16.5px; margin-top: 24px; }

.heading-anchor {
  margin-left: 8px;
  color: var(--text-muted);
  text-decoration: none;
  opacity: 0.35;
  font-weight: 400;
}
h2:hover .heading-anchor, h3:hover .heading-anchor, .heading-anchor:focus { opacity: 1; color: var(--accent); }

a { color: var(--link); }
a:hover { color: var(--link-hover); }

code {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
  font-size: 0.88em;
  background: var(--bg-code);
  border: 1px solid var(--border);
  border-radius: 4px;
  padding: 1px 5px;
}

.code-block {
  position: relative;
  margin: 14px 0;
  background: var(--bg-code);
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
}
.code-lang {
  position: absolute;
  top: 6px;
  right: 10px;
  font-size: 11px;
  text-transform: uppercase;
  color: var(--text-muted);
  pointer-events: none;
}
.code-block pre {
  margin: 0;
  padding: 14px 16px;
  overflow-x: auto;
}
.code-block code {
  background: transparent;
  border: none;
  padding: 0;
  font-size: 13px;
  line-height: 1.5;
}

.tok-kw { color: var(--tok-kw); }
.tok-str { color: var(--tok-str); }
.tok-num { color: var(--tok-num); }
.tok-key { color: var(--tok-key); }
.tok-com { color: var(--tok-com); font-style: italic; }

blockquote {
  margin: 14px 0;
  padding: 10px 14px;
  border-left: 3px solid var(--accent);
  background: var(--accent-soft);
  border-radius: 0 6px 6px 0;
}
blockquote p { margin: 0; }

.table-wrap {
  width: 100%;
  overflow-x: auto;
  margin: 14px 0;
  border: 1px solid var(--border);
  border-radius: 8px;
}
table {
  width: 100%;
  border-collapse: collapse;
  font-size: 13.5px;
}
th, td {
  text-align: left;
  padding: 8px 11px;
  border-bottom: 1px solid var(--border);
  vertical-align: top;
}
thead th {
  background: var(--bg-elev);
  color: var(--accent);
  font-weight: 600;
  white-space: nowrap;
}
tbody tr:last-child td { border-bottom: none; }
tbody tr:hover { background: var(--accent-soft); }

.footer {
  margin-top: 44px;
  padding-top: 14px;
  border-top: 1px solid var(--border);
  display: flex;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 12px;
  color: var(--text-muted);
}

@media (max-width: 880px) {
  .layout { grid-template-columns: 1fr; }
  .sidebar { position: static; height: auto; border-right: none; border-bottom: 1px solid var(--border); }
  .content { padding: 20px 18px 48px; }
}
"""


WIKI_JS = """/* Generated by tools/gen_mod_wiki.py - zero external dependencies */
(function () {
  var root = document.documentElement;
  var themeBtn = document.getElementById("theme-toggle");

  function applyTheme(theme) {
    if (theme === "light") {
      root.setAttribute("data-theme", "light");
      if (themeBtn) themeBtn.textContent = "Dark";
    } else {
      root.removeAttribute("data-theme");
      if (themeBtn) themeBtn.textContent = "Light";
    }
  }

  try {
    var saved = localStorage.getItem("d2r-mod-wiki-theme");
    if (saved) applyTheme(saved);
  } catch (_) {}

  if (themeBtn) {
    themeBtn.addEventListener("click", function () {
      var next = root.getAttribute("data-theme") === "light" ? "dark" : "light";
      applyTheme(next);
      try {
        localStorage.setItem("d2r-mod-wiki-theme", next);
      } catch (_) {}
    });
  }

  /* On GitHub Pages (*.github.io/<repo>/...), upgrade raw .md links to GitHub blob URLs. */
  if (location.hostname && location.hostname.endsWith(".github.io")) {
    var owner = location.hostname.slice(0, -".github.io".length);
    var segs = location.pathname.split("/").filter(Boolean);
    var repo = segs.length > 0 ? segs[0] : "d2r-client";
    var mdLinks = document.querySelectorAll("a[data-github-md]");
    for (var i = 0; i < mdLinks.length; i++) {
      var rel = mdLinks[i].getAttribute("data-github-md");
      if (rel) {
        mdLinks[i].setAttribute("href", "https://github.com/" + owner + "/" + repo + "/blob/main/" + rel);
      }
    }
  }

  /* Load search-index.json over HTTP/HTTPS (GitHub Pages), with window.D2R_WIKI_SEARCH_INDEX fallback for file:// */
  var searchIndex = Array.isArray(window.D2R_WIKI_SEARCH_INDEX) ? window.D2R_WIKI_SEARCH_INDEX : [];
  if (location.protocol === "http:" || location.protocol === "https:") {
    try {
      fetch("./search-index.json")
        .then(function (resp) { return resp.ok ? resp.json() : null; })
        .then(function (data) {
          if (Array.isArray(data) && data.length > 0) {
            searchIndex = data;
          }
        })
        .catch(function () {});
    } catch (_) {}
  }

  var input = document.getElementById("wiki-search");
  var box = document.getElementById("wiki-search-results");
  var activeIdx = -1;
  var currentHits = [];

  function escapeHtml(s) {
    return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  }

  function scoreItem(item, query, terms) {
    var titleLower = item.title.toLowerCase();
    var tokens = item.tokens;
    for (var t = 0; t < terms.length; t++) {
      if (tokens.indexOf(terms[t]) === -1) return 0;
    }
    var score = 10;
    if (titleLower === query) score += 120;
    else if (titleLower.indexOf(query) === 0) score += 70;
    else if (titleLower.indexOf(query) !== -1) score += 45;
    if (item.category.toLowerCase().indexOf(query) !== -1) score += 12;
    for (var k = 0; k < terms.length; k++) {
      if (titleLower.indexOf(terms[k]) !== -1) score += 18;
    }
    return score;
  }

  function highlightSelection() {
    if (!box) return;
    var nodes = box.querySelectorAll(".search-item");
    for (var i = 0; i < nodes.length; i++) {
      if (i === activeIdx) nodes[i].classList.add("selected");
      else nodes[i].classList.remove("selected");
    }
  }

  function renderResults(rawQuery) {
    if (!box) return;
    var q = rawQuery.trim().toLowerCase();
    activeIdx = -1;
    currentHits = [];
    if (!q) {
      box.classList.remove("open");
      box.innerHTML = "";
      return;
    }
    var terms = q.split(/\\s+/);
    var scored = [];
    for (var i = 0; i < searchIndex.length; i++) {
      var s = scoreItem(searchIndex[i], q, terms);
      if (s > 0) scored.push({ item: searchIndex[i], score: s });
    }
    scored.sort(function (a, b) {
      if (b.score !== a.score) return b.score - a.score;
      return a.item.title.localeCompare(b.item.title);
    });
    currentHits = scored.slice(0, 28).map(function (x) { return x.item; });

    if (currentHits.length === 0) {
      box.innerHTML = '<div class="search-empty">No matching opcodes, callbacks, enums, or sections.</div>';
    } else {
      var out = [];
      for (var j = 0; j < currentHits.length; j++) {
        var h = currentHits[j];
        out.push(
          '<a class="search-item" href="' + escapeHtml(h.href) + '">' +
            '<div class="search-item-head">' +
              '<span class="search-item-title">' + escapeHtml(h.title) + "</span>" +
              '<span class="search-tag">' + escapeHtml(h.category) + "</span>" +
            "</div>" +
            '<div class="search-item-snippet">' + escapeHtml(h.snippet) + "</div>" +
          "</a>"
        );
      }
      box.innerHTML = out.join("");
    }
    box.classList.add("open");
  }

  if (input && box) {
    input.addEventListener("input", function () { renderResults(input.value); });
    input.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") {
        input.value = "";
        renderResults("");
        input.blur();
      } else if (ev.key === "ArrowDown" && currentHits.length > 0) {
        ev.preventDefault();
        activeIdx = (activeIdx + 1) % currentHits.length;
        highlightSelection();
      } else if (ev.key === "ArrowUp" && currentHits.length > 0) {
        ev.preventDefault();
        activeIdx = (activeIdx - 1 + currentHits.length) % currentHits.length;
        highlightSelection();
      } else if (ev.key === "Enter" && currentHits.length > 0) {
        ev.preventDefault();
        var pick = currentHits[activeIdx >= 0 ? activeIdx : 0];
        if (pick) location.href = pick.href;
      }
    });
    document.addEventListener("keydown", function (ev) {
      var tag = document.activeElement ? document.activeElement.tagName : "";
      if (ev.key === "/" && document.activeElement !== input && tag !== "INPUT" && tag !== "TEXTAREA" && !ev.ctrlKey && !ev.metaKey) {
        ev.preventDefault();
        input.focus();
      }
    });
  }
})();
"""


def build_search_index(model: WikiModel, page_headings: dict[str, list[HeadingEntry]]) -> list[dict[str, str]]:
    items: list[dict[str, str]] = []
    collisions = sdk._colliding_names(model.protocol)

    def push(title: str, category: str, snippet: str, href: str, extra_tokens: str = "") -> None:
        tok = f"{title} {category} {snippet} {extra_tokens}".lower()
        items.append({"title": title, "category": category, "snippet": snippet, "href": href, "tokens": tok})

    # 1. Pages & major headings
    for page in PAGES:
        push(page.title, page.group, page.summary, f"./{page.slug}.html", page.slug)
        if page.slug not in ("opcodes-c2s", "opcodes-s2c"):
            for h in page_headings.get(page.slug, []):
                if h.level in (2, 3):
                    push(h.text, page.group, f"Section in {page.title}", f"./{page.slug}.html#{h.slug}", h.slug)

    # 2. Subsystem headings on C2S & S2C pages
    for sub in C2S_SUBSYSTEMS:
        push(sub.heading, "C2S Subsystem", sub.description, f"./opcodes-c2s.html#{slugify_heading(sub.heading)}", sub.key)
    for sub in S2C_SUBSYSTEMS:
        push(sub.heading, "S2C Subsystem", sub.description, f"./opcodes-s2c.html#{slugify_heading(sub.heading)}", sub.key)

    # 3. All 13 Wasm host imports & 8 guest exports & built-in hooks
    for name, params, ret in sdk.EXPECTED_HOST_IMPORTS:
        sig = ", ".join(f"{p}:{t}" for p, t in params)
        push(
            f"d2r_host.{name}",
            "Wasm ABI",
            f"({sig}) -> {ret}",
            "./api-wasm-abi.html#host-imports-module-d2r_host",
            f"wasm host import {name}",
        )
    for name, sig, req in sdk.EXPECTED_GUEST_EXPORTS:
        push(
            name,
            "Wasm Export",
            f"{sig} ({'required' if req else 'optional'})",
            "./api-wasm-abi.html#guest-exports",
            f"wasm guest export {name}",
        )
    for h in model.builtin_hooks:
        push(
            h.hook_id,
            "Hook",
            f"{h.struct_name}: {h.doc}",
            "./api-wasm-abi.html#built-in-hook-catalog-d2-mod",
            f"{h.struct_name} {h.payload_type}",
        )

    # 4. Automap & ragdoll hooks/sub-opcodes
    for cname, hid in sorted(model.automap_hooks.items()):
        push(hid, "Automap API", f"Automap host hook/service ({cname})", "./api-automap-and-world.html#full-reveal-and-host-services", cname)
    for cname, hid in sorted(model.ragdoll_hooks.items()):
        if cname.startswith("HOOK_"):
            push(hid, "Showcase", f"Ragdoll physics custom hook ({cname})", "./showcase-mods.html#ragdoll-physics", cname)
    for c in model.ragdoll_subops:
        push(
            c.name,
            "Mod Protocol",
            f"ragdoll-physics 0xEC sub-opcode {c.value}",
            "./api-mod-protocol.html#corpse-transport-walkthrough",
            f"0xec ragdoll corpse {c.value}",
        )

    # 5. Clean-room enums & constants from Value Tables
    for c in model.d2r_capabilities:
        num = c.numeric or 0
        push(c.name, "Capability", f"D2R capability mask 0x{num:04X} ({c.value})", "./value-tables-and-enums.html#capabilities", f"0x{num:04x}")
    for c in model.d2r_event_opcodes:
        hx = f"0x{c.numeric:02X}" if c.numeric is not None else c.value
        push(f"{c.name} ({hx})", "D2R Protocol", f"Native D2R extended opcode {hx}", "./value-tables-and-enums.html#mod-protocol-codes", f"{c.name} {hx}")
    for cname, cop in (
        ("MOD_MANIFEST", model.protocol.abi.mod_manifest_opcode),
        ("MOD_HANDSHAKE", model.protocol.abi.mod_handshake_opcode),
        ("MOD_REJECT", model.protocol.abi.mod_reject_opcode),
        ("MOD_MESSAGE", model.protocol.abi.mod_message_opcode),
    ):
        push(f"{cname} (0x{cop:02X})", "Mod Protocol", f"D2R mod protocol frame 0x{cop:02X}", "./api-mod-protocol.html#handshake-sequence", f"{cname} 0x{cop:02x}")
    for c in model.item_save_flags:
        hx = f"0x{c.numeric:08X}" if c.numeric is not None else c.value
        push(c.name, "Item Flag", f"Item bitstream flag {hx}", "./value-tables-and-enums.html#item-flags", f"item flag {hx}")
    for c in model.item_wire_flags:
        hx = f"0x{c.numeric:08X}" if c.numeric is not None else c.value
        push(f"ItemFlags::{c.name}", "Item Flag", f"Wire item flag {hx}", "./value-tables-and-enums.html#item-flags", f"{c.name} {hx}")
    for c in model.item_qualities:
        push(c.name, "Item Quality", f"Item quality value {c.value}", "./value-tables-and-enums.html#item-qualities", f"quality {c.value}")
    for c in model.item_modes:
        push(c.name, "Item Mode", f"Item mode value {c.value}", "./value-tables-and-enums.html#item-modes", f"mode {c.value}")
    for idx, v in enumerate(model.item_actions):
        push(f"ItemAction::{v.name}", "Item Action", f"0x9C/0x9D action 0x{idx:02X} ({idx})", "./value-tables-and-enums.html#item-actions", f"{v.name} 0x{idx:02x}")
    for v in model.mod_reject_reasons:
        push(f"ModRejectReason::{v.name}", "Mod Protocol", f"0xEB rejection reason code {v.value}", "./value-tables-and-enums.html#mod-protocol-codes", v.name)
    for v in model.monster_rarities:
        push(f"MonsterRarity::{v.name}", "Monster Rarity", f"Automap 6-tier rarity ({v.name})", "./value-tables-and-enums.html#monster-rarity", v.name)

    # 5b. Host-decoded .txt bitstream schemas (0x9C/0x9D, 0xAC, 0xA8, 0xAA)
    for tname, summary, extra in HOST_DECODED_SEARCH_ENTRIES:
        anchor = slugify_heading(f"Decoded: {tname}")
        push(
            tname,
            "Decoded Bitstream",
            summary,
            f"./opcodes-s2c.html#{anchor}",
            f"{tname} {extra}",
        )

    # 6. All C2S & S2C opcodes (hex, callbacks, send helpers, fields)
    for direction, packets in (("c2s", model.protocol.c2s), ("s2c", model.protocol.s2c)):
        dir_upper = direction.upper()
        cat_label = f"{dir_upper} Opcode"
        for pkt in packets:
            anchor = slugify_heading(f"{dir_upper} 0x{pkt.opcode:02X}: {pkt.pascal_name}")
            ts_on, ts_send, rust_on, rust_send = _sdk_methods_for_packet(pkt, collisions)
            fields_str = " ".join(f.name for f in pkt.fields)
            clean_on = ts_on.replace("`", "")
            clean_send = ts_send.replace("`", "")
            push(
                f"{dir_upper} 0x{pkt.opcode:02X} {pkt.pascal_name}",
                cat_label,
                f"{pkt.snake_name} ({pkt.status}) | {clean_on} | {clean_send}",
                f"./opcodes-{direction}.html#{anchor}",
                f"0x{pkt.opcode:02x} {pkt.opcode} {pkt.snake_name} {ts_on} {ts_send} {rust_on} {rust_send} {fields_str} {pkt.note}",
            )

    return items


def _render_index_cards_html() -> str:
    cards: list[str] = ['<section class="card-grid" aria-label="Wiki Directory">']
    for cat in SIDEBAR_TREE:
        pills = "".join(
            f'<a class="dir-pill" href="{html.escape(sub.href, quote=True)}">{html.escape(sub.label)}</a>'
            for sub in cat.subentries
        )
        cards.append(
            '<div class="dir-card">'
            f'<a class="dir-card-title" href="{html.escape(cat.primary_href, quote=True)}">{html.escape(cat.title)}</a>'
            f'<p class="dir-card-summary">{html.escape(cat.summary)}</p>'
            f'<div class="dir-card-links">{pills}</div>'
            "</div>"
        )
    cards.append("</section>")
    return "\n".join(cards)


def render_html_page(page: PageMeta, body_html: str) -> str:
    nav_parts: list[str] = ['<nav class="nav-tree" aria-label="Wiki Navigation">']
    for cat in SIDEBAR_TREE:
        is_active_cat = page.slug in cat.page_slugs
        open_attr = " open" if (is_active_cat or page.slug == "index") else ""
        cls = "nav-cat active-cat" if is_active_cat else "nav-cat"
        nav_parts.append(f'<details class="{cls}"{open_attr}>')
        nav_parts.append(f"<summary>{html.escape(cat.title)}</summary>")
        nav_parts.append('<ul class="nav-sublist">')
        for sub in cat.subentries:
            sub_target = sub.href.split("#", 1)[0]
            sub_cls = "nav-sublink active-page" if sub_target == f"./{page.slug}.html" else "nav-sublink"
            nav_parts.append(
                f'<li><a class="{sub_cls}" href="{html.escape(sub.href, quote=True)}">{html.escape(sub.label)}</a></li>'
            )
        nav_parts.append("</ul>")
        nav_parts.append("</details>")
    nav_parts.append("</nav>")

    if page.slug == "index":
        marker = '<h2 id="categorized-wiki-directory">'
        if marker in body_html:
            body_html = body_html.replace(marker, _render_index_cards_html() + "\n" + marker, 1)

    raw_md_rel = f"../{page.slug}.md"
    github_md_path = f"docs/mod-wiki/{page.slug}.md"

    return "\n".join(
        [
            "<!DOCTYPE html>",
            '<html lang="en">',
            "<head>",
            '  <meta charset="utf-8">',
            '  <meta name="viewport" content="width=device-width, initial-scale=1">',
            f"  <title>{html.escape(page.title)} - D2R Mod Wiki</title>",
            '  <link rel="stylesheet" href="./assets/style.css">',
            "</head>",
            "<body>",
            '  <div class="layout">',
            '    <aside class="sidebar">',
            '      <div class="brand">',
            '        <a class="brand-title" href="./index.html">D2R Mod Wiki</a>',
            '        <button id="theme-toggle" class="theme-btn" type="button" title="Toggle theme">Light</button>',
            "      </div>",
            '      <div class="search-wrap">',
            '        <input id="wiki-search" class="search-input" type="search" placeholder="Search opcodes, callbacks, enums... (/)" autocomplete="off" aria-label="Search Mod Wiki">',
            '        <div id="wiki-search-results" class="search-results" role="listbox"></div>',
            "      </div>",
            "      " + "\n      ".join(nav_parts),
            "    </aside>",
            '    <main class="content">',
            '      <div class="topbar">',
            f'        <span>{html.escape(page.group)} &middot; {html.escape(page.title)}</span>',
            f'        <a class="raw-md-link" href="{raw_md_rel}" data-github-md="{github_md_path}">View raw Markdown (.md)</a>',
            "      </div>",
            "      <article>",
            body_html,
            "      </article>",
            '      <footer class="footer">',
            "        <span>Generated deterministically from live protocol &amp; client sources via <code>tools/gen_mod_wiki.py</code></span>",
            f'        <a href="{raw_md_rel}" data-github-md="{github_md_path}">View raw Markdown (.md)</a>',
            "      </footer>",
            "    </main>",
            "  </div>",
            '  <script src="./assets/search-index.js"></script>',
            '  <script src="./assets/wiki.js"></script>',
            "</body>",
            "</html>",
            "",
        ]
    )


# ---------------------------------------------------------------------------
# Full Output Generation & File I/O
# ---------------------------------------------------------------------------


def generate_all_files(proto_dir: Path) -> dict[Path, str]:
    model = load_wiki_model(proto_dir)

    md_contents: dict[str, str] = {
        "index": render_index_md(model),
        "api-wasm-abi": render_wasm_abi_md(model),
        "api-mod-protocol": render_mod_protocol_md(model),
        "api-automap-and-world": render_automap_and_world_md(model),
        "opcodes-c2s": render_opcodes_page_md(model, "c2s"),
        "opcodes-s2c": render_opcodes_page_md(model, "s2c"),
        "value-tables-and-enums": render_value_tables_md(model),
        "showcase-mods": render_showcase_mods_md(model),
    }

    outputs: dict[Path, str] = {}
    rendered_bodies: dict[str, str] = {}
    page_headings: dict[str, list[HeadingEntry]] = {}

    for page in PAGES:
        md_text = md_contents[page.slug]
        outputs[WIKI_DIR / f"{page.slug}.md"] = md_text
        body_html, headings = render_markdown_to_html(md_text)
        rendered_bodies[page.slug] = body_html
        page_headings[page.slug] = headings

    for page in PAGES:
        outputs[HTML_DIR / f"{page.slug}.html"] = render_html_page(page, rendered_bodies[page.slug])

    search_index = build_search_index(model, page_headings)
    search_json = json.dumps(search_index, ensure_ascii=True, separators=(",", ":"))
    search_js = (
        "// Generated by tools/gen_mod_wiki.py - offline file:// fallback matching ./search-index.json.\n"
        f"window.D2R_WIKI_SEARCH_INDEX = {search_json};\n"
    )

    outputs[HTML_DIR / ".nojekyll"] = ""
    outputs[HTML_DIR / "search-index.json"] = search_json + "\n"
    outputs[HTML_DIR / "assets" / "style.css"] = STYLE_CSS
    outputs[HTML_DIR / "assets" / "wiki.js"] = WIKI_JS
    outputs[HTML_DIR / "assets" / "search-index.js"] = search_js
    return outputs


def write_outputs(outputs: dict[Path, str]) -> None:
    for path, content in sorted(outputs.items()):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode("utf-8"))


def check_outputs(outputs: dict[Path, str]) -> list[str]:
    problems: list[str] = []
    for path, expected in sorted(outputs.items()):
        rel = path.relative_to(REPO_ROOT).as_posix()
        if not path.is_file():
            problems.append(f"MISSING: {rel}")
            continue
        actual_bytes = path.read_bytes()
        expected_bytes = expected.encode("utf-8")
        if actual_bytes != expected_bytes:
            actual = actual_bytes.decode("utf-8", errors="replace")
            diff = "\n".join(
                list(
                    difflib.unified_diff(
                        actual.splitlines(),
                        expected.splitlines(),
                        fromfile=f"disk/{rel}",
                        tofile=f"generated/{rel}",
                        lineterm="",
                    )
                )[:40]
            )
            problems.append(f"DRIFT: {rel}\n{diff}")
    if WIKI_DIR.is_dir():
        expected_paths = {p.resolve() for p in outputs}
        for existing in sorted(WIKI_DIR.rglob("*")):
            if existing.is_file() and existing.resolve() not in expected_paths:
                problems.append(f"UNEXPECTED FILE: {existing.relative_to(REPO_ROOT).as_posix()}")
    return problems


# ---------------------------------------------------------------------------
# Self-Test Suite (`--test`)
# ---------------------------------------------------------------------------


class _HtmlLinkAnchorCollector(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.ids: set[str] = set()
        self.hrefs: list[str] = []
        self.srcs: list[str] = []
        self.link_hrefs: list[str] = []
        self.raw_md_links: list[tuple[str, str]] = []
        self.details_count = 0

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        amap = dict(attrs)
        if amap.get("id"):
            self.ids.add(amap["id"])  # type: ignore[arg-type]
        if tag == "details":
            self.details_count += 1
        if tag == "a" and amap.get("href") is not None:
            href = amap["href"] or ""
            self.hrefs.append(href)
            if amap.get("data-github-md"):
                self.raw_md_links.append((href, amap["data-github-md"] or ""))
        elif tag == "link" and amap.get("href") is not None:
            self.link_hrefs.append(amap["href"] or "")
        elif tag == "script" and amap.get("src") is not None:
            self.srcs.append(amap["src"] or "")


class ModWikiTests(unittest.TestCase):
    proto_dir: Path
    outputs: dict[Path, str]
    model: WikiModel

    @classmethod
    def setUpClass(cls) -> None:
        cls.proto_dir = sdk.resolve_d2_proto()
        cls.model = load_wiki_model(cls.proto_dir)
        cls.outputs = generate_all_files(cls.proto_dir)

    def test_determinism_byte_for_byte(self) -> None:
        second = generate_all_files(self.proto_dir)
        self.assertEqual(set(self.outputs.keys()), set(second.keys()))
        for path in self.outputs:
            self.assertEqual(self.outputs[path], second[path], f"Non-deterministic output: {path}")

    def test_all_expected_pages_nojekyll_and_search_json_exist(self) -> None:
        for page in PAGES:
            self.assertIn(WIKI_DIR / f"{page.slug}.md", self.outputs)
            self.assertIn(HTML_DIR / f"{page.slug}.html", self.outputs)
        self.assertIn(HTML_DIR / ".nojekyll", self.outputs)
        self.assertEqual(self.outputs[HTML_DIR / ".nojekyll"], "")
        self.assertIn(HTML_DIR / "search-index.json", self.outputs)

    def test_opcode_counts_and_complete_subsystem_partition(self) -> None:
        c2s_md = self.outputs[WIKI_DIR / "opcodes-c2s.md"]
        s2c_md = self.outputs[WIKI_DIR / "opcodes-s2c.md"]
        c2s_sections = re.findall(r"^### C2S 0x[0-9A-F]{2}: ", c2s_md, re.M)
        s2c_sections = re.findall(r"^### S2C 0x[0-9A-F]{2}: ", s2c_md, re.M)
        self.assertEqual(len(c2s_sections), 103)
        self.assertEqual(len(s2c_sections), 146)
        self.assertEqual(len(set(c2s_sections)), 103)
        self.assertEqual(len(set(s2c_sections)), 146)
        self.assertIn("96 typed (103 total)", c2s_md)
        self.assertIn("130 typed (146 total)", s2c_md)
        for pkt in self.model.protocol.c2s:
            self.assertIn(pkt.opcode, _C2S_SUBSYSTEM_BY_OP, f"Unclassified C2S opcode 0x{pkt.opcode:02X}")
        for pkt in self.model.protocol.s2c:
            self.assertIn(pkt.opcode, _S2C_SUBSYSTEM_BY_OP, f"Unclassified S2C opcode 0x{pkt.opcode:02X}")

    def test_markdown_links_and_anchors(self) -> None:
        md_ids: dict[str, set[str]] = {}
        for page in PAGES:
            _, headings = render_markdown_to_html(self.outputs[WIKI_DIR / f"{page.slug}.md"])
            md_ids[f"{page.slug}.md"] = {h.slug for h in headings}

        for page in PAGES:
            md = self.outputs[WIKI_DIR / f"{page.slug}.md"]
            cleaned = re.sub(r"```[\s\S]*?```", "", md)
            for match in re.finditer(r"\[[^\]]+\]\(([^)]+)\)", cleaned):
                target = match.group(1).strip()
                if target.startswith(("http://", "https://")):
                    continue
                self.assertFalse(target.startswith("/"), f"Root-absolute MD link in {page.slug}.md: {target}")
                path_part, sep, frag = target.partition("#")
                target_file = f"{page.slug}.md" if not path_part else path_part
                self.assertIn(target_file, md_ids, f"Broken MD link in {page.slug}.md -> {target}")
                if sep and frag:
                    self.assertIn(frag, md_ids[target_file], f"Broken MD anchor in {page.slug}.md -> {target}")

    def test_html_relative_links_sidebar_anchors_and_zero_cdn(self) -> None:
        collectors: dict[str, _HtmlLinkAnchorCollector] = {}
        for page in PAGES:
            c = _HtmlLinkAnchorCollector()
            c.feed(self.outputs[HTML_DIR / f"{page.slug}.html"])
            collectors[f"{page.slug}.html"] = c

        virtual_paths = {p.resolve() for p in self.outputs}

        for page in PAGES:
            fname = f"{page.slug}.html"
            c = collectors[fname]
            self.assertEqual(c.details_count, len(SIDEBAR_TREE), f"Expected {len(SIDEBAR_TREE)} collapsible sidebar categories on {fname}")
            self.assertGreaterEqual(len(c.raw_md_links), 1, f"Missing raw .md link on {fname}")
            for href, gh_rel in c.raw_md_links:
                self.assertEqual(href, f"../{page.slug}.md")
                self.assertEqual(gh_rel, f"docs/mod-wiki/{page.slug}.md")

            for asset_ref in c.link_hrefs + c.srcs:
                self.assertFalse(asset_ref.startswith(("http://", "https://", "/")), f"Invalid asset ref: {asset_ref}")
                resolved = (HTML_DIR / asset_ref).resolve()
                self.assertIn(resolved, virtual_paths, f"Missing asset {asset_ref} referenced by {fname}")

            allowed_external = {
                "https://www.nexusmods.com/diablo2resurrected/mods/1402",
            }
            for href in c.hrefs:
                self.assertFalse(href.startswith("/"), f"Root-absolute link in {fname}: {href}")
                if href.startswith(("http://", "https://")):
                    self.assertIn(href, allowed_external, f"Unexpected external link in {fname}: {href}")
                    continue
                path_part, sep, frag = href.partition("#")
                if not path_part:
                    self.assertIn(frag, c.ids, f"Broken same-page anchor #{frag} in {fname}")
                    continue
                resolved = (HTML_DIR / path_part).resolve()
                self.assertIn(resolved, virtual_paths, f"Broken HTML link {href} in {fname}")
                if sep and frag:
                    target_name = resolved.name
                    self.assertIn(target_name, collectors, f"Anchor target not HTML: {href}")
                    self.assertIn(frag, collectors[target_name].ids, f"Broken anchor {href} in {fname}")

        for slug in ("showcase-mods", "api-mod-protocol"):
            html_text = self.outputs[HTML_DIR / f"{slug}.html"]
            self.assertIn("4Spartah", html_text, f"Missing 4Spartah credit in {slug}.html")
            self.assertIn(
                "https://www.nexusmods.com/diablo2resurrected/mods/1402",
                html_text,
                f"Missing original Nexus Mods link in {slug}.html",
            )

    def test_search_index_json_and_js_parity_and_coverage(self) -> None:
        raw_json = self.outputs[HTML_DIR / "search-index.json"]
        raw_js = self.outputs[HTML_DIR / "assets" / "search-index.js"]
        m = re.search(r"window\.D2R_WIKI_SEARCH_INDEX\s*=\s*(\[.*\]);", raw_js, re.S)
        self.assertIsNotNone(m)
        data_json = json.loads(raw_json)
        data_js = json.loads(m.group(1))  # type: ignore[union-attr]
        self.assertEqual(data_json, data_js)
        self.assertGreater(len(data_json), 350)

        all_tokens = "\n".join(e["tokens"] for e in data_json)
        for required_term in (
            "0x01",
            "0x0c",
            "0x9c",
            "0xec",
            "onwalk",
            "onunithit",
            "sendchat",
            "f_ethereal",
            "cap_mod_protocol",
            "d2r_host.subscribe_packet",
            "mod:automap.find_path",
            "subop_corpse_landed",
            "decodeditem",
            "decodedassignbits",
            "decodedstatestat",
            "decodedunitstate",
            "decoded_stats",
            "decoded_states",
        ):
            self.assertIn(required_term, all_tokens, f"Missing required search term: {required_term}")

        s2c_md = self.outputs[WIKI_DIR / "opcodes-s2c.md"]
        s2c_html = self.outputs[HTML_DIR / "opcodes-s2c.html"]
        for schema_name in sdk.EXPECTED_HOST_DECODED_TYPES:
            self.assertIn(schema_name, s2c_md, f"Missing {schema_name} in opcodes-s2c.md")
            self.assertIn(schema_name, s2c_html, f"Missing {schema_name} in opcodes-s2c.html")

        collectors: dict[str, set[str]] = {}
        for page in PAGES:
            col = _HtmlLinkAnchorCollector()
            col.feed(self.outputs[HTML_DIR / f"{page.slug}.html"])
            collectors[f"{page.slug}.html"] = col.ids
        for entry in data_json:
            href = entry["href"]
            self.assertTrue(href.startswith("./"), f"Search href not relative: {href}")
            self.assertTrue(entry["category"], f"Missing category on search entry: {entry}")
            self.assertTrue(entry["snippet"], f"Missing snippet on search entry: {entry}")
            pp, sep, frag = href[2:].partition("#")
            self.assertIn(pp, collectors, f"Search href points to unknown page: {href}")
            if sep and frag:
                self.assertIn(frag, collectors[pp], f"Search href points to missing anchor: {href}")

    def test_builtin_hooks_and_no_unrendered_bold_in_html(self) -> None:
        self.assertGreaterEqual(len(self.model.builtin_hooks), 12)
        hook_ids = {h.hook_id for h in self.model.builtin_hooks}
        self.assertIn("table.parse_tsv", hook_ids)
        self.assertIn("loot.evaluate", hook_ids)
        for page in PAGES:
            raw_html = self.outputs[HTML_DIR / f"{page.slug}.html"]
            no_code = re.sub(r"<code\b[^>]*>.*?</code>", "", raw_html, flags=re.S)
            self.assertNotIn("**", no_code, f"Unrendered bold markdown '**' found in {page.slug}.html")

    def test_no_external_cdn_in_css(self) -> None:
        css = self.outputs[HTML_DIR / "assets" / "style.css"]
        self.assertNotIn("http://", css)
        self.assertNotIn("https://", css)
        self.assertNotIn("@import", css)

    def test_zero_clean_room_wording_and_preserved_credits_and_binary_abi(self) -> None:
        for path, content in self.outputs.items():
            low = content.lower()
            self.assertNotIn("clean-room", low, f"Forbidden 'clean-room' wording in {path}")
            self.assertNotIn("clean room", low, f"Forbidden 'clean room' wording in {path}")
        showcase_md = self.outputs[WIKI_DIR / "showcase-mods.md"]
        self.assertIn("Idea by 4Spartah", showcase_md)
        self.assertIn("https://www.nexusmods.com/diablo2resurrected/mods/1402", showcase_md)
        self.assertIn("Dr0", showcase_md)
        self.assertIn("d2r-mod-sdk", showcase_md)
        self.assertIn("BinReader", showcase_md)
        abi_md = self.outputs[WIKI_DIR / "api-wasm-abi.md"]
        self.assertIn("MOD_BIN_ABI_VERSION", abi_md)
        self.assertIn("MAX_MOD_PACKET_BIN", abi_md)
        self.assertNotIn("MAX_MOD_PACKET_JSON", abi_md)
        self.assertIn("24-byte little-endian records", abi_md)
        self.assertIn('permissions = ["world.command"]', abi_md)
        self.assertIn("d2r_mod_on_world_reply", abi_md)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate and validate the D2R Mod Wiki (Markdown + static HTML).")
    parser.add_argument("--d2-proto", help="Path to sibling d2-proto checkout (auto-detected if omitted).")
    parser.add_argument("--check", action="store_true", help="Verify generated files match disk byte-for-byte.")
    parser.add_argument("--test", action="store_true", help="Run generator self-tests (links, anchors, search, determinism).")
    args = parser.parse_args(argv)

    proto_dir = sdk.resolve_d2_proto(args.d2_proto)

    if args.test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(ModWikiTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1

    outputs = generate_all_files(proto_dir)

    if args.check:
        problems = check_outputs(outputs)
        if problems:
            for prob in problems:
                print(prob, file=sys.stderr)
            print(f"\nFound {len(problems)} drift/missing issue(s). Run `python tools/gen_mod_wiki.py`.", file=sys.stderr)
            return 1
        print(f"OK: {len(outputs)} Mod Wiki files match generator output byte-for-byte.")
        return 0

    write_outputs(outputs)
    md_count = sum(1 for p in outputs if p.suffix == ".md")
    html_count = sum(1 for p in outputs if p.suffix == ".html")
    print(f"Generated {len(outputs)} files ({md_count} Markdown pages, {html_count} HTML pages + search-index.json + assets + .nojekyll).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
