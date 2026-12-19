"""Cut a playtest ZIP from the integration release build. REFUSES without a passing release-gate verdict.

    python -I scripts/package_playtest.py <zip_number> <template_zip> <purpose> --saves DIR
        (<zip_number> accepts unprefixed SemVer such as 1.2.3-rc.1+build.5 or a legacy number such as 57a)
        [--worktree LAYOUT] [--target-dir DIR] [--out DIR] [--gate-root DIR] [--branch NAME]
        --gateway-rev SHA --gateway-sha256 HEX [--companions DIR]
        [--licences STAGE] [--built-client EXE] [--server-stage DIR] [--server-rev SHA]

Multi-repository layout (tools/d2layout.py): --worktree is the layout root holding d2r-client and its siblings
(default: the parent of this repository). The packaged commit is d2r-client's HEAD; the ZIP records every source
it is made of: d2r-client, the sibling d2r-engine (and d2-proto once pinned) that the committed [patch] builds
against, and the fork commits of the Cargo.lock files. They go into d2r-realm.manifest (`source <name> <sha>`
lines, which the launcher writes to its log), BUILD.json and the .json sidecar. The packager refuses when a sibling
is dirty or its HEAD is not the consumer's pin (unless the difference is documentation or the sibling's own
.cargo/), when --target-dir comes from a VPS build (`<target-dir>/../build.json`) of other revisions, and when the
gate verdict names other source revisions.
--out defaults to the `playtest_share` setting (the HTTP share; D2R_PLAYTEST_SHARE or d2.settings.json); use a
scratch folder for dry runs. --target-dir defaults to the `target_dir` setting; --gate-root to `release_gate_dir`.

The template supplies only the pinned dxcompiler.dll and its three licence files. All launchers come from
tools/package in the packager checkout. Play.cmd defaults to offline TCP/IP. Versioned launchers cover
1.14d MadWars and both 1.14d and 3.4 private gateways and TCP/IP. LocalRealm.ps1 is shared.
--saves supplies only the seven reviewed level-99 legacy expansion saves,
one per class. The packager puts them in 1.14d-saves/ beside the client executable.
The five project executables must pass the release privacy scan. Purpose, branch,
local paths, job labels and diagnostic output stay out of distribution metadata.

Licences: `licenses/` is the licence stage of the same build (`--licences`, default
`<target-dir>/../licence-stage`, written by the build with scripts/package_licences.py
collect): the project licence, every shipped crate's licence from cargo metadata of the built tree, the ported-source
notices, the MPL-2.0 source statement and the translator's GPL notice with its corresponding source. The packager
refuses a stage of other revisions, of a dirty tree or of other binaries, and adds the DXC release licence files from
the template's licenses/DXC/ folder. The DLL and all three texts are checked against pinned hashes. Both stages
must match the reviewed paths in release_inventory.py, including exact casing and no links. The actual staged
README, program licences, reader notices and translator source statement are checked before creating the ZIP.

Game server (tcpip-package): every ZIP ships the latest built d2-server.exe at the ZIP root, beside d2r-client.exe,
where the client's TCP/IP game looks for it. It comes from the stage of the server root's canonical VPS release build
(`--server-stage`, default `<target-dir>/../d2-server-stage`; `python -I scripts/package_server.py fetch --out DIR`
writes it): d2-server.exe, its REVISION and `licenses/d2-server/` (its AGPL licence, notices, crates and their licence
texts). The packager checks the executable SHA-256, the revision and build time in REVISION, the requested
`--server-rev` and the licence inventory against the stage. It records the server's digest and revisions
(d2-server, and the d2-proto and casc-reader-rs revisions its Cargo.toml pins) in
d2r-realm.manifest (`server-sha256`, `source d2-server...` lines: the launcher verifies the digest and logs the lines),
BUILD.json (`d2_server`) and the sidecar. The release gate tests this exact server too (leg s, tcpip-gate-leg-s:
it starts the stage's d2-server.exe on a loopback port against the installed game and stops it orderly): the verdict's
`server` record must match the executable, source revisions, build time and exact server-stage.json bytes.

Gateway: --companions (default <target-dir>/../runtime) supplies only d2-gateway.exe and the reviewed
gateway-NOTICE.md. The gateway must match tools/ci/gateway.rev, the caller's SHA-256 and the gate verdict.
The launcher logs its revision. BUILD.json and the sidecar record that revision, source URL, licence and hash.

Stack: the shipped client runs with a 64 MB main stack. build.rs links it (/STACK:67108864,4096), so the client the
build writes, the licence stage records, the gate stages and the ZIP ships is one file; the packager refuses a client
whose SizeOfStackReserve is not 0x4000000. Clients built before that change linked 16 MB and got the 64 MB from
`editbin /STACK:67108864` after the build. For such a client, `--built-client EXE` (the as-built exe, whose sha256
must be the stage's) makes the packager accept that one difference only: same length, the packaged
SizeOfStackReserve exactly 0x4000000, SizeOfStackCommit unchanged, and identical bytes once the optional header
CheckSum and SizeOfStackReserve of both are zeroed. Anything else fails as before. BUILD.json and the sidecar
record both hashes (`client_stack_edit`); the gate verdict names the packaged hash. Versioned ZIPs use
`d2r-client-<VERSION>-windows-x64.zip`. Legacy labels keep `d2r-client-playtest-z<zip>-<rev>-win64.zip`.

Release gate (scripts/release_gate.py): the ZIP is built only when `<gate-root>/<HEAD>/verdict.json` exists, says
`pass`, names the exact HEAD commit and the SHA-256 of the client binary being packaged (a rebuild after the gate,
or a gate run on another tree, does not count), and its leg s passed on the d2-server.exe being packaged (its SHA-256
and revision; a server stage fetched again after the gate does not count). Run `python -I scripts/release_gate.py run` first.

All four legs (sfab), source revisions, executables and compiler must match. Use a private system temporary
directory on the output volume (set TEMP/TMPDIR if necessary). Only checked files are renamed into --out.
"""
from __future__ import annotations

import argparse
import contextlib
import datetime
import hashlib
import importlib.util
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from typing import Callable, TextIO

HERE = Path(__file__).resolve().parent
LICENCES = "licenses/"
PLAY_CMD = "Play.cmd"
IDS_CMD = "ids.cmd"
IDS_SH = "ids.sh"
PRESET_DIR = HERE.parent / "tools/package"
LOCAL_REALM = "LocalRealm.ps1"
PRESET_NAMES = ("Play-1.14d-MadWars-online.cmd", "Play-1.14d-Gateway.cmd", "Play-1.14d-TCPIP.cmd",
                "Play-3.4-Gateway.cmd", "Play-3.4-TCPIP.cmd", LOCAL_REALM)


def launcher_path(name: str, client_root: Path | None = None) -> Path:
    root = client_root if client_root is not None else HERE.parent
    if name in (IDS_CMD, IDS_SH):
        return root / name
    if name in (PLAY_CMD, *PRESET_NAMES):
        return root / "tools/package" / name
    raise SystemExit("package_playtest: unexpected launcher")


def launcher_bytes(name: str) -> bytes:
    data = gateway.regular(launcher_path(name))
    if name.endswith(".sh"):
        if not data.strip() or not data.endswith(b"\n") or b"\r" in data:
            raise SystemExit(f"package_playtest: {name} must use LF line ends")
        return data
    stripped = data.replace(b"\r\n", b"")
    if not stripped.strip() or not data.endswith(b"\r\n") or b"\n" in stripped or b"\r" in stripped:
        raise SystemExit(f"package_playtest: {name} must use CRLF line ends")
    return data


def realm_presets() -> dict[str, bytes]:
    presets = {name: launcher_bytes(name) for name in PRESET_NAMES}
    for name, data in presets.items():
        if name == LOCAL_REALM:
            if b"gateway_sha256" not in data or b"d2-gateway.exe" not in data:
                raise SystemExit("package_playtest: missing gateway integrity check")
        elif name.endswith("-Gateway.cmd"):
            profile = name.split("-")[1]
            target = f'"%~dp0LocalRealm.ps1" -RealmProfile {profile}'.encode()
            if target + b"\r\n" not in data or target + b" -Check\r\n" not in data:
                raise SystemExit(f"package_playtest: {name} must use LocalRealm.ps1 with the expected profile")
        elif b'call "%~dp0Play.cmd" ' not in data:
            raise SystemExit(f"package_playtest: {name} must call Play.cmd")
    return presets


def save_checksum(data: bytes) -> int:
    """The v96 rotate-and-add checksum from d2-save save_header, with bytes 12..16 cleared."""
    total = 0
    for i, byte in enumerate(data):
        total = (((total << 1) | (total >> 31)) + (0 if 12 <= i < 16 else byte)) & 0xffffffff
    return total


def _validate_save_name(name: str, seen: set[str], error: str) -> None:
    if not (2 <= len(name) <= 15 and re.fullmatch(r"[A-Za-z]+(?:[-_][A-Za-z]+)?", name)
            and name.upper() not in {"CON", "PRN", "AUX", "NUL"} and name.lower() not in seen):
        raise SystemExit(error + "invalid, repeated or mismatched character name")


def classic_save_entries(directory: Path) -> dict[str, bytes]:
    """Check the seven v96 roster headers and TCP/IP upload envelope for 1.14d-saves/."""
    if not directory.is_dir():
        raise SystemExit(f"package_playtest: missing classic saves directory {directory}")
    paths = sorted(p for p in directory.iterdir() if p.suffix.lower() == ".d2s")
    if len(paths) != 7:
        raise SystemExit(f"package_playtest: 1.14d-saves requires exactly seven .d2s files, found {len(paths)}")
    saves = {}
    classes, names = set(), set()
    for path in paths:
        error = f"package_playtest: {path.name}: "
        # offline_roster::character_row requires 765 bytes, d2_gs::open_game rejects uploads >= 0x2000.
        if path.is_symlink() or not path.is_file() or not 765 <= path.stat().st_size < 0x2000:
            raise SystemExit(error + "expected a regular save of 765..8191 bytes")
        data = path.read_bytes()
        magic, version, length, checksum = struct.unpack_from("<4I", data)
        if magic != 0xaa55aa55 or version != 96 or length != len(data):
            raise SystemExit(error + "invalid signature, version or length for a v96 save")
        if checksum != save_checksum(data):
            raise SystemExit(error + "save checksum mismatch")
        name = path.stem
        _validate_save_name(name, names, error)
        if data[20:36] != name.encode("ascii").ljust(16, b"\0"):
            raise SystemExit(error + "invalid, repeated or mismatched character name")
        status, class_id, level = data[36], data[40], data[43]
        if status & (0x20 | 0x08 | 0x04 | 0x01) != 0x20 or level != 99:
            raise SystemExit(error + "expected a living level-99 softcore expansion character")
        if class_id > 6 or class_id in classes:
            raise SystemExit(error + "expected one of each class 0 through 6")
        classes.add(class_id)
        names.add(name.lower())
        saves[f"{roster.CLASSIC_DIR}/{name}.d2s"] = data
    return saves


def d2r_save_entries(directory: Path) -> dict[str, bytes]:
    """Check the eight v105 native roster headers and D2R upload envelope for d2r-saves/."""
    if not directory.is_dir():
        raise SystemExit(f"package_playtest: missing D2R saves directory {directory}")
    paths = sorted(p for p in directory.iterdir() if p.suffix.lower() == ".d2s")
    if len(paths) != 8:
        raise SystemExit(f"package_playtest: d2r-saves requires exactly eight .d2s files, found {len(paths)}")
    saves = {}
    classes, names = set(), set()
    for path in paths:
        error = f"package_playtest: {path.name}: "
        # Native v105 head is 403+ bytes; d2_gs::open_game::D2R_UPLOAD_LIMIT is 1_048_576 bytes.
        if path.is_symlink() or not path.is_file() or not 765 <= path.stat().st_size < 1_048_576:
            raise SystemExit(error + "expected a regular v105 save of 765..1048575 bytes")
        data = path.read_bytes()
        magic, version, length, checksum = struct.unpack_from("<4I", data)
        if magic != 0xaa55aa55 or version != 105 or length != len(data):
            raise SystemExit(error + "invalid signature, version or length for a v105 save")
        if checksum != save_checksum(data):
            raise SystemExit(error + "save checksum mismatch")
        name = path.stem
        _validate_save_name(name, names, error)
        if data[299:395] != name.encode("ascii").ljust(96, b"\0"):
            raise SystemExit(error + "invalid, repeated or mismatched character name")
        status, class_id, level, game_version = data[20], data[24], data[27], data[248]
        if status & (0x08 | 0x04 | 0x01) != 0 or level != 99 or game_version != 3:
            raise SystemExit(error + "expected a living level-99 softcore Reign of the Warlock character")
        if class_id > 7 or class_id in classes:
            raise SystemExit(error + "expected one of each class 0 through 7")
        classes.add(class_id)
        names.add(name.lower())
        saves[f"{roster.D2R_DIR}/{name}.d2s"] = data
    return saves


def save_entries(directory: Path, d2r_directory: Path | None = None) -> dict[str, bytes]:
    """Check both the 7 v96 (1.14d-saves/) and 8 v105 (d2r-saves/) offline test saves."""
    if not directory.is_dir():
        raise SystemExit(f"package_playtest: missing --saves directory {directory}")
    if d2r_directory is None:
        classic_dir = directory / roster.CLASSIC_DIR
        d2r_dir = directory / roster.D2R_DIR
    else:
        classic_dir = directory
        d2r_dir = d2r_directory
    return classic_save_entries(classic_dir) | d2r_save_entries(d2r_dir)


SEMVER_NUMBER = r"(?:0|[1-9][0-9]*)"
SEMVER_IDS = r"[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*"
SEMVER = re.compile(
    rf"{SEMVER_NUMBER}\.{SEMVER_NUMBER}\.{SEMVER_NUMBER}"
    rf"(?:-(?P<prerelease>{SEMVER_IDS}))?(?:\+{SEMVER_IDS})?"
)


def zip_label(text: str) -> str:
    """Keep the supplied version or legacy playtest number verbatim in package metadata."""
    if re.fullmatch(r"[0-9]+[a-z]?", text):
        return text
    version = SEMVER.fullmatch(text)
    if version:
        # Numeric prerelease identifiers forbid leading zeroes. Build identifiers may have them.
        prerelease = (version["prerelease"] or "").split(".")
        if not any(re.fullmatch(r"0[0-9]+", part) for part in prerelease):
            return text
    raise argparse.ArgumentTypeError(
        f"expected unprefixed SemVer (1.2.3-rc.1+build.5) or a ZIP number (57, 57a), got {text!r}")


def zip_name(num: str, short: str) -> str:
    if "." in zip_label(num):
        return f"d2r-client-{num}-windows-x64.zip"
    return f"d2r-client-playtest-z{num}-{short}-win64.zip"


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod  # dataclasses look their module up
    spec.loader.exec_module(mod)
    return mod


LAYOUT = load("d2layout", HERE.parent / "tools/d2layout.py")
PL = load("package_licences", HERE / "package_licences.py")
TS = load("translator_source", HERE.parent / "tools/translator_source.py")
PS = load("package_server", HERE / "package_server.py")
inventory = load("release_inventory", HERE / "release_inventory.py")
privacy = load("release_privacy", HERE / "release_privacy.py")
roster = load("release_roster", HERE / "release_roster.py")


def translator_source_check(wt: Path, sources: dict[str, str]) -> dict | None:
    """translator-public-sync: whether the pinned public translator commit is the translator source of the
    packaged engine revision (tools/translator_source.py check). Recorded in BUILD.json; a divergence refuses the
    package."""
    pin = sources.get(PL.TRANSLATOR_REPO)
    engine_rev = sources.get("d2r-engine")
    if not pin or not engine_rev:
        return None
    problems = TS.check(wt / "d2r-engine", engine_rev, wt / PL.TRANSLATOR_REPO, pin)
    for line in problems:
        print(f"package_playtest: translator source: {line}")
    return {"public": pin, "engine": engine_rev, "diverged": problems}


def dxc_entries(tz: zipfile.ZipFile) -> dict[str, bytes]:
    """Accept Windows casing (including licenses/dxc/) and emit the gate's canonical paths."""
    wanted = {name.lower(): name for name in PL.dxc_pins()}
    sources = {}
    for info in tz.infolist():
        path = info.filename.lower()
        leaf = path.replace("\\", "/").rsplit("/", 1)[-1]
        if leaf == "dxil.dll" or leaf.startswith("windowssdk-sdk_"):
            raise SystemExit(f"package_playtest: obsolete DXC template entry {info.filename!r}")
        if path in wanted:
            if path in sources:
                raise SystemExit(f"package_playtest: duplicate DXC template entry {info.filename!r}")
            sources[path] = info
    out = {dest: tz.read(sources[path]) for path, dest in wanted.items() if path in sources}
    PL.verify_dxc(out)
    return out


def package_entries(tz: zipfile.ZipFile, new: dict[str, bytes], licences: dict[str, bytes]) -> list[tuple[str, bytes]]:
    """Only pinned DXC bytes come from the template. Never copy template paths or ZIP metadata."""
    dxc = dxc_entries(tz)
    if "licenses/DXC.txt" in licences:
        licences = licences | {"licenses/DXC.txt": PL.dxc_package_note(dxc)}
    allowed = REPLACED | {PLAY_CMD, IDS_CMD, IDS_SH, *PRESET_NAMES, *roster.archive_hashes()}
    for name in new:
        if name not in allowed:
            raise SystemExit(f"package_playtest: unexpected package entry {name!r}")
    for name in licences:
        if (not name.startswith(LICENCES) or "\\" in name or ":" in name
                or any(part in ("", ".", "..") for part in name.split("/"))
                or name.lower().endswith((".cmd", ".ps1", ".exe", ".dll", ".d2s"))):
            raise SystemExit(f"package_playtest: unexpected licence entry {name!r}")
    entries = [*new.items(), *dxc.items(), *sorted(licences.items())]
    if len({name.lower() for name, _ in entries}) != len(entries):
        raise SystemExit("package_playtest: duplicate package entries")
    return entries


def notice_links(sources: dict, server_sources: dict, read: Callable[[str], bytes]) -> dict:
    """Index the original notices and their repository-relative file links at the shipped revisions."""
    links = {}
    for paths, pins in ((inventory.CLIENT_FILES, sources), (inventory.SERVER_FILES, server_sources)):
        for path in sorted(paths):
            if not path.endswith("/NOTICE.md"):
                continue
            repo = path.split("/")[-2]
            base = f"{PL.OWNER}{repo}/blob/{pins[repo]}/"
            # GitHub renders the complete Markdown. Also expose simple inline file links directly.
            targets = {"NOTICE.md": base + "NOTICE.md"}
            for raw in re.findall(rb"\]\(([\w./-]+)\)", read(path)):
                target = raw.decode("ascii")
                if not {"", ".", ".."}.intersection(target.split("/")):
                    targets[target] = base + target
            links[path] = targets
    return links


def public_server_record(stage: Path, server: dict) -> dict:
    """Retain the server's verified revisions and digests without staging paths or extra metadata."""
    record = PS.build_record(stage, server)
    return {
        **{k: record[k] for k in ("exe", "revision", "sha256", "bytes", "stage_json_sha256", "licence_files")},
        "sources": {k: record["sources"][k] for k in (PS.SERVER_REPO, *PS.PINNED)},
        "built_utc": datetime.datetime.fromisoformat(record["built_utc"]).isoformat(),
    }


def gate_module():
    spec = importlib.util.spec_from_file_location("release_gate", HERE / "release_gate.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def sha(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


GATE = gate_module()
unique_fields = GATE.unique_fields
gateway = GATE.gateway
GATEWAY_EXE = gateway.EXE
GATEWAY_NOTICE = gateway.NOTICE
REPLACED = {"d2r-client.exe", "d2r-realm.exe", "dxbc-shader-translator.exe", PS.EXE, GATEWAY_EXE,
            GATEWAY_NOTICE, "d2r-realm.manifest", "BUILD.json"}


def gateway_metadata(rev: str, digest: str) -> dict[str, str]:
    gateway.validate(rev, digest)
    return {"gateway_rev": rev, "gateway_sha256": digest, "gateway_source": f"{PL.OWNER}d2-gateway/tree/{rev}",
            "gateway_license": inventory.PROJECT}


# The 64 MB main stack (build.rs links /STACK:67108864,4096, so the built client already has it). A client built before
# that change got it from `editbin /STACK:67108864` after the build; stack_edit_check still accepts such a pair.
STACK_RESERVE = GATE.CLIENT_STACK_RESERVE
pe_header_fields = GATE.pe_header_fields


def stack_edit_check(built: bytes, packaged: bytes) -> tuple[bool, str | dict]:
    """Whether `packaged` is `built` after `editbin /STACK:67108864` and nothing else:
    same length, the packaged stack reserve exactly 64 MB, the stack commit unchanged, and identical bytes once the
    CheckSum and SizeOfStackReserve fields of both are zeroed. Returns (True, record) or (False, reason)."""
    if len(built) != len(packaged):
        return False, f"length {len(built)} != {len(packaged)}"
    try:
        fb, fp = pe_header_fields(built), pe_header_fields(packaged)
    except ValueError as e:
        return False, f"PE header: {e}"
    if {k: v[:2] for k, v in fb.items()} != {k: v[:2] for k, v in fp.items()}:
        return False, "PE header layouts differ"
    if fp["stack_reserve"][2] != STACK_RESERVE:
        return False, f"packaged stack reserve {fp['stack_reserve'][2]:#x} is not {STACK_RESERVE:#x} (64 MB)"
    if fb["stack_commit"][2] != fp["stack_commit"][2]:
        return False, f"stack commit changed {fb['stack_commit'][2]:#x} -> {fp['stack_commit'][2]:#x}"
    nb, np_ = bytearray(built), bytearray(packaged)
    for key in ("checksum", "stack_reserve"):
        off, n, _ = fb[key]
        nb[off:off + n] = bytes(n)
        np_[off:off + n] = bytes(n)
    if nb != np_:
        first = next(i for i in range(len(nb)) if nb[i] != np_[i])
        return False, f"bytes differ outside CheckSum/SizeOfStackReserve (first at offset {first:#x})"
    return True, {
        "note": "stack reserve set to 64 MB after build (editbin /STACK:67108864); no other byte differs",
        "stage_sha256": sha(built),
        "packaged_sha256": sha(packaged),
        "stack_reserve": [fb["stack_reserve"][2], fp["stack_reserve"][2]],
        "stack_commit": fp["stack_commit"][2],
        "checksum": [fb["checksum"][2], fp["checksum"][2]],
    }


def check_stage_paths(base: Path, manifest: str, allowed: frozenset[str], *other: str) -> tuple[dict, str]:
    """Constrain both disk and manifest paths before the stage loader opens any listed file."""
    metadata = {manifest, *other}
    found = inventory.scan(base.absolute(), metadata | allowed)
    if not metadata <= found:
        raise ValueError("Missing stage metadata")
    snapshot = (base / manifest).read_bytes()
    record = json.loads(snapshot.decode("utf-8"), object_pairs_hook=unique_fields)
    files = record.get("files") if isinstance(record, dict) else None
    if not isinstance(files, dict) or files.keys() != found - metadata:
        raise ValueError("Wrong licence file list")
    return record, sha(snapshot)


def check_licence_record(root: Path, stage: dict, sources: dict) -> None:
    if stage.keys() != {"schema", "revisions", "dirty", "programs", "files"} or stage["dirty"] != []:
        raise ValueError("Unexpected licence fields or dirty tree")
    # The collector records only linked forks. The layout also has unlinked pins and casc-reader-rs.
    required = {*PL.OWN_REPOS, PL.TRANSLATOR_REPO}
    revisions = stage["revisions"]
    if (not isinstance(revisions, dict) or not required <= revisions.keys()
            or not revisions.keys() <= required | {k for k in sources if k.startswith("fork/")}
            or any(k not in sources or value != sources[k] for k, value in revisions.items())):
        raise ValueError("Unexpected licence revisions")
    programs = stage["programs"]
    expected = PL.programs_for(PL.Tree(root))
    if not isinstance(programs, dict) or programs.keys() != {prog.exe for prog in expected}:
        raise ValueError("Unexpected licence programs")
    for prog in expected:
        entry = programs[prog.exe]
        # stage_problems checks the digest separately to allow the verified legacy stack edit.
        if (not isinstance(entry, dict) or entry.keys() != {"workspace", "package", "features", "crates", "sha256"}
                or entry["workspace"] != prog.workspace or entry["package"] != prog.package
                or entry["features"] != list(prog.features) or type(entry["crates"]) is not int or entry["crates"] <= 0
                or not isinstance(entry["sha256"], str) or not re.fullmatch("[0-9a-f]{64}", entry["sha256"])):
            raise ValueError("Wrong program metadata")


def check_server_record(base: Path, record: dict) -> None:
    if record.keys() != {"schema", "revision", "built_utc", "exe", "sources", "crates", "files"}:
        raise ValueError("Unexpected server fields")
    sources, exe = record["sources"], record["exe"]
    if (not isinstance(sources, dict) or sources.keys() != {PS.SERVER_REPO, *PS.PINNED}
            or any(not isinstance(value, str) or not re.fullmatch("[0-9a-f]{40}", value) for value in sources.values())
            or record["revision"] != sources[PS.SERVER_REPO]):
        raise ValueError("Wrong server sources")
    if (not isinstance(exe, dict) or exe.keys() != {"name", "bytes", "sha256", "release_copy"}
            or exe["name"] != PS.EXE or type(exe["bytes"]) is not int):
        raise ValueError("Wrong server executable metadata")
    built = record["built_utc"]
    if not isinstance(built, str) or not re.fullmatch(
            r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:Z|\+00:00)", built):
        raise ValueError("Expected a UTC server build timestamp")
    datetime.datetime.fromisoformat(built)
    if (base / PS.REVISION).read_bytes() != f"{record['revision']} {built}\n".encode("ascii"):
        raise ValueError("Server revision or build timestamp differs")


class VerdictError(ValueError):
    """Report only fixed validation reasons and field names from our own schema."""


def verdict_reason(error: OSError | ValueError) -> str:
    if isinstance(error, OSError):
        # Do not echo filenames, OS message arguments or local retry paths.
        reason = type(error).__name__
        if error.errno is not None:
            reason += f" [Errno {error.errno}] {os.strerror(error.errno)}"
        if getattr(error, "winerror", None) is not None:
            reason += f" [WinError {error.winerror}]"
        return reason
    if isinstance(error, VerdictError):
        return str(error)
    if isinstance(error, UnicodeDecodeError):
        return f"invalid UTF-8 at byte {error.start}"
    if isinstance(error, json.JSONDecodeError):
        return f"invalid JSON at line {error.lineno}, column {error.colno}"
    if error.args == ("duplicate JSON field",):
        return "duplicate JSON field"
    return f"invalid verdict field ({type(error).__name__})"


def verify_gate(path: Path, sources: dict, server: dict, server_digest: str, entries: dict[str, bytes],
                gateway_rev: str) -> bytes:
    """Check one snapshot against the actual package inputs. Never combine fields from successive runs."""
    snapshot = path.read_bytes()
    try:
        v = json.loads(snapshot.decode("utf-8"), object_pairs_hook=unique_fields)
    except RecursionError:
        raise VerdictError("JSON nesting too deep") from None
    if not isinstance(v, dict):
        raise VerdictError("invalid verdict")
    expected = {
        "schema": GATE.SCHEMA, "commit": sources["d2r-client"], "result": "pass", "legs": "sfab",
        "sources": sources, "revisions": {k: val for k, val in sources.items() if not k.startswith("fork/")},
        "client_sha256": sha(entries["d2r-client.exe"]), "realm_sha256": sha(entries["d2r-realm.exe"]),
        "translator_sha256": sha(entries["dxbc-shader-translator.exe"]), "dxcompiler_sha256": sha(entries["dxcompiler.dll"]),
        "gateway_rev": gateway_rev, "gateway_sha256": sha(entries[GATEWAY_EXE]),
        "hard_failures": [], "coverage_failures": [], "rule_counts": {}, "legs_started": ["a", "b"],
    }
    wrong = [key for key, value in expected.items() if v.get(key) != value]
    if v.get("dirty_tree") is not False:
        wrong.append("dirty_tree")
    if v.get("route_started") is not True:
        wrong.append("route_started")
    if wrong:
        raise VerdictError("incomplete, dirty, failed or mismatched verdict: " + ", ".join(wrong))
    # cmd_run accepts the GPU cap (75) and 0. On success its aggregate is the first GPU exit (f).
    codes = v.get("leg_exit_codes")
    if (not isinstance(codes, dict) or set(codes) != set("sfab")
            or any(type(rc) is not int or rc not in (0, 75) for rc in codes.values())
            or codes["s"] != 0 or type(v.get("exit_code")) is not int or v["exit_code"] != codes["f"]):
        raise VerdictError("inconsistent leg exit codes")
    front = v.get("frontend")
    if (not isinstance(front, dict) or front.get("run") is not True
            or type(front.get("shadow")) is not int or front["shadow"] <= 0
            or not isinstance(front.get("milestones"), dict)
            or any(type(front["milestones"].get(key)) is not int or front["milestones"][key] < 1
                   for key, _ in GATE.FRONTEND_MILESTONES)):
        raise VerdictError("incomplete front-end leg")
    coverage = v.get("coverage")
    if (not isinstance(coverage, dict) or coverage.keys() != GATE.SCENARIOS.keys()
            or any(not isinstance(sc, dict) or sc.get("reached") is not True or sc.get("missing") != []
                   for sc in coverage.values())):
        raise VerdictError("incomplete all-act coverage")
    s = v.get("server")
    if (not isinstance(s, dict) or s.get("leg") != "s" or s.get("result") != "pass"
            or s.get("revision") != server["revision"] or s.get("sources") != server["sources"]
            or s.get("built_utc") != server["built_utc"] or s.get("stage_json_sha256") != server_digest
            or s.get("sha256") != sha(entries[PS.EXE]) or s.get("bytes") != len(entries[PS.EXE])):
        raise VerdictError("failed or mismatched server leg")
    for run in (s, s.get("warm")):
        if (not isinstance(run, dict) or run.get("failure", True) is not None or run.get("killed") is not False
                or type(run.get("exit_code")) is not int or run["exit_code"] != 0):
            raise VerdictError("incomplete or failed server shutdown")
    warm = s["warm"]
    if type(warm.get("protocol")) is not int or warm["protocol"] != GATE.CONTROL_PROTOCOL:
        raise VerdictError("invalid warm server protocol")
    if warm.get("bye") is not True:
        raise VerdictError("missing warm server bye")
    return snapshot


def check_launchers(work: Path, rev: str, source_lines: list[str], gateway_rev: str) -> None:
    """Check integrity only. Both private presets must stop before starting services or connecting."""
    required = [f"Client revision {rev}", f"Server {PS.EXE} SHA-256 verified.",
                "Packaged client SHA-256 verified. No realm connection made.",
                *("Source " + line.removeprefix("source ") for line in source_lines)]
    for name in (PLAY_CMD, "Play-1.14d-Gateway.cmd", "Play-3.4-Gateway.cmd"):
        result = subprocess.run(["cmd", "/d", "/c", ".\\" + name, "--check"], cwd=work, capture_output=True, text=True)
        if result.returncode:
            raise ValueError(f"{name} --check exited {result.returncode}")
        lines = result.stdout.splitlines()
        if any(line not in lines for line in required):
            raise ValueError(f"{name} --check did not confirm the packaged revision, sources and hashes")
        if name != PLAY_CMD and f"Gateway {gateway_rev} SHA-256 verified." not in lines:
            raise ValueError(f"{name} --check did not confirm the packaged gateway")


def check_realm_capabilities(work: Path, entries: dict[str, bytes]) -> None:
    """Require the locked 3.4 helper's --help proof for the exact gated pair."""
    powershell = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    result = subprocess.run(
        [str(powershell), "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
         "-File", str(work / LOCAL_REALM), "-RealmProfile", "3.4", "-Check", "-PackageCapabilities"],
        cwd=work, stdin=subprocess.DEVNULL, capture_output=True, timeout=90)
    proof = f"3.4 realm CLI verified: {sha(entries[GATEWAY_EXE])} {sha(entries[PS.EXE])}".encode("ascii")
    if result.returncode or result.stdout.splitlines().count(proof) != 1:
        raise ValueError("Missing 3.4 realm CLI proof. Check the packaged gateway and server --help contracts.")


def check_archive(archive: Path, entries: dict[str, bytes], work: Path, rev: str, source_lines: list[str],
                  gateway_rev: str) -> str:
    """CRC, exact inventory and bytes, then offline launcher and 3.4 CLI proofs."""
    digest = GATE.sha256(archive)
    with zipfile.ZipFile(archive) as z:
        if z.namelist() != list(entries) or z.comment or any(i.extra or i.comment for i in z.infolist()):
            raise ValueError("unexpected ZIP contents or metadata")
        for name in entries:
            if name.lower().endswith((".casc", ".mpq", ".pack", ".d12", ".png", ".dds", ".model", ".texture")):
                raise ValueError(f"forbidden ZIP member {name!r}")
        bad = z.testzip()
        if bad is not None:
            raise ValueError(f"CRC failure for {bad!r}")
        roster.verify_archive(z)
        z.extractall(work)
    for name, data in entries.items():
        if (work / name).read_bytes() != data:
            raise ValueError(f"packaged bytes differ for {name!r}")
    check_launchers(work, rev, source_lines, gateway_rev)
    check_realm_capabilities(work, entries)
    return digest


class RecoveryRequired(Exception):
    """A second filesystem failure prevented rollback. Keep the private backups."""


def promote(archive: Path, out: Path) -> None:
    """Single writer. Hide old metadata first, publish new metadata last. Reverse moves on failure."""
    out.mkdir(parents=True, exist_ok=True)
    if out.stat().st_dev != archive.stat().st_dev:
        raise ValueError("set TEMP/TMPDIR to a private directory on the output volume")
    sidecar = archive.with_suffix(".json")
    moves = []
    for path in (sidecar, archive):
        old = out / path.name
        if old.is_symlink() or (old.exists() and not old.is_file()):
            raise ValueError(f"invalid destination {old}")
        if old.exists():
            moves.append((old, path.with_name("previous-" + path.name)))
    moves.extend((path, out / path.name) for path in (archive, sidecar))
    attempted = []
    try:
        for src, dst in moves:
            attempted.append((src, dst))
            src.replace(dst)
    except BaseException:
        try:
            for src, dst in reversed(attempted):
                # A rename may have completed just before an interrupt.
                if not src.exists():
                    dst.replace(src)
        except BaseException as e:
            raise RecoveryRequired(f"rollback failed; recover previous files from {archive.parent}") from e
        raise


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("zip_number", type=zip_label, help="unprefixed SemVer (1.2.3-rc.1+build.5) or legacy ZIP number (57, 57a)")
    ap.add_argument("template", type=Path)
    ap.add_argument("purpose", help="local release description, printed only")
    ap.add_argument("--saves", type=Path, required=True, metavar="DIR",
                    help="directory containing 1.14d-saves/ (7 v96) and d2r-saves/ (8 v105), or 1.14d saves when --d2r-saves is also passed")
    ap.add_argument("--d2r-saves", type=Path, default=None, metavar="DIR",
                    help="optional separate directory containing the eight reviewed v105 saves for d2r-saves/")
    ap.add_argument("--worktree", type=Path, default=LAYOUT.layout_root(), help="layout root (default %(default)s)")
    ap.add_argument("--target-dir", type=Path, default=None, help="cargo target dir with x86_64-pc-windows-msvc/release "
                    "(default: the target_dir setting)")
    ap.add_argument("--out", type=Path, default=None, help="output folder (default: the playtest_share setting)")
    ap.add_argument("--gate-root", type=Path, default=None, help="release-gate verdicts (default: the release_gate_dir setting)")
    ap.add_argument("--branch", default=None, help="integration branch for local diagnostics (default: d2r-client's branch)")
    ap.add_argument("--licences", type=Path, default=None, help="licence stage of this build (default: <target-dir>/../licence-stage)")
    ap.add_argument("--built-client", type=Path, default=None,
                    help="the client exe as built (the licence stage's d2r-client.exe), when the packaged client is it "
                         "after editbin /STACK:67108864 (builds from before build.rs linked 64 MB); only that stack edit is accepted")
    ap.add_argument("--server-stage", type=Path, default=None,
                    help="d2-server stage (package_server.py fetch; default: <target-dir>/../d2-server-stage)")
    ap.add_argument("--server-rev", default=None, help="require this d2-server revision (default: the stage's, the latest build)")
    ap.add_argument("--companions", type=Path, help="gateway directory (default: <target-dir>/../runtime)")
    ap.add_argument("--gateway-rev", required=True, help="full pinned d2-gateway revision")
    ap.add_argument("--gateway-sha256", required=True, help="expected d2-gateway.exe SHA-256")
    ap.add_argument("--ci-checked-sha256", action="store_true", help=argparse.SUPPRESS)
    a = ap.parse_args()
    if a.ci_checked_sha256:
        # The hosted wrapper captures stdout directly. Keep all diagnostics in its private stderr log.
        receipt = sys.stdout
        with contextlib.redirect_stdout(sys.stderr):
            return _package(a, receipt)
    return _package(a)


def _package(a: argparse.Namespace, receipt: TextIO | None = None) -> int:
    try:
        saves = save_entries(a.saves, a.d2r_saves)
        save_hashes = roster.verified_hashes(a.saves, saves, a.d2r_saves)
        for save_path, save_data in saves.items():
            privacy.check_binary(save_path, save_data)
    except (OSError, SystemExit, ValueError, privacy.PrivacyError):
        print("package_playtest: refused: invalid or unreviewed release roster", file=sys.stderr)
        return 2
    wt = a.worktree
    a.target_dir = a.target_dir or LAYOUT.path("target_dir", wt)
    a.out = a.out or LAYOUT.path("playtest_share", wt)
    gate_root = a.gate_root or LAYOUT.path("release_gate_dir", wt)
    rel = a.target_dir / "x86_64-pc-windows-msvc/release"
    if not LAYOUT.is_repo(wt / "d2r-client"):
        print(f"package_playtest: {wt} is not a layout root (no d2r-client checkout)")
        return 2
    src = LAYOUT.sources("d2r-client", wt)
    rev = src["repos"]["d2r-client"]["head"]
    if src["problems"]:
        print("package_playtest: the layout does not describe one release:\n  " + "\n  ".join(src["problems"]))
        return 2
    sources = LAYOUT.flat(src)
    a.branch = a.branch or LAYOUT.git(wt / "d2r-client", "rev-parse", "--abbrev-ref", "HEAD")
    print(f"package_playtest: {a.branch} - {a.purpose}")
    print("package_playtest: sources " + ", ".join(f"{k} {v[:12]}" for k, v in sources.items()))
    # An external build records its revisions next to the target dir (build.json): the binaries must be that build.
    build_json = a.target_dir.parent / "build.json"
    if build_json.is_file():
        try:
            vps_build = json.loads(build_json.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
            gateway.check_build(vps_build, a.gateway_rev, a.gateway_sha256)
        except (OSError, ValueError):
            print("package_playtest: refused: invalid build record or mismatched gateway", file=sys.stderr)
            return 2
        built = vps_build["revisions"]
        wrong = {k: (built.get(k), v) for k, v in sources.items() if not k.startswith("fork/") and built.get(k) != v}
        if wrong:
            print(f"package_playtest: {build_json} was built from other revisions: "
                  + ", ".join(f"{k} built {str(b)[:12]} != layout {v[:12]}" for k, (b, v) in wrong.items()))
            return 2
        print(f"package_playtest: binaries from VPS job {vps_build.get('job')} (revisions match the layout)")
    companions = a.companions or a.target_dir.parent / "runtime"
    try:
        gateway_files = gateway.load(companions, a.gateway_rev, a.gateway_sha256, client=wt / "d2r-client")
        gateway_record = gateway_metadata(a.gateway_rev, a.gateway_sha256)
    except ValueError as exc:
        print(f"package_playtest: refused: {exc}", file=sys.stderr)
        return 2
    client = (rel / "d2r-client.exe").read_bytes()
    realm = (rel / "d2r-realm.exe").read_bytes()
    if not (rel / "dxbc-shader-translator.exe").is_file():
        print(f"package_playtest: {rel / 'dxbc-shader-translator.exe'} missing (the gate build includes the translator)")
        return 2
    translator = (rel / "dxbc-shader-translator.exe").read_bytes()
    translator_check = translator_source_check(wt, sources)
    if not translator_check:
        print("package_playtest: refused: missing engine or public translator revision")
        return 2
    if translator_check["diverged"]:
        print(f"package_playtest: refused: {PL.TRANSLATOR_REPO} {translator_check['public'][:12]} is not the translator "
              f"source of engine {translator_check['engine'][:12]} (export, audit and push the public repository, "
              "then pin it: tools/translator_source.py)")
        return 2
    # The licence stage of this build: same revisions, clean tree, the same three binaries.
    stage_dir = a.licences or a.target_dir.parent / "licence-stage"
    server_stage = a.server_stage or a.target_dir.parent / "d2-server-stage"
    try:
        client_record, client_digest = check_stage_paths(stage_dir, PL.STAGE_JSON, inventory.CLIENT_FILES)
        server_record, server_digest = check_stage_paths(server_stage, PS.STAGE_JSON, inventory.SERVER_FILES,
                                                         PS.EXE, PS.REVISION)
        check_licence_record(wt, client_record, sources)
        check_server_record(server_stage, server_record)
        stage, client_licences = PL.load_stage(stage_dir)
        if stage != client_record:
            raise ValueError("Licence stage changed")
    except (OSError, ValueError, SystemExit):
        print("package_playtest: refused: invalid licence stage or server inventory", file=sys.stderr)
        return 2
    bins = {"d2r-client.exe": sha(client), "d2r-realm.exe": sha(realm), "dxbc-shader-translator.exe": sha(translator)}
    wrong = PL.stage_problems(stage, sources, bins)
    stack_edit = None
    staged_client = ((stage.get("programs") or {}).get("d2r-client.exe") or {}).get("sha256")
    if wrong and a.built_client and staged_client and staged_client != bins["d2r-client.exe"]:
        # The stage describes the client as built; the packaged one may be it after editbin /STACK:67108864.
        rest = PL.stage_problems(stage, sources, dict(bins, **{"d2r-client.exe": staged_client}))
        built = a.built_client.read_bytes()
        if not rest and sha(built) == staged_client:
            ok_edit, info = stack_edit_check(built, client)
            if ok_edit:
                stack_edit, wrong = info, []
                print(f"package_playtest: d2r-client.exe is the staged build {staged_client} with the stack reserve "
                      f"set to 64 MB after build -> {bins['d2r-client.exe']}")
            else:
                print(f"package_playtest: d2r-client.exe is not the staged build plus the 64 MB stack edit: {info}")
        elif sha(built) != staged_client:
            print(f"package_playtest: --built-client {a.built_client} sha256 {sha(built)} != staged {staged_client}")
    if wrong:
        print(f"package_playtest: the licence stage {stage_dir} does not describe this build:\n  " + "\n  ".join(wrong))
        return 2
    stack = GATE.client_stack_problem(client)
    if stack:
        print(f"package_playtest: d2r-client.exe: {stack}")
        return 2
    print(f"package_playtest: client licence stage ({len(client_licences)} files)")
    # The game server of the TCP/IP game, from the server root's release build.
    try:
        server, server_exe, server_licences = PS.load_stage(server_stage, a.server_rev)
        if server != server_record:
            raise ValueError("Server stage changed")
        # BUILD.json normalizes UTC offsets. Leg s records the original timestamp and hashes the raw manifest.
        public_server = public_server_record(server_stage, server)
        if public_server["stage_json_sha256"] != server_digest:
            raise ValueError("Server stage changed")
    except SystemExit as e:
        print(f"package_playtest: refused: {e}")
        return 2
    except (OSError, ValueError):
        print("package_playtest: refused: invalid or changed server stage", file=sys.stderr)
        return 2
    if client_licences.keys() & server_licences.keys():
        print("package_playtest: refused: server licence files collide with the client stage")
        return 2
    # The link index reads every reviewed notice, even if a stage omitted it from its manifest.
    if client_licences.keys() != inventory.CLIENT_FILES or server_licences.keys() != inventory.SERVER_FILES:
        print("package_playtest: refused: incomplete or unexpected licence inventory", file=sys.stderr)
        return 2
    licences = client_licences | server_licences
    print(f"package_playtest: d2-server {server['revision'][:12]} built {server['built_utc']} sha256 "
          f"{server['exe']['sha256'][:16]} ({len(server_licences)} licence files)")
    gate_record = {"status": "pass"}
    num = a.zip_number
    short = rev[:9]
    try:
        play = launcher_bytes(PLAY_CMD)
        ids = launcher_bytes(IDS_CMD)
        ids_sh = launcher_bytes(IDS_SH)
        presets = realm_presets()
        for name, data in {PLAY_CMD: play, IDS_CMD: ids, IDS_SH: ids_sh, **presets}.items():
            if gateway.regular(launcher_path(name, wt / "d2r-client")) != data:
                raise ValueError("Launcher differs from the selected worktree")
            privacy.check_binary(name, data)
    except (OSError, ValueError, SystemExit):
        print("package_playtest: refused: invalid launcher input", file=sys.stderr)
        return 2
    server_lines = PS.manifest_lines(server)
    gateway_line = f"source d2-gateway {a.gateway_rev}"
    manifest = "".join(f"{line}\n" for line in [f"revision {rev}", f"client-sha256 {sha(client)}", *LAYOUT.manifest_lines(src),
                                               *server_lines, gateway_line]).encode()
    build = {
        "client_tree": rev,
        "client_sha256": sha(client),
        "launcher_revision": short,
        "launcher_sha256": sha(realm),
        "play_cmd_sha256": sha(play),
        "save_sha256": save_hashes,
        "checked_window": True,
        "built_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "translator_sha256": sha(translator),
        "translator_source_check": translator_check,
        "zip_number": num,
        "release_gate": gate_record,
        "sources": sources,
        "source_pins": {k: e["pin"] for k, e in src["repos"].items() if e.get("pin")},
        "realm_presets": {k: sha(v) for k, v in presets.items()},
        "d2_server": public_server,
        **gateway_record,
        "notice_links": notice_links(sources, public_server["sources"], licences.__getitem__),
        "licences": {"stage_json_sha256": client_digest,
                     "files": len(licences)},
    }
    if stack_edit:
        build["client_stack_edit"] = stack_edit
    new = {
        "d2r-client.exe": client,
        "d2r-realm.exe": realm,
        "dxbc-shader-translator.exe": translator,
        PS.EXE: server_exe,
        "d2r-realm.manifest": manifest,
        "BUILD.json": (json.dumps(build, indent=2) + "\n").encode(),
        PLAY_CMD: play,
        IDS_CMD: ids,
        IDS_SH: ids_sh,
    } | gateway_files | presets | dict(sorted(saves.items()))
    name = zip_name(num, short)
    with zipfile.ZipFile(a.template) as tz:
        entries = dict(package_entries(tz, new, licences))
    # Check both verified inputs and the actual selection before creating even a private ZIP.
    expected = (REPLACED | {PLAY_CMD, IDS_CMD, IDS_SH, *PRESET_NAMES, *roster.archive_hashes()} | PL.dxc_pins().keys()
                | inventory.CLIENT_FILES | inventory.SERVER_FILES)
    if entries.keys() != expected:
        print("package_playtest: refused: unexpected or missing package files", file=sys.stderr)
        return 1
    if any(entries.get(k) != data for k, data in new.items()):
        print("package_playtest: missing or changed package input")
        return 1
    try:
        for exe in (*bins, PS.EXE, GATEWAY_EXE):
            privacy.check_binary(exe, entries[exe])
        inventory.verify_licences(wt, PL, PS, stage, client_licences, server, server_licences)
    except (privacy.PrivacyError, inventory.InventoryError) as e:
        print(f"package_playtest: refused: {e}", file=sys.stderr)
        return 2
    if any(entries.get(k) != data for k, data in licences.items()):
        print("package_playtest: refused: changed package licence", file=sys.stderr)
        return 2
    verdict = gate_root / rev / "verdict.json"
    try:
        snapshot = verify_gate(verdict, sources, server, server_digest, entries, a.gateway_rev)
    except (OSError, ValueError) as e:
        print(f"package_playtest: REFUSED: {verdict.name}: {verdict_reason(e)}")
        print("  Retry with python -I scripts/release_gate.py run using the same --worktree, --target-dir, "
              "--server-stage, --companions, --gateway-rev and --gateway-sha256 values")
        return 3

    base = Path(tempfile.gettempdir()).resolve()
    if any(base.is_relative_to(path.resolve()) for path in
           (a.out, LAYOUT.path("scratch_root", wt), LAYOUT.path("playtest_share", wt))):
        print("package_playtest: set TEMP/TMPDIR outside the share")
        return 1
    stage = Path(tempfile.mkdtemp(prefix="playtest-", dir=base))
    keep = False
    try:
        archive = stage / name
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for member, data in entries.items():
                z.writestr(member, data)
        digest = check_archive(archive, entries, stage / "check", rev,
                               [*LAYOUT.manifest_lines(src), *server_lines[1:], gateway_line], a.gateway_rev)
        meta = {
            "revision": rev,
            "archive": name,
            "bytes": archive.stat().st_size,
            "sha256": digest,
            "file_count": len(entries),
            "client_sha256": build["client_sha256"],
            "launcher_check_exit": 0,
            "save_sha256": build["save_sha256"],
            "launcher_unreported_sources": [],
            "archive_build_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "zip_number": num,
            "release_gate": gate_record,
            "sources": sources,
            "licences": build["licences"],
            "client_stack_edit": stack_edit,
            "d2_server": build["d2_server"],
            **gateway_record,
            "binaries": {k: [len(entries[k]), sha(entries[k])] for k in (*bins, PS.EXE, GATEWAY_EXE)},
        }
        sidecar = archive.with_suffix(".json")
        payload = (json.dumps(meta, indent=2) + "\n").encode()
        sidecar.write_bytes(payload)
        print(payload.decode(), end="")
        try:
            current_verdict = verdict.read_bytes()
        except OSError as e:
            print(f"package_playtest: final reread of {verdict.name}: {verdict_reason(e)}", file=sys.stderr)
            return 1
        if current_verdict != snapshot:
            raise ValueError("gate verdict changed during packaging")
        if sidecar.read_bytes() != payload or GATE.sha256(archive) != digest:
            raise ValueError("archive or sidecar differs from checked metadata")
        promote(archive, a.out)
    except RecoveryRequired as e:
        keep = True
        print(f"package_playtest: {e}", file=sys.stderr)
        return 1
    except (OSError, ValueError, zipfile.BadZipFile, subprocess.SubprocessError) as e:
        print(f"package_playtest: {e}", file=sys.stderr)
        return 1
    finally:
        if not keep:
            shutil.rmtree(stage, ignore_errors=True)
    if receipt is not None:
        # Report the original check_archive digest, never a reread of the promoted pair.
        print(digest, file=receipt, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
