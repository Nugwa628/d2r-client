"""Release gate: one batched headless GPU launch of the connected client on a fixed route, a hard verdict per commit.

    python -I scripts/release_gate.py run      --gateway-rev SHA --gateway-sha256 HEX [--worktree DIR] [--target-dir DIR] [--out-root DIR] [--skip-build] ...
    python -I scripts/release_gate.py analyze  --log FILE [--frontend] [--frames DIR] [--out FILE]
    python -I scripts/release_gate.py check    --commit SHA [--client-sha256 HEX] [--dxcompiler-sha256 HEX] [--server-sha256 HEX [--server-rev SHA]] [--out-root DIR]
    python -I scripts/release_gate.py server   [--server-stage DIR] [--server-data-dir GAME] [--out DIR]   (leg s alone)
    python -I scripts/release_gate.py route    [--out FILE]

`run` (the gate):
  1. The worktree must be clean (tracked files) and its HEAD is the commit the verdict is keyed by.
  2. Release build of d2r-client (world) and d2r-realm into --target-dir (cargo is a no-op when up to date,
     so the staged binary is the build of exactly this tree). `--skip-build` only checks the binaries exist.
  3. Stages the binaries with the launcher companions, prepares the cast cache cold (CPU), then one batched route
     of the real connected client against the local realm through `gpu_run.py` (the only GPU path), driven by
     the `steps` move script (`d2r-client/src/move_script.rs`) on the route of `build_route()`. One
     gpu_run launch is capped at 480 s, so the route runs as two legs, each its own client session in its own
     launch (leg a: Acts I and IV; leg b: Acts V, II, III), analyzed as one log:
     waypoint travel through every act's heavy area, 30 s walking in each act town with stops, Character /
     Inventory / Skill panels while moving, the Rogue Encampment stash, an item drop (picked up again),
     the minimap, Blood Moor cottage entry and the hero behind and in front of a cottage,
     the Pandemonium Fortress gargoyle depth spot, Malah's roofed house in and out, a Lut Gholein house,
     outdoor containers in the Frigid Highlands and Worldstone Keep 2, the Chaos Sanctuary.
     Before them, leg f (frontend): the packaged client through the realm front end with Shadow Quality 3
     (realm login, Character Select, Game 1 and back to Character Select, the realm loop driver), on its own cold
     caches; legs a and b join directly and never draw Character Select.
     First of all, leg s (tcpip-gate-leg-s; no GPU, no gpu_run, no GPU lock): the d2-server.exe of the server
     stage (`--server-stage`, default `<target-dir>/../d2-server-stage`, the packager's default; package_server.py
     fetch) is staged next to the client and started as `serve-tcpip -ip 127.0.0.1:0 --data-dir <installed game>
     [--data d2r] --exit-on-input-end`; the leg waits for `listening on 127.0.0.1:<port>` (120 s), closes stdin (the
     orderly stop) and needs exit 0. Then the warm server the client keeps (tcpip-warm-server): `serve-control`
     protocol 1, `ready`, host / `listening` / stop-host / `host-ended`, a second host, `shutdown` with the game
     running (`host-ended`, `bye`, exit 0). The verdict's `server` record holds its SHA-256, revisions and both runs
     (`warm`); a failure is the hard rule `server-smoke`, a gate run without leg s fails coverage. `run --legs s` or
     `server` run it alone.
  4. `analyze` on the log: HARD FAIL rules (module constant RULES) plus route coverage, and the GPU
     assertions of `scripts/regression_registry.json`. Writes `verdict.json` (keyed by the exact commit and the
     client SHA-256), including the staged dxcompiler.dll SHA-256, and contact sheets of the route's shots.

Verdicts live in `<out-root>/<commit>/verdict.json` (the latest run of that commit) and its `run-<utc>/` folder.
The gateway is staged from --companions (default <target-dir>/../runtime). Its pinned source revision,
reviewed notice and binary hash are checked before and after the run. The gate does not start a private realm.
`--out-root` defaults to the private `release_gate_dir` setting. For a custom root, pass the same directory to
packaging as `--gate-root`.
`check` exits 0 only for a passing verdict of that exact commit (and client SHA-256, and with
`--server-sha256` a passing leg s on exactly that d2-server.exe). `--dxcompiler-sha256` requires the exact compiler.
Use `--gateway-rev` and `--gateway-sha256` together to compare the gateway inputs with the verdict.

Before the build, `run` also applies the native dependency guard (scripts/native_deps_guard.py, deps 1209):
a tree that brings back libzstd, `zstandard`, a C-compiling build script, `cc`/`cmake` build-dependencies of
our crates, the C++ BitKnit wrapper or a `blake3` package (BLAKE3 not used at all; registry blake3 still rejected)
fails without a launch. The Bevy guard
(scripts/bevy_guard.py, nobevy 1209) runs in the same hook: a `bevy`/`bevy_*` crate in a manifest or
lockfile, a Bevy patched crate or a `bevy::` path fails the same way.

Exit codes: 0 pass, 1 fail (hard failure, incomplete coverage or a native dependency violation), 2 usage /
environment error.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import importlib.util
import ipaddress
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

CLIENT = Path(__file__).resolve().parents[1]


def _load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


# Paths come from the layout settings (tools/d2layout.py: environment > <layout root>/d2.settings.json > default).
# The GPU runner (the gpu_run setting, D2R_GPU_RUN_PY) is a host program outside this repository: it serializes GPU
# work host-wide and runs `<runner> <job> --cap <seconds> --stop-env -- <command...>`.
LAYOUT = _load("d2layout", CLIENT / "tools/d2layout.py")
GPU_RUN = LAYOUT.path("gpu_run")
# Sibling layout: the gate builds and checks the layout root holding d2r-client (this repository) and the siblings
# it pins (d2r-engine; d2-proto once used). A verdict names the d2r-client commit and records every source revision.
DEFAULT_OUT = LAYOUT.path("release_gate_dir")
DEFAULT_WT = LAYOUT.layout_root()
DEFAULT_TARGET = LAYOUT.path("target_dir")
# Launcher companions (Play.cmd, DXC runtime) of an accepted package; the binaries come from the build.
DEFAULT_COMPANIONS = LAYOUT.path("companions")
PLAY_CMD = "Play.cmd"
gateway = _load("release_gateway", CLIENT / "scripts/release_gateway.py")
REALM_ACCOUNTS = _load("realm_accounts", CLIENT / "scripts/realm_accounts.py")


def companion_play_cmd(comp: Path) -> Path:
    launcher = comp / PLAY_CMD
    if not launcher.is_file():
        raise FileNotFoundError(f"{comp} holds no {PLAY_CMD}")
    return launcher


def realm_host(host: str) -> str:
    """Only plain ASCII host names or IPv4 can pass through cmd.exe CALL. Dropped Asgard hosts are refused."""
    if REALM_ACCOUNTS.is_dropped_realm_host(host):
        raise argparse.ArgumentTypeError("Asgard realm is dropped; use MadWars or a local realm")
    if re.fullmatch(r"[0-9.]+", host):
        try:
            return str(ipaddress.IPv4Address(host))
        except ValueError:
            raise argparse.ArgumentTypeError("expected an IPv4 address") from None
    name = host.removesuffix(".")
    if len(name) > 253 or not all(re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?", label)
                                  for label in name.split(".")):
        raise argparse.ArgumentTypeError("expected a DNS host name or IPv4 address")
    return host


def positive_index(value: str) -> int:
    try:
        parsed = int(value)
    except ValueError:
        raise argparse.ArgumentTypeError("expected a positive integer") from None
    if parsed < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return parsed


def realm_args(a: argparse.Namespace) -> list[str]:
    return ["--server", a.realm_host] if a.realm_host else []


def resolve_profile_path(explicit: str | None) -> Path:
    """Profile file: explicit --profile, else configured gate_profile if present, else local accounts file."""
    if explicit:
        return Path(explicit)
    if DEFAULT_PROFILE.is_file():
        return DEFAULT_PROFILE
    accounts = REALM_ACCOUNTS.default_accounts_path(CLIENT)
    if accounts.is_file():
        return accounts
    return DEFAULT_PROFILE


# The realm test account (account / password / character lines); the password goes only into the child's env.
DEFAULT_PROFILE = LAYOUT.path("gate_profile")
TOOLCHAIN = "+1.99.1"
SCHEMA = "release-gate/1"
GPU_CAP_S = 480  # gpu_run.py maximum
ROUTE_DEADLINE_MS = 440_000
STEP_TIMEOUT_MS = 40_000
STRIP_MS = 3000
REGISTRY = Path(__file__).with_name("regression_registry.json")
# The same route embedded in the client for `D2R_MOVE_BOSS_AUDIT=gate` (keep in sync: `route --check`).
EMBEDDED_ROUTE = CLIENT / "src/gate_route.txt"


def utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def require_no_dxil(stage: Path) -> None:
    for path in stage.iterdir():
        if path.name.casefold() == "dxil.dll":
            raise FileExistsError(f"unexpected {path} in compiler-only stage; use a fresh output directory")


def stage_dxcompiler(comp: Path, stage: Path, *, reuse: bool = False) -> str:
    """Only dxcompiler.dll goes beside the client, even with older companions that also contain dxil.dll."""
    require_no_dxil(stage)
    src, dst = comp / "dxcompiler.dll", stage / "dxcompiler.dll"
    if not reuse:
        shutil.copy2(src, dst)
    digest = sha256(dst)
    if digest != sha256(src):
        raise OSError(f"{dst} differs from {src}; use a fresh output directory")
    return digest


def verify_dxcompiler(verdict: dict, stage: Path, digest: str) -> None:
    """Keep the pre-launch digest as evidence, and fail if the runtime changed during the gate."""
    verdict["dxcompiler_sha256"] = digest
    try:
        require_no_dxil(stage)
        if sha256(stage / "dxcompiler.dll") != digest:
            raise OSError("staged dxcompiler.dll changed during the run")
    except OSError as e:
        verdict["hard_failures"].append({"rule": "dxcompiler", "scenario": "stage", "line": None, "text": str(e)})
        verdict["rule_counts"]["dxcompiler"] = 1
        verdict["result"] = "fail"


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def verify_gateway(verdict: dict, stage: Path, rev: str, digest: str) -> None:
    """Bind the staged gateway to the verdict independently of the server smoke runs."""
    verdict.update(gateway_rev=rev, gateway_sha256=digest)
    try:
        gateway.load(stage, rev, digest)
    except ValueError as exc:
        verdict["hard_failures"].append({"rule": "gateway", "scenario": "stage", "line": None, "text": str(exc)})
        verdict["rule_counts"]["gateway"] = 1
        verdict["result"] = "fail"


def git(wt: Path, *args: str) -> str:
    return subprocess.check_output(["git", "-C", str(wt), *args], text=True).strip()


# build.rs links d2r-client.exe with /STACK:67108864,4096: the 64 MB main stack the client runs with. Builds from before
# that linked 16 MB and needed `editbin /STACK:67108864` after the build; on a current build editbin changes nothing.
CLIENT_STACK_RESERVE = 0x4000000


def pe_header_fields(data: bytes) -> dict:
    """Offsets and values of the PE optional header fields that `editbin /STACK` rewrites (CheckSum,
    SizeOfStackReserve, SizeOfStackCommit), for PE32 and PE32+."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ValueError("not an MZ executable")
    lfanew = int.from_bytes(data[0x3C:0x40], "little")
    if data[lfanew:lfanew + 4] != b"PE\0\0":
        raise ValueError("no PE signature")
    opt = lfanew + 24
    magic = int.from_bytes(data[opt:opt + 2], "little")
    width = {0x20B: 8, 0x10B: 4}.get(magic)
    if width is None:
        raise ValueError(f"unknown optional header magic {magic:#x}")
    reserve, commit = opt + 72, opt + 72 + width
    if len(data) < commit + width:
        raise ValueError("truncated optional header")
    field = lambda off, n: (off, n, int.from_bytes(data[off:off + n], "little"))
    return {"checksum": field(opt + 64, 4), "stack_reserve": field(reserve, width), "stack_commit": field(commit, width)}


def client_stack_problem(data: bytes) -> str | None:
    """None when the client exe reserves the 64 MB main stack, else why not."""
    try:
        reserve = pe_header_fields(data)["stack_reserve"][2]
    except ValueError as e:
        return f"PE header: {e}"
    if reserve != CLIENT_STACK_RESERVE:
        return (f"stack reserve {reserve:#x} is not {CLIENT_STACK_RESERVE:#x} (64 MB); build.rs links /STACK:67108864, "
                "so this exe predates that change (editbin /STACK:67108864 it) or comes from another build script")
    return None


# --------------------------------------------------------------------------------------------------------------------
# Route
# --------------------------------------------------------------------------------------------------------------------
# Step names are `<scenario>.<step>`; the analyzer maps every log line to the scenario of the last step line.
# A step named `*.travel` or `*.enter` requests a level change; `*.arrive` (AwaitLevel) must report the level ready.
# Levels (levels.txt): 1 Rogue Encampment, 40 Lut Gholein, 75 Kurast Docks, 103 Pandemonium Fortress, 107 River of
# Flame, 108 Chaos Sanctuary, 109 Harrogath, 111 Frigid Highlands, 129 Worldstone Keep Level 2.


def _travel(sc: str, level: int, wp_nav: bool = True) -> list[str]:
    v = []
    if wp_nav:
        v.append(f"{sc}.wpnav 200 BossNav 0 6")
    v += [
        f"{sc}.wppress 400 WaypointPress",
        f"{sc}.wpmenu 300 AwaitWaypointMenu",
        f"{sc}.travel 100 WaypointTravel {level}",
        f"{sc}.arrive 300 AwaitLevel {level}",
        f"{sc}.wpclose 100 WaypointClose",  # travel to the level the hero is on leaves the menu open
        f"{sc}.arrived 1200 Shot",
    ]
    return v


def _town_walk(sc: str, panels: bool) -> list[str]:
    """About 30 s: four walk legs (about 2 s each at town walk speed), each followed by a stand of 3-4 s, so the
    drift rule sees the hero stopped. With `panels`, the Character, Inventory and Skill Tree panels open while
    the hero walks (one shot each) and close again."""
    legs = [(9, 0), (0, 9), (-9, 0), (0, -9)]
    v = []
    for i, (dx, dy) in enumerate(legs, 1):
        v.append(f"{sc}.walk{i} 200 Walk {dx} {dy}")
        if panels and i <= 3:
            mask = {1: 1, 2: 1 | 2, 3: 2 | 4}[i]  # open Character; swap to Inventory; swap to Skill Tree
            name = {1: "char", 2: "inv", 3: "skills"}[i]
            v += [f"{sc}.panel-{name} 500 Panel {mask}", f"{sc}.panel-{name}-shot 500 Shot"]
            v.append(f"{sc}.stand{i} 3000 Report")
        else:
            v.append(f"{sc}.stand{i} 4500 Report")
        v.append(f"{sc}.stand{i}b 2500 Report")
    if panels:
        v.append(f"{sc}.panel-close 300 Panel 4")
    return v


def build_route() -> str:
    """The gate route in two legs (`# leg a`, `# leg b`): one gpu_run launch is capped at 480 s, so each leg is its own
    client session in its own launch, and the verdict analyzes both logs as one (`analyze_log`)."""
    r: list[str] = [
        "# release gate route (scripts/release_gate.py build_route); one step per line: <name> <delay_ms> <Step> [args]",
        "# leg a",
        "start.report 0 Report",
        "start.shot 800 Shot",
    ]
    # Act I: stash, drop, minimap, panels while moving, roofed buildings (hut entry, depth behind / in front).
    r += _travel("rogue", 1)
    r += [
        "rogue.bank-go 300 StashWalk -2 2",
        "rogue.bank-press 2500 StashPress",
        "rogue.bank-shot 1300 Shot",
        "rogue.bank-close 200 StashClose",
        "rogue.drop 600 BossNav 0 7",
        "rogue.drop-f1 120 Shot",
        "rogue.drop-f2 120 Shot",
        "rogue.drop-f3 200 Shot",
        "rogue.drop-check 600 DropCheck",
        "rogue.map-on 900 Automap",
        "rogue.map-shot 900 Shot",
        "rogue.map-off 200 Automap",
    ]
    r += _town_walk("rogue", panels=True)
    # The roof check targets a Blood Moor cottage outside the palisade (ESOUNDENVIRON_ACT1_COTTAGE).
    # Its INSIDE boxes lie 180-450 subtiles from the waypoint. The camp position varies with the seed,
    # so the nearest box can exceed 500 subtiles after the town walk. Search 700 and walk home after.
    # Select Teleport on the right slot before leaving camp so the bounded out-of-town unit-block
    # escape can hop past a blocking pack without relying on a restored binding.
    r += [
        "rogue.tp 100 SelectRight 54",
        "rogue.roof1 200 Roof 700",
        "rogue.roof1-shot 1500 Shot",
        "rogue.roof1-stand 1500 Report",
        "rogue.depth-behind 200 RoofWalk -7 -7",
        "rogue.depth-behind-shot 1200 Shot",
        "rogue.depth-front 200 RoofWalk 7 7",
        "rogue.depth-front-shot 1200 Shot",
        "rogue.roof2 200 Roof 700",
        "rogue.roof2-shot 1500 Shot",
        # gate-flakes 1210: the same two depth spots around the second cottage, a second chance at the coverage when
        # the first one's spots are out of reach (a pack at the first cottage). The RoofWalk steps report at once when
        # roof2 entered no box. "depth" coverage still needs one arrival; the shots go on the sheet.
        "rogue.depth2-behind 200 RoofWalk -7 -7",
        "rogue.depth2-behind-shot 1200 Shot",
        "rogue.depth2-front 200 RoofWalk 7 7",
        "rogue.depth2-front-shot 1200 Shot",
        "rogue.home 200 RoofHome",
    ]
    # In Act IV, check the Pandemonium Fortress loading screen and depth at the gargoyle beside the brazier
    # south of the town spawn, then visit River of Flame (895 caster bind group) and Chaos Sanctuary.
    # Chaos has no waypoint, so it ends the leg.
    r += _travel("pandemonium", 103)
    r += _town_walk("pandemonium", panels=False)
    r += [
        f"pandemonium.depth-gargoyle 200 WalkTo {PF_GARGOYLE[0]} {PF_GARGOYLE[1]}",
        "pandemonium.depth-gargoyle-shot 1500 Shot",
        f"pandemonium.depth-gargoyle2 200 WalkTo {PF_GARGOYLE[0] - 2} {PF_GARGOYLE[1] + 1}",
        "pandemonium.depth-gargoyle2-shot 1500 Shot",
    ]
    r += _travel("river", 107)
    r += [
        "river.walk1 200 Walk 6 6",
        "river.stand1 2500 Shot",
        "chaos.tp 100 SelectRight 54",
        "chaos.enter 200 BossNav 108 5",
        "chaos.arrive 300 AwaitLevel 108",
        "chaos.arrived 1500 Shot",
        "end.leave 400 Leave",
        "# leg b",
        "start.report 0 Report",
        "start.shot 800 Shot",
    ]
    # Act V: Harrogath walk and Malah's roofed house, Frigid Highlands (player, torches, container), WSK2.
    r += _travel("harrogath", 109)
    r += _town_walk("harrogath", panels=True)
    r += [
        "harrogath.hut-in 200 BossNav 109 5",
        "harrogath.hut-inside 1200 Shot",
        "harrogath.hut-stand 2000 Report",
        "harrogath.hut-out 200 BossNav 0 6",
        "harrogath.hut-outside 600 Shot",
    ]
    r += _travel("frigid", 111, wp_nav=False)
    r += [
        "frigid.player-shot 1500 Shot",
        "frigid.chest 200 Chest",
        "frigid.chest-shot 1200 Shot",
        "frigid.chest-check 300 ChestCheck",
    ]
    r += _travel("wsk", 129)
    r += [
        "wsk.chest 200 Chest",
        "wsk.chest-shot 1200 Shot",
        "wsk.chest-check 300 ChestCheck",
    ]
    # Acts II and III towns: 30 s walks, a Lut Gholein house.
    r += _travel("lut", 40)
    r += _town_walk("lut", panels=False)
    r += ["lut.roof1 200 Roof", "lut.roof1-shot 1500 Shot"]
    r += _travel("kurast", 75)
    r += _town_walk("kurast", panels=False)
    r += ["end.leave 400 Leave"]
    return "\n".join(r) + "\n"


def route_leg(text: str, leg: str) -> str:
    """The lines of one leg (as `move_script::gate_leg`): after `# leg <leg>`, up to the next marker."""
    out, cur = [], None
    for line in text.splitlines():
        if line.strip().startswith("# leg "):
            cur = line.strip()[6:].strip()
            continue
        if cur is None or cur == leg:
            out.append(line)
    return "\n".join(out) + "\n"


LEGS = ("a", "b")
# The fixed Pandemonium Fortress spawn is just north of the gargoyle on the wall post beside the brazier.
PF_GARGOYLE = (5048, 5043)

# The scenarios the route must complete (arrival plus the named checks); missing ones fail the gate as coverage.
SCENARIOS = {
    "rogue": {"leg": "a", "level": 1, "needs": ["stash", "drop", "minimap", "panels", "walk", "roof", "depth"]},
    "river": {"leg": "a", "level": 107, "needs": []},
    "chaos": {"leg": "a", "level": 108, "needs": []},
    "pandemonium": {"leg": "a", "level": 103, "needs": ["walk", "depth"]},
    "harrogath": {"leg": "b", "level": 109, "needs": ["walk", "panels", "hut"]},
    "frigid": {"leg": "b", "level": 111, "needs": ["chest"]},
    "wsk": {"leg": "b", "level": 129, "needs": []},
    "lut": {"leg": "b", "level": 40, "needs": ["walk", "roof"]},
    "kurast": {"leg": "b", "level": 75, "needs": ["walk"]},
}

# Visual checks for a human or an agent on the contact sheet (no automatic verdict; listed in the verdict).
INSPECT = [
    ("frontend.01-select-initial", "Character Select (leg f, Shadow Quality 3): the 3D stage with the hero and its shadow, not a cleared frame under the UI."),
    ("frontend.02-select-return", "Character Select after Game 1: the stage drawn again, no error notice."),
    ("rogue.map-shot", "Minimap: each waypoint / NPC / stash landmark drawn once (ZIP 47 doubled markers)."),
    ("rogue.drop-f1", "Item drop: the item is in its drop/flip clip in f1..f3, not already at rest (ZIP 47 no drop animation)."),
    ("rogue.bank-shot", "Stash panel open after the press; the hero does not stand on the chest."),
    ("rogue.panel-char-shot", "Character / Inventory / Skill panels drawn while walking."),
    ("river.arrived", "River of Flame drawn (no frozen loading screen)."),
    ("rogue.roof1-shot", "Inside a Blood Moor cottage outside the Rogue Encampment, check that the roof is hidden, the front walls are semi-transparent and the frame is not frozen."),
    ("rogue.depth-behind-shot", "Hero behind the cottage: the building covers the hero (depth)."),
    ("rogue.depth-front-shot", "Hero in front of the cottage: the hero covers the building."),
    ("rogue.depth2-behind-shot", "Second cottage (when roof2 entered one and the spot was reached): the building covers the hero."),
    ("rogue.depth2-front-shot", "Second cottage (when roof2 entered one and the spot was reached): the hero covers the building."),
    ("pandemonium.depth-gargoyle-shot", "Pandemonium Fortress: hero north of the gargoyle by the brazier; the statue covers the feet (ZIP 47 player over gargoyle)."),
    ("pandemonium.depth-gargoyle2-shot", "Same gargoyle from a second spot."),
    ("lut.roof1-shot", "Inside a Lut Gholein house: roof hidden, walls faded."),
    ("harrogath.hut-inside", "Inside Malah's house: roof hidden, front walls faded, frame not frozen."),
    ("frigid.player-shot", "Frigid Highlands: the player is drawn; tiki torches without jagged dark polygons (harro Batch 21)."),
    ("frigid.chest-shot", "Container opened (operate mode mesh)."),
]


# --------------------------------------------------------------------------------------------------------------------
# Log analysis
# --------------------------------------------------------------------------------------------------------------------
STEP_RE = re.compile(r"^move script: (?P<name>[A-Za-z0-9_.\-]+): (?P<detail>.*) -> (?P<sent>.*) \(confirmed position (?P<pos>.*)\)\s*$")
CORR_RE = re.compile(r"^move: correction (?P<ms>\d+) (?P<text>.*); last request (?P<age>none|\d+ ms ago)")
DIST_RE = re.compile(r"\b(?:d|jump) (?P<d>[0-9.]+), tolerance (?P<tol>[0-9.]+)")
RULES = {
    "wgpu-validation": re.compile(r"906HEALTH|Validation Error|sticky device health"),
    "panic": re.compile(r"panicked at|thread '.*' panicked"),
    "frame-watchdog": re.compile(r"FRAME WATCHDOG: frame heartbeat stalled"),
    # Check every leg for realm stage and loop driver failures. A shader guard failure during stage
    # opening or retirement and a timeout in WaitInitialSelect can still leave a zero exit status.
    "standard-guard": re.compile(r"\bStandard\d+ guard\b"),
    "realm-stage-fault": re.compile(r"^(?:d2r-client realm: (?:stage frame failed|stage select:|stage retirement:|stage thread:"
                                    r"|the stage open thread panicked|stage surface refused)|realm stage (?:open|specifications):)"),
    "realm-loop-timeout": re.compile(r"REALM_LOOP: safety timeout in phase"),
    "shadow-quality-refused": re.compile(r"d2r-client options: Shadow Quality .* refused"),
    "generated-producer-failed": re.compile(r"generated producer FAILED"),
}
LOADSCREEN = "loadscreen: the loading screen shows"
LOADSCREEN_END = "loadscreen: the loading screen ends"
# The route script can see the destination level ready before the waypoint travel's loading screen
# logs its first frame. A travel owns one loading screen from the travel/enter step until that screen ends,
# even after the arrive step. An extra or unsolicited screen still triggers "loadscreen-without-level-change".
STOPPED_MS = 1500  # a correction this long after the last request is "after the hero has stopped"
# The loop's mark: the client's 0x03 goes to within MOVE_LOOP_NEAR of the hero's confirmed cell (a send that moves
# nothing) while the route leg it runs lies more than MOVE_LOOP_LEG away. While the hero runs a leg, the step repeats
# the same send with a lagging confirmed cell; those sends are the leg itself and never count.
# MOVE_LOOP_SENDS such identical sends in a row (same step, same 0x03; `route pending` lines between them do not break
# the row) fail the gate as `move-loop`: the client keeps a standing hero on one leg, whatever the gate's own target
# and stall rules do.
# A monster pack on the leg is the other way to such a row (the client
# models the server path, whose walk mask holds the unit presence bit). The client then logs `units block` on the
# run legs and, after a few of them, escapes: a Teleport hop out of town, a sidestep run in town or without Teleport
# (`unit escape n/N:` lines; d2r-client `gate_block`). Those escape lines neither break a row nor reset the
# move-flip watch: an escape that does not move the hero keeps the row of identical no-move sends growing to
# MOVE_LOOP_SENDS. Each escape is a `unit-escape` warning (checks unit_escapes).
MOVE_LOOP_SENDS = 10
ESCAPE_RE = re.compile(r"unit escape \d+/\d+: (?:Teleport hop|sidestep run) to ")
MOVE_LOOP_NEAR = 2
MOVE_LOOP_LEG = 8
LEG_RE = re.compile(r"run leg -> \[(?P<x>\d+), (?P<y>\d+)\]")
RUN_RE = re.compile(r"^0x03 Run\(Position \{ x: (?P<x>\d+), y: (?P<y>\d+) \}\)")
POS_RE = re.compile(r"^Some\(\((?P<x>\d+), (?P<y>\d+)\)\)")


def no_move_send(detail: str, sent: str, pos: str) -> bool:
    """A `run leg` line whose 0x03 moves nothing: sent within MOVE_LOOP_NEAR of the confirmed cell, the leg farther
    than MOVE_LOOP_LEG (module note above)."""
    lm, rm, pm = LEG_RE.search(detail), RUN_RE.match(sent), POS_RE.match(pos)
    if not (lm and rm and pm):
        return False
    cheb = lambda a, b: max(abs(int(a["x"]) - int(b["x"])), abs(int(a["y"]) - int(b["y"])))
    return cheb(rm, pm) <= MOVE_LOOP_NEAR and cheb(lm, pm) > MOVE_LOOP_LEG
# Alternating Run destinations can repeatedly reverse the server's walk and leave the hero stuck.
# For one step on the same leg more than MOVE_LOOP_LEG from the confirmed cell, `move-flip` counts
# how often 0x03 returns to an earlier destination after a different send. `route pending` lines do
# not break the sequence. Ordinary movement showed at most one return, stalls five or more.
MOVE_FLIP_RETURNS = 4

# Legs a and b join directly (`Play.cmd --charslot`) and never draw Character Select, so a front-end-only fault
# passed the gate. Leg f starts the staged packaged d2r-client.exe through the front end with Shadow Quality
# FRONTEND_SHADOW: `realm --credentials-stdin --test-drivers` under the realm loop driver
# (`d2r-client/src/realm_ui/realm_loop.rs`, D2R_REALM_LOOP, D2R_REALM_LOOP_SINGLE=1): realm login ->
# Character Select (01-select-initial) -> Game 1 (Private Play; the loop's G1 hand script, which ends with Save and
# Exit) -> Character Select again (02-select-return) -> clean exit. The hand script only runs with
# `--test-drivers` (main.rs arms the hand); without it Game 1 never leaves and the loop times out in
# WaitReturnSelect. The leg passes only with every milestone below and no hard rule (the client exits 0 after the
# loop's 240 s safety timeout, so the exit code proves nothing).
FRONTEND_LEG = "f"
FRONTEND_SHADOW = 3
FRONTEND_PASS = "REALM_LOOP: single-game proof complete"
FRONTEND_MILESTONES = (
    ("armed", "REALM_LOOP: armed"),
    ("stage-open", "d2r-client realm: 3D stage open:"),
    ("character-select", "REALM_LOOP: 01-select-initial"),
    ("game-1", "REALM_LOOP: launching Game 1"),
    ("character-select-return", "REALM_LOOP: 02-select-return"),
    ("proof-complete", FRONTEND_PASS),
)
# The leg's own header (`release_gate leg f ... shadow N ...`), or the header of a frontend_check.py log
# (`frontend_check stage <dir> shadow N cap S`), so `analyze --log` judges that log the same way.
LEG_HEAD_RE = re.compile(r"^(?:release_gate leg (?P<leg>\w+) |frontend_check stage )")
SHADOW_HEAD_RE = re.compile(r" shadow (?P<q>\d+)\b")


# Teleport relocations (ZIP 47e gate, frigid.chest): the server confirms a Teleport cast with a 0x15 (or 0x95)
# reassignment that the client logs as a rebase long after the last *move* request. Such a rebase is not drift when
# it lands within TELEPORT_LAND_TOL subtiles of the target of a Teleport cast sent at most TELEPORT_WINDOW_MS before
# it (each cast confirms one rebase; the server may confirm the previous cast after the next one is sent).
TELEPORT_SKILLS = {54}
TELEPORT_WINDOW_MS = 3000
# For an unwalkable or occupied Teleport target, the server can land the hero on a nearby free subtile.
# The tolerance is empirical. Observed 0x15 confirmations landed up to 9 subtiles from the target.
TELEPORT_LAND_TOL = 10
CAST_RE = re.compile(r"^input: cast (?P<ms>\d+) ms opcode 0x[0-9a-fA-F]+ hand \w+ skill (?P<skill>\d+) target Point \{ x: (?P<x>\d+), y: (?P<y>\d+) \}")
SERVER_AT_RE = re.compile(r"\bserver \((?P<x>\d+), (?P<y>\d+)\)")
REASSIGN_RE = re.compile(r"^0x(?:15|95) rebase:")  # applied by the client; a "0x5F report on 0x95 ... kept" stays drift


def teleport_match(casts: list[dict], corr_ms: int, text: str) -> dict | None:
    """The unused Teleport cast a 0x15/0x95 rebase confirms (nearest target in the window), or None."""
    sm = SERVER_AT_RE.search(text)
    if not sm or not REASSIGN_RE.search(text):
        return None
    sx, sy = int(sm["x"]), int(sm["y"])
    near = [c for c in casts if not c["used"] and 0 <= corr_ms - c["ms"] <= TELEPORT_WINDOW_MS
            and max(abs(c["x"] - sx), abs(c["y"] - sy)) <= TELEPORT_LAND_TOL]
    return min(near, key=lambda c: max(abs(c["x"] - sx), abs(c["y"] - sy)), default=None)


def analyze_log(log_text: str, route_text: str | None = None, registry: dict | None = None, legs: tuple[str, ...] | None = None,
                frontend_only: bool = False) -> dict:
    """One verdict over a client log; with `legs`, the legs' logs concatenated, each starting with its
    `release_gate leg <x> ...` header line (each leg's join is then expected; coverage over the union).
    `frontend_only` (`analyze --frontend`): a front-end log alone (leg f or a frontend_check.py log); the
    route's coverage is not expected, the front-end milestones are."""
    lines = log_text.splitlines()
    fails: list[dict] = []
    warnings: list[dict] = []
    scenario = "join"
    travel_pending = "join"  # "join" until route start, "travel" from travel/enter to arrival, otherwise None
    hand_started = hand_travel = hand_loading = False
    travel_screen = True  # the pending travel's own loading screen has not shown yet (LOADSCREEN_END note)
    spans: dict[str, list[int]] = {}
    steps_seen: dict[str, list[str]] = {}
    arrived: set[str] = set()
    timeouts: list[dict] = []
    checks = {"stash": [], "drop": [], "chest": [], "panels": 0, "panel_steps": 0, "minimap": 0, "walk": {}, "hut": [],
              "roof": [], "depth": [], "loadscreens": 0, "corrections": 0, "teleport_relocations": 0,
              "unit_escapes": 0}
    casts: list[dict] = []  # Teleport casts of the current leg's session (its own ms clock)
    started = deadline = left = False
    leg = None
    legs_started: set[str] = set()

    def fail(rule: str, i: int, text: str) -> None:
        fails.append({"rule": rule, "scenario": scenario, "line": i + 1, "text": text.strip()[:400]})

    loop_key = None  # (step, sent) of the current row of identical run legs that move nothing
    loop_count = 0
    flip_key = None  # (step, leg) of the current row of run legs to one far leg
    flip_sent: set[str] = set()
    flip_prev = None
    flip_returns = 0

    frontend = {"run": False, "shadow": None, "milestones": {}, "hand_segments": 0, "hand_over": False, "line": None}

    for i, line in enumerate(lines):
        lm = LEG_HEAD_RE.match(line)
        if lm:  # the next leg's own client session: its join loading screen is expected again
            leg, scenario, travel_pending, travel_screen = lm["leg"] or FRONTEND_LEG, "join", "join", True
            hand_started = hand_travel = hand_loading = False
            casts = []
            if leg == FRONTEND_LEG:
                qm = SHADOW_HEAD_RE.search(line)
                scenario = "frontend"
                frontend.update(run=True, shadow=int(qm["q"]) if qm else None, line=i + 1)
            continue
        for rule, rx in RULES.items():
            if rx.search(line):
                fail(rule, i, line)
        if leg == FRONTEND_LEG:  # the realm front end: no move script, its own milestones
            for key, text in FRONTEND_MILESTONES:
                if text in line:
                    frontend["milestones"].setdefault(key, i + 1)
            frontend["hand_segments"] += line.startswith("hand: segment ")
            frontend["hand_over"] |= line.startswith("hand: script over")
            continue
        if "move script: world ready" in line:
            started = True
            legs_started.add(leg or "-")
            if travel_pending == "join":
                travel_pending = None
            continue
        # A recorder's hand driver starts with a live hero, without starting a gate route.
        # Arm only drift here. Route coverage and loading-screen ownership stay with the move script.
        if travel_pending == "join":
            if line.startswith("hand: segment 0 ") and " secs=" in line:
                hand_started = True
            elif line.startswith(("hand: Waypoint menu open, travel to level ", "hand: Waypoint travel to level ")):
                hand_travel = True
            elif line.startswith("hand: Waypoint arrived "):
                hand_travel = False
        if "move script: deadline" in line:
            deadline = True
            warnings.append({"rule": "route-deadline", "line": i + 1, "text": line.strip()})
        m = re.search(r"move script: gate step \d+ \((?P<name>[^)]*)\) timed out after (?P<ms>\d+) ms", line)
        if m:
            timeouts.append({"step": m["name"], "ms": int(m["ms"]), "line": i + 1})
        if line.startswith("gate panels"):
            checks["panels"] += 1
        if LOADSCREEN in line:
            hand_loading = True
            checks["loadscreens"] += 1
            if travel_screen:
                travel_screen = False  # the travel's own screen (a late first frame after its arrive step included)
                if not travel_pending:
                    checks.setdefault("late_travel_loadscreens", []).append(i + 1)
            elif not travel_pending:
                fail("loadscreen-without-level-change", i, line)
        if LOADSCREEN_END in line:
            hand_loading = False
            travel_screen = False
        km = CAST_RE.match(line)
        if km and int(km["skill"]) in TELEPORT_SKILLS:
            casts = [c for c in casts if int(km["ms"]) - c["ms"] <= TELEPORT_WINDOW_MS]
            casts.append({"ms": int(km["ms"]), "x": int(km["x"]), "y": int(km["y"]), "used": False})
        cm = CORR_RE.match(line)
        if cm:
            checks["corrections"] += 1
            tp = teleport_match(casts, int(cm["ms"]), cm["text"])
            if tp:  # a server-confirmed Teleport, not drift
                tp["used"] = True
                checks["teleport_relocations"] += 1
                continue
            age = int(cm["age"].split()[0]) if cm["age"] != "none" else None
            dm = DIST_RE.search(cm["text"])
            stopped = age is not None and age >= STOPPED_MS
            hand_ready = travel_pending == "join" and hand_started and not hand_travel and not hand_loading
            if dm and stopped and (not travel_pending or hand_ready) and float(dm["d"]) > float(dm["tol"]):
                fail("drift-after-stop", i, line)
            elif "0x5F" in cm["text"] or "0x4B" in cm["text"]:
                warnings.append({"rule": "movement-correction", "scenario": scenario, "line": i + 1, "text": line.strip()[:300]})
        sm = STEP_RE.match(line)
        if not sm:
            continue
        name, detail = sm["name"], sm["detail"]
        sc, _, step = name.partition(".")
        escape = "unit escape" in detail  # a pack escape: keeps the rows below (module note)
        if escape and ESCAPE_RE.search(detail):
            checks["unit_escapes"] += 1
            warnings.append({"rule": "unit-escape", "scenario": scenario, "line": i + 1, "text": line.strip()[:300]})
        if "run leg -> " in detail and no_move_send(detail, sm["sent"], sm["pos"]):
            key = (name, sm["sent"])
            loop_count = loop_count + 1 if key == loop_key else 1
            loop_key = key
            if loop_count == MOVE_LOOP_SENDS:
                fail("move-loop", i, f"{MOVE_LOOP_SENDS} identical run legs that move nothing (sent at the confirmed cell, the leg farther): {line}")
        elif "route pending from " not in detail and not escape:
            loop_key, loop_count = None, 0
        lm, pm = LEG_RE.search(detail), POS_RE.match(sm["pos"])
        if "run leg -> " in detail and lm and pm and max(abs(int(lm["x"]) - int(pm["x"])), abs(int(lm["y"]) - int(pm["y"]))) > MOVE_LOOP_LEG:
            key = (name, lm.group(0))
            if key != flip_key:
                flip_key, flip_sent, flip_prev, flip_returns = key, set(), None, 0
            elif sm["sent"] != flip_prev and sm["sent"] in flip_sent:
                flip_returns += 1
                if flip_returns == MOVE_FLIP_RETURNS:
                    fail("move-flip", i, f"the 0x03 of one far run leg went back to an earlier send {MOVE_FLIP_RETURNS} times (the hero turned around in place): {line}")
            flip_sent.add(sm["sent"])
            flip_prev = sm["sent"]
        elif "route pending from " not in detail and not escape:
            flip_key = None
        if sc != scenario:
            scenario = sc
            travel_screen = False  # a travel's screen window never reaches into the next scenario
        spans.setdefault(sc, [i + 1, i + 1])[1] = i + 1
        steps_seen.setdefault(sc, []).append(step)
        if step in ("travel", "enter"):
            travel_pending, travel_screen = "travel", True
        if step == "arrive" and detail.startswith("level ") and " ready" in detail.split("(")[0]:
            arrived.add(sc)
            travel_pending = None
        if step == "leave" or detail.startswith("Leave (0x69)"):
            left = True
        if step == "bank-press":
            ok = "OperateStash:" in detail and "eligible true" in detail and re.search(r"pickable [1-9]", detail) and "object_target Ok" in detail
            checks["stash"].append({"step": "press", "ok": bool(ok), "line": i + 1})
            if not ok:
                fail("stash-not-clickable", i, line)
        if step == "bank-close":
            ok = "server opened the Bank" in detail
            checks["stash"].append({"step": "server-open", "ok": ok, "line": i + 1})
            if not ok:
                fail("stash-no-server-open", i, line)
        if detail.startswith("gate drop:"):
            ok = "fresh_drop true" in detail
            missing = "no item was dropped" in detail
            checks["drop"].append({"ok": ok, "exercised": not missing, "line": i + 1})
            if not ok and not missing:
                fail("drop-no-server-ground-or-no-drop-clip", i, line)
        if detail.startswith("gate chest:"):
            exercised = "no container was pressed" not in detail
            ok = detail.startswith("gate chest: server operate response:")
            checks["chest"].append({"scenario": sc, "ok": ok, "exercised": exercised, "line": i + 1})
            if exercised and not ok:
                fail("chest-no-server-operate", i, line)
        if detail.startswith("gate panel toggle"):
            checks["panel_steps"] += 1
        if detail.startswith("automap toggle requested"):
            checks["minimap"] += 1
        if step.startswith("walk") and detail.startswith("gate walk"):
            checks["walk"][sc] = checks["walk"].get(sc, 0) + 1
        if step in ("hut-in", "hut-out"):
            checks["hut"].append({"step": step, "detail": detail[:200], "line": i + 1})
        if detail.startswith("gate roof: inside box") or detail.startswith("gate roof: box") or detail.startswith("gate roof: no "):
            checks["roof"].append({"scenario": sc, "step": step, "entered": detail.startswith("gate roof: inside box"), "text": detail[:200], "line": i + 1})
        if step.startswith("depth") and not step.endswith("-shot") and (detail.startswith("gate at ") or detail.startswith("gate walk-to: stopped") or detail.startswith("gate walk-to: no ")):
            checks["depth"].append({"scenario": sc, "step": step, "arrived": detail.startswith("gate at "), "text": detail[:200], "line": i + 1})

    # Coverage
    coverage = {}
    for sc, spec in SCENARIOS.items():
        got = {"reached": sc in arrived, "steps": len(steps_seen.get(sc, [])), "missing": []}
        if not got["reached"]:
            got["missing"].append(f"arrival at level {spec['level']}")
        for need in spec["needs"]:
            ok = {
                "stash": len([c for c in checks["stash"] if c["step"] == "server-open"]) > 0,
                "drop": any(c["exercised"] for c in checks["drop"]),
                "minimap": checks["minimap"] >= 2,
                "panels": checks["panels"] >= 1 and sc in {s for s in steps_seen if any(x.startswith("panel-") for x in steps_seen[s])},
                "walk": checks["walk"].get(sc, 0) >= 4,
                "hut": any(h["step"] == "hut-in" for h in checks["hut"]),
                "roof": any(r["entered"] and r["scenario"] == sc for r in checks["roof"]),
                "depth": any(d["arrived"] and d["scenario"] == sc for d in checks["depth"]),
                "chest": any(c["exercised"] for c in checks["chest"]),
            }[need]
            if not ok:
                got["missing"].append(need)
        coverage[sc] = got
    if not any(c["exercised"] for c in checks["chest"]):
        pass  # reported per scenario through "chest" needs
    if checks["panel_steps"] and checks["panels"] < checks["panel_steps"]:
        warnings.append({"rule": "panel-toggles-not-consumed", "text": f"{checks['panels']} of {checks['panel_steps']} panel toggles reached a drawn frame"})
    coverage_fail = [] if frontend_only else [f"{sc}: {', '.join(c['missing'])}" for sc, c in coverage.items() if c["missing"]]
    if frontend_only and not frontend["run"]:
        coverage_fail.append("no front-end log header (`release_gate leg f` or `frontend_check stage`)")
    if not started and not frontend_only:
        armed = "gate route armed" in log_text
        coverage_fail.insert(0, "the route never started (world not ready)" if armed else
                             "the route never armed (no `gate route armed`: test drivers or D2R_MOVE_STEPS missing)")
    for lg in legs or ():
        if lg not in legs_started and lg != FRONTEND_LEG:
            coverage_fail.insert(0, f"leg {lg}: the route never started (no `world ready` in that leg's session)")
    # frontend: a gate run (legs given) must include the front-end leg; a front-end log must reach every milestone.
    if legs is not None and FRONTEND_LEG not in legs:
        coverage_fail.insert(0, f"leg {FRONTEND_LEG} (front end) was not run: Character Select and the realm stage are not covered")
    if frontend["run"]:
        missing = [k for k, _ in FRONTEND_MILESTONES if k not in frontend["milestones"]]
        if missing:
            last = max(frontend["milestones"].items(), key=lambda kv: kv[1], default=("none", None))[0]
            coverage_fail.insert(0, f"leg {FRONTEND_LEG} (front end): never reached {', '.join(missing)} (last milestone: {last}; "
                                    "realm login -> Character Select -> Game 1 -> Character Select -> proof complete)")
        if not frontend["shadow"]:
            coverage_fail.insert(0, f"leg {FRONTEND_LEG} (front end): Shadow Quality {frontend['shadow']} (unrecorded or 0); "
                                    "the front end must run with Shadow Quality above 0")
        if "game-1" in frontend["milestones"] and not frontend["hand_segments"]:
            warnings.append({"rule": "frontend-no-hand-script", "text": "Game 1 launched but no `hand: segment` line: "
                             "the G1 hand script needs --test-drivers"})

    # Registry GPU assertions (log patterns per scenario span or over the whole log).
    reg_results = []
    for fix in (registry or {}).get("fixes", []):
        for a in fix.get("gpu", {}).get("log_assertions", []):
            sc = a.get("scenario")
            lo, hi = (spans.get(sc, [0, 0]) if sc else [1, len(lines)])
            text = "\n".join(lines[lo - 1:hi]) if hi else ""
            hit = re.search(a["pattern"], text, re.M) is not None
            ok = hit if a.get("expect", "present") == "present" else not hit
            if sc and not hi:
                ok = None  # scenario not reached: covered by the coverage failure
            reg_results.append({"fix": fix["id"], "scenario": sc, "pattern": a["pattern"], "expect": a.get("expect", "present"), "ok": ok, "advisory": bool(a.get("advisory"))})
            if ok is False and a.get("advisory"):
                # Uncalibrated assertion (the log line is not proven on a passing build yet): a warning, not a failure.
                warnings.append({"rule": f"registry:{fix['id']}", "text": f"advisory {a.get('expect', 'present')} /{a['pattern']}/ failed"})
            elif ok is False:
                fails.append({"rule": f"registry:{fix['id']}", "scenario": sc, "line": None, "text": f"{a.get('expect', 'present')} /{a['pattern']}/ failed"})

    result = "pass" if not fails and not coverage_fail else "fail"
    return {
        "result": result,
        "hard_failures": fails,
        "coverage_failures": coverage_fail,
        "coverage": coverage,
        "warnings": warnings[:200],
        "timeouts": timeouts,
        "checks": checks,
        "route_started": started,
        "legs_started": sorted(legs_started),
        "frontend": frontend,
        "route_deadline_hit": deadline,
        "route_left": left,
        "scenario_spans": spans,
        "registry_assertions": reg_results,
        "rule_counts": {r: sum(1 for f in fails if f["rule"] == r) for r in sorted({f["rule"] for f in fails})},
    }


# --------------------------------------------------------------------------------------------------------------------
# Contact sheet
# --------------------------------------------------------------------------------------------------------------------
SHOT_RE = re.compile(r"^(?P<idx>\d+)-(?P<name>.+)-ui\.png$")
# The realm loop could produce 1680x945 Character Select shots at
# D2R_WINDOW_SIZE=1920x1080 (its dump folder was missing from the client's native-size rule). Every gate shot is
# checked against the requested size; a different size is a warning (`shot-size`), shown on the verdict.
SHOT_SIZE = (1920, 1080)
PNG_MAGIC = bytes.fromhex("89504e470d0a1a0a")


def png_size(path: Path) -> tuple[int, int] | None:
    """(width, height) from a PNG's IHDR, or None for anything else."""
    try:
        with open(path, "rb") as f:
            head = f.read(24)
    except OSError:
        return None
    if len(head) < 24 or head[:8] != PNG_MAGIC or head[12:16] != b"IHDR":
        return None
    return int.from_bytes(head[16:20], "big"), int.from_bytes(head[20:24], "big")


def shot_size_warnings(shots: dict[str, str], want: tuple[int, int] = SHOT_SIZE) -> list[dict]:
    out = []
    for name, path in sorted(shots.items()):
        size = png_size(Path(path))
        if size != want:
            got = "unreadable" if size is None else f"{size[0]}x{size[1]}"
            out.append({"rule": "shot-size", "text": f"{name}: {got}, not the requested {want[0]}x{want[1]} ({path})"})
    return out


def contact_sheets(frames: Path, out_dir: Path, per_sheet: int = 24, cols: int = 4) -> list[str]:
    try:
        from PIL import Image, ImageDraw, ImageFont
    except ImportError:
        # `python -I` drops the user site, where Pillow is usually installed: add only that directory and retry.
        import site
        sys.path.append(site.getusersitepackages())
        try:
            from PIL import Image, ImageDraw, ImageFont
        except ImportError:
            print("release_gate: Pillow is not installed; no contact sheets")
            return []
    shots = sorted((int(m["idx"]), m["name"], p) for p in frames.glob("*-ui.png") if (m := SHOT_RE.match(p.name)))
    if not shots:
        return []
    w, h, lab = 480, 270, 22
    try:
        font = ImageFont.truetype("arial.ttf", 16)
    except OSError:
        font = ImageFont.load_default()
    out = []
    for n in range(0, len(shots), per_sheet):
        chunk = shots[n:n + per_sheet]
        rows = (len(chunk) + cols - 1) // cols
        sheet = Image.new("RGB", (cols * w, rows * (h + lab)), (16, 16, 16))
        draw = ImageDraw.Draw(sheet)
        for k, (idx, name, path) in enumerate(chunk):
            x, y = (k % cols) * w, (k // cols) * (h + lab)
            try:
                im = Image.open(path).convert("RGB")
                im.thumbnail((w, h))
                sheet.paste(im, (x + (w - im.width) // 2, y + lab))
            except OSError:
                draw.text((x + 8, y + lab + 8), "unreadable", fill=(255, 80, 80), font=font)
            draw.text((x + 6, y + 3), f"{idx:03d} {name}", fill=(235, 235, 235), font=font)
        out_dir.mkdir(parents=True, exist_ok=True)
        dst = out_dir / f"contact-{n // per_sheet + 1:02d}.png"
        sheet.save(dst)
        out.append(str(dst))
    return out


# --------------------------------------------------------------------------------------------------------------------
# Commands
# --------------------------------------------------------------------------------------------------------------------
def load_registry() -> dict:
    try:
        return json.loads(REGISTRY.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}


def read_profile(path: Path, index: int = 0) -> tuple[str, str]:
    """Read (account, password) from a key-value profile or markdown accounts file (0-based entry index)."""
    if index < 0:
        return "", ""
    accounts = REALM_ACCOUNTS.read_accounts(path)
    if index < len(accounts):
        entry = accounts[index]
        return entry.account, entry.password
    return "", ""


def clean_env() -> dict:
    # Keep explicit game data locations. Each run supplies its own caches and drivers, and gpu_run owns the lock.
    data = {"D2R_GAME", "D2R_CLASSIC_DIR", "D2R_CLASSIC_ITEMSTATCOST"}
    return {k: v for k, v in os.environ.items() if not k.startswith("D2R_") or (k in data and v)}


# With the build_slots setting, each gate build waits for a host-wide slot of that wrapper
# (`<wrapper> run --job release-gate -- <command...>`). Without it the gate builds directly.
BUILD_SLOTS = LAYOUT.path("build_slots") if LAYOUT.setting("build_slots") else None


def build(wt: Path, target: Path, log: Path, jobs: int) -> int:
    if BUILD_SLOTS is not None and not BUILD_SLOTS.is_file():
        print("release_gate: the build slot wrapper is missing. Fix D2R_BUILD_SLOTS_PY or leave it empty.")
        return 2
    env = clean_env() | {"CARGO_INCREMENTAL": "0", "CARGO_NET_OFFLINE": "true"}
    slot = [sys.executable, "-I", str(BUILD_SLOTS), "run", "--job", "release-gate", "--"] if BUILD_SLOTS else []
    with open(log, "w", encoding="utf-8") as f:
        # The shader translator is a separate GPL program; the gate stages the copy built from the same sources, not
        # the companions one: from its public repository dxbc-shader-translator at the client's pin
        # (translator-source.toml, translator-public-sync), for older client revisions from the engine workspace.
        tws = LAYOUT.TRANSLATOR_REPO if LAYOUT.translator_pin(wt / "d2r-client") else "d2r-engine"
        for ws, args in (("d2r-client", ["--bin", "d2r-client", "--features", "world"]),
                         ("d2r-client", ["-p", "d2r-realm", "--bin", "d2r-realm"]),
                         (tws, ["-p", "dxbc-shader-translator", "--bin", "dxbc-shader-translator"])):
            cmd = ["cargo", TOOLCHAIN, "build", "--locked", "--offline", "--jobs", str(jobs), "--target-dir", str(target),
                   "--release", "--message-format=short", *args]
            f.write(f"$ (in {ws}) {' '.join(cmd)}\n")
            f.flush()
            rc = subprocess.call(slot + cmd, cwd=wt / ws, env=env, stdout=f, stderr=subprocess.STDOUT,
                                 creationflags=getattr(subprocess, "BELOW_NORMAL_PRIORITY_CLASS", 0))  # children inherit it
            f.write(f"exit {rc} {utc()}\n")
            if rc:
                return rc
    return 0


def profile_character(path: Path, index: int = 0) -> str:
    if index >= 0:
        accounts = REALM_ACCOUNTS.read_accounts(path)
        if index < len(accounts) and accounts[index].character:
            return accounts[index].character
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        m = re.match(r"\s*character\s*[:=]\s*(.*?)\s*$", raw)
        if m:
            return m[1]
    return ""


def _strip_credential_env(env: dict[str, str]) -> dict[str, str]:
    prefixes = (REALM_ACCOUNTS.ACCOUNT_ENV, REALM_ACCOUNTS.PASSWORD_ENV, REALM_ACCOUNTS.CHARACTER_ENV)
    return {k: v for k, v in env.items() if not any(k == p or k.startswith(p + "_") for p in prefixes)}


def feed(argv: list[str]) -> int:
    """`release_gate.py feed (<profile>|--env) [--account-index N] -- <client> args...` (internal, the gpu_run child
    of leg f): starts the client and writes the account and password lines to its stdin (`realm --credentials-stdin`),
    so the password stays off the command line, the child environment and the disk."""
    usage = "release_gate feed: usage feed (<profile>|--env) [--account-index N] -- <client> args..."
    if "--" not in argv:
        print(usage)
        return 2
    sep = argv.index("--")
    head, cmd = argv[:sep], argv[sep + 1:]
    if not head or not cmd:
        print(usage)
        return 2
    source, rest = head[0], head[1:]
    account_index = 1
    if rest:
        if len(rest) == 2 and rest[0] == "--account-index":
            try:
                account_index = positive_index(rest[1])
            except argparse.ArgumentTypeError:
                print(usage)
                return 2
        else:
            print(usage)
            return 2
    idx = account_index - 1
    child_env = None
    if source == "--env":
        try:
            entry = REALM_ACCOUNTS.env_account(idx)
        except ValueError:
            print("release_gate feed: incomplete realm credentials in environment", flush=True)
            return 2
        if entry is None:
            print("release_gate feed: no realm credentials in environment", flush=True)
            return 2
        acct, pwd = entry.account, entry.password
        child_env = _strip_credential_env(dict(os.environ))
    else:
        try:
            acct, pwd = read_profile(Path(source), index=idx)
        except OSError:
            print(f"release_gate feed: profile {source} is unreadable", flush=True)
            return 2
        if not acct or not pwd:
            print(f"release_gate feed: profile {source} has no account/password", flush=True)
            return 2
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, env=child_env)
    try:
        p.stdin.write(f"{acct}\n{pwd}\n".encode())
        p.stdin.close()
    except OSError:
        pass  # the client ended before reading; its exit code says why
    return p.wait()


def frontend_leg(a: argparse.Namespace, stage: Path, run: Path, frames: Path, log: Path, commit: str, client_sha: str,
                 *, profile_path: Path | None = None, env_creds: tuple[str, str] | None = None,
                 character: str = "") -> int:
    """Leg f (frontend, see FRONTEND_MILESTONES): the staged client through the realm front end, its own cold
    caches (a player's first start), one gpu_run launch."""
    exe = stage / "d2r-client.exe"
    caches = {k: run / f"frontend-{k}" for k in ("game-cache", "prepared-cache", "translated-cache")}
    for p in caches.values():
        p.mkdir()
    env = clean_env() | {
        "D2R_GAME_FILES": str(caches["game-cache"]),
        "D2R_PREPARED_DIR": str(caches["prepared-cache"]),
        "D2R_TRANSLATED": str(caches["translated-cache"]),
    }
    account_index = getattr(a, "account_index", 1)
    resolved_profile = resolve_profile_path(a.profile) if profile_path is None else profile_path
    try:
        with open(log, "w", encoding="utf-8", errors="replace") as f:
            f.write(f"release_gate leg {FRONTEND_LEG} {commit} client_sha256 {client_sha} shadow {FRONTEND_SHADOW} start {utc()}\n")
            f.flush()
            prc = subprocess.call([str(exe), "prepare-casts"], cwd=stage, env=env, stdout=f, stderr=subprocess.STDOUT)
            f.write(f"release_gate leg {FRONTEND_LEG}: prepare-casts exit {prc}\n")
            if prc:
                return prc
            loop_char = character
            if not loop_char and env_creds is None and resolved_profile.is_file():
                loop_char = profile_character(resolved_profile, index=account_index - 1)
            env |= {
                "MSYS_NO_PATHCONV": "1",
                # As Play.cmd: the realm window is the checked window (leased app device).
                "D2R_CLIENT_CHECKED_WINDOW": "1",
                "D2R_REALM_LOOP": str(frames),
                "D2R_REALM_LOOP_SINGLE": "1",
                "D2R_REALM_LOOP_CHAR": loop_char,
                "D2R_SHADOW_QUALITY": str(FRONTEND_SHADOW),
                "D2R_WINDOW_SIZE": "1920x1080",
                # As the launcher's in-window start (d2r-realm launch.rs `in_window`).
                "D2R_PACKET_HEADERS": "1",
                "RUST_BACKTRACE": "1",
            }
            if env_creds is not None:
                env[REALM_ACCOUNTS.ACCOUNT_ENV] = env_creds[0]
                env[REALM_ACCOUNTS.PASSWORD_ENV] = env_creds[1]
                feed_args = ["--env"]
            else:
                feed_args = [str(resolved_profile)]
                if account_index != 1:
                    feed_args += ["--account-index", str(account_index)]
            cmd = [sys.executable, "-I", str(GPU_RUN), a.gpu_job, "--cap", str(a.cap), "--stop-env", "--",
                   sys.executable, "-I", str(Path(__file__).resolve()), "feed", *feed_args, "--",
                   str(exe), "realm", *realm_args(a), "--credentials-stdin", "--test-drivers"]
            f.flush()
            return subprocess.call(cmd, cwd=stage, env=env, stdout=f, stderr=subprocess.STDOUT)
    finally:
        for p in caches.values():
            shutil.rmtree(p, ignore_errors=True)


# --------------------------------------------------------------------------------------------------------------------
# Leg s: the packaged d2-server.exe
# --------------------------------------------------------------------------------------------------------------------
# Every playtest ZIP ships d2-server.exe from the server stage (scripts/package_server.py fetch;
# default <target-dir>/../d2-server-stage, the packager's default too). Leg s starts that exe on a loopback port against
# the installed game, waits for its ready line and stops it orderly; the verdict records its SHA-256 and revisions,
# and packaging refuses a server the verdict did not test (`check --server-sha256`). No GPU: no gpu_run, no GPU lock.
# The d2-server contract follows `serve-tcpip` in src/main.rs and `announce` in the d2-server-game crate's host.rs.
#   d2-server.exe serve-tcpip -ip 127.0.0.1:0 --data-dir "<game folder>" [--data d2r] --exit-on-input-end
#   `--data d2r` for a D2R install (.build.info), omitted for a classic one. The ready line is exactly
#   `listening on <addr>:<port>` on stdout, after the tables and the world (d2r converts the tables first, so up to
#   SERVER_READY_TIMEOUT_S). stdin stays a held pipe; closing it is the orderly stop: with no clients the host exits 0
#   at once. d2r mode refuses an unchecked D2R build (a non-zero exit, a real gate failure); the gate never passes
#   --d2r-unverified-build or --mod-dir, binds only loopback (port 0: the system's free port, never 4000), never sends
#   Ctrl-C or CTRL_BREAK (the server runs in its own process group) and connects no client. The game folder is read
#   only. A kill is the timeout fallback only, and the leg then fails.
SERVER_LEG = "s"
SERVER_EXE = "d2-server.exe"
SERVER_LISTEN = "127.0.0.1:0"
SERVER_LOOPBACK = "127.0.0.1"
SERVER_GAME_PORT = 4000  # the TCP/IP game port of real games: the gate must never take it
SERVER_READY_RE = re.compile(r"listening on (?P<host>\S+):(?P<port>\d+)")
SERVER_READY_TIMEOUT_S = 120
SERVER_STOP_TIMEOUT_S = 30  # after stdin closes; with no clients the exit is immediate
SERVER_KILL_GRACE_S = 10  # a ready timeout first closes stdin, then kills after this grace
# The installed game the server reads (as the engine's casc.rs: D2R_GAME, else the default install folder). The
# client's D2R_GAME_FILES is its extracted mirror, not an installation (no .build.info, no CASC Data).
DEFAULT_GAME = os.environ.get("D2R_GAME") or "C:/Program Files (x86)/Diablo II Resurrected"
SERVER_DATA_KINDS = ("auto", "d2r", "legacy")


def package_server_module():
    """scripts/package_server.py (the stage loader), shared with the packager when it is already loaded."""
    if "package_server" in sys.modules:
        return sys.modules["package_server"]
    spec = importlib.util.spec_from_file_location("package_server", Path(__file__).with_name("package_server.py"))
    mod = importlib.util.module_from_spec(spec)
    sys.modules["package_server"] = mod  # its package_licences uses dataclasses
    spec.loader.exec_module(mod)
    return mod


def server_data_kind(data_dir: Path, kind: str = "auto") -> str:
    """`d2r` for a D2R installation (.build.info), else `legacy`; an explicit kind wins."""
    if kind not in SERVER_DATA_KINDS:
        raise ValueError(f"server data kind {kind!r} is not one of {SERVER_DATA_KINDS}")
    if kind != "auto":
        return kind
    return "d2r" if (data_dir / ".build.info").is_file() else "legacy"


def server_command(exe: Path, data_dir: Path, kind: str) -> list[str]:
    """The leg's d2-server command line (the contract above): loopback, port 0, `--data d2r` only for D2R."""
    return [str(exe), "serve-tcpip", "-ip", SERVER_LISTEN, "--data-dir", str(data_dir),
            *(["--data", "d2r"] if kind == "d2r" else []), "--exit-on-input-end"]


def run_server(cmd: list[str], log: Path, cwd: Path, ready_timeout: float = SERVER_READY_TIMEOUT_S,
               stop_timeout: float = SERVER_STOP_TIMEOUT_S, kill_grace: float = SERVER_KILL_GRACE_S,
               env: dict | None = None) -> dict:
    """Starts `cmd` with a held stdin pipe, reads its merged stdout/stderr continuously into `log` (each line with its
    time since the start), waits for the ready line, checks the address, then closes stdin and waits for the exit.
    Returns the run's record; `failure` is None only for a ready line on loopback (not port 4000) and exit 0 after
    stdin closed. A kill happens only after a timeout and always fails."""
    rec = {"command": cmd, "ready_s": None, "addr": None, "port": None, "exit_code": None, "stop_s": None,
           "killed": False, "failure": None, "output_lines": 0}
    t0 = time.monotonic()
    lock = threading.Lock()
    ready = threading.Event()
    with open(log, "w", encoding="utf-8", errors="replace") as f:
        def note(text: str) -> None:
            with lock:
                f.write(f"release_gate leg {SERVER_LEG} [{time.monotonic() - t0:8.3f}] {text}\n")
                f.flush()

        note(f"start {utc()}: {subprocess.list2cmdline(cmd)}")
        try:
            # Its own process group: a Ctrl-C in the gate's console never reaches the server (no console signals).
            p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, creationflags=getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0))
        except OSError as e:
            rec["failure"] = f"could not start {cmd[0]}: {e}"
            note(rec["failure"])
            return rec

        def reader() -> None:
            for raw in p.stdout:
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                with lock:
                    rec["output_lines"] += 1
                    f.write(f"[{time.monotonic() - t0:8.3f}] {line}\n")
                    f.flush()
                m = SERVER_READY_RE.fullmatch(line.strip())
                if m and not ready.is_set():
                    rec.update(ready_s=round(time.monotonic() - t0, 3), addr=m["host"], port=int(m["port"]))
                    ready.set()

        th = threading.Thread(target=reader, daemon=True)
        th.start()

        def stop(wait_s: float) -> None:
            """Closes stdin (the orderly stop) and waits; kills only when the wait runs out."""
            t1 = time.monotonic()
            try:
                p.stdin.close()
            except OSError:
                pass
            try:
                rec["exit_code"] = p.wait(wait_s)
                rec["stop_s"] = round(time.monotonic() - t1, 3)
            except subprocess.TimeoutExpired:
                rec["killed"] = True
                p.kill()
                rec["exit_code"] = p.wait()
                note(f"killed: no exit within {wait_s:g} s after stdin closed")

        try:
            deadline = t0 + ready_timeout
            while not ready.is_set() and p.poll() is None and time.monotonic() < deadline:
                ready.wait(0.05)
            if not ready.is_set() and p.poll() is not None:
                th.join(5)  # the reader may still hold the last lines (the ready line among them)
            if ready.is_set():
                if p.poll() is not None:
                    rec["exit_code"] = p.returncode
                    rec["failure"] = f"exited with code {p.returncode} after the ready line, before the orderly stop"
                else:
                    stop(stop_timeout)
                    problems = []
                    if rec["addr"] != SERVER_LOOPBACK:
                        problems.append(f"listened on {rec['addr']}, not the loopback {SERVER_LOOPBACK}")
                    if rec["port"] in (0, SERVER_GAME_PORT) or not 0 < rec["port"] < 65536:
                        problems.append(f"listened on port {rec['port']} (want a free port, never {SERVER_GAME_PORT})")
                    if rec["killed"]:
                        problems.append(f"no exit within {stop_timeout:g} s after stdin closed (killed)")
                    elif rec["exit_code"] != 0:
                        problems.append(f"exit code {rec['exit_code']} after stdin closed (want 0)")
                    rec["failure"] = "; ".join(problems) or None
            elif p.poll() is not None:
                rec["exit_code"] = p.returncode
                rec["failure"] = f"exited with code {p.returncode} before the ready line `listening on <addr>:<port>`"
            else:
                stop(kill_grace)
                rec["failure"] = (f"no ready line `listening on <addr>:<port>` within {ready_timeout:g} s"
                                  + (" (killed)" if rec["killed"] else f" (exit {rec['exit_code']} after stdin closed)"))
        finally:
            if p.poll() is None:  # an exception in the gate itself: the same orderly stop, kill as the fallback
                stop(kill_grace)
                rec["failure"] = rec["failure"] or "the gate was interrupted"
            th.join(5)
            note(f"exit {rec['exit_code']} ready_s {rec['ready_s']} addr {rec['addr']}:{rec['port']} stop_s {rec['stop_s']} "
                 f"killed {rec['killed']} {'PASS' if rec['failure'] is None else 'FAIL: ' + rec['failure']} {utc()}")
    return rec


# The warm server (tcpip-warm-server; d2-server 00d5ff9 README "serve-control", protocol 1). The client keeps one
# `serve-control` process for its whole session and hosts every TCP/IP game on it, so the leg smoke-tests exactly that:
#   d2-server.exe serve-control --data-dir "<game folder>" [--data d2r]
#   stdout: JSON event lines only; stdin: JSON command lines; stderr: the log. `ready {protocol: 1, ...}` after the
#   data; `host {id, listen: 127.0.0.1:0, seats: 1, game_seed: null, game: {...}}` -> `game`, `listening {id, addr}`;
#   `stop-host {id}` -> `host-ended {id, reason}`; `shutdown` with a game running -> `host-ended`, `bye`, exit 0.
#   Unknown events and fields are ignored (a later server may add them within protocol 1). The same loopback-only,
#   no-signal, no-client rules as above; a kill is the timeout fallback only and fails the leg.
CONTROL_PROTOCOL = 1
CONTROL_STEP_TIMEOUT_S = 30  # host -> listening and stop -> host-ended (Linux 0.1-0.3 s)


def control_command(exe: Path, data_dir: Path, kind: str) -> list[str]:
    """The warm server's command line: `--data d2r` only for D2R (as server_command)."""
    return [str(exe), "serve-control", "--data-dir", str(data_dir), *(["--data", "d2r"] if kind == "d2r" else [])]


def control_host(id_: str, name: str) -> dict:
    return {"cmd": "host", "id": id_, "listen": SERVER_LISTEN, "seats": 1, "game_seed": None,
            "game": {"name": name, "difficulty": "normal", "hardcore": False, "classic": False}}


def run_server_control(cmd: list[str], log: Path, cwd: Path, ready_timeout: float = SERVER_READY_TIMEOUT_S,
                       step_timeout: float = CONTROL_STEP_TIMEOUT_S, stop_timeout: float = SERVER_STOP_TIMEOUT_S,
                       kill_grace: float = SERVER_KILL_GRACE_S, env: dict | None = None) -> dict:
    """The warm-server smoke: ready, host / listening / stop-host / host-ended, host again, shutdown with the game
    running (host-ended, bye, exit 0). Every event, command and log line goes to `log` with its time since the start.
    Returns the run's record; `failure` is None only when every step answered in time with the expected events."""
    rec: dict = {"command": cmd, "ready_s": None, "protocol": None, "server": None, "data": None, "data_build": None,
                 "load_ms": None, "games": [], "shutdown_s": None, "bye": False, "exit_code": None, "killed": False,
                 "unknown_events": 0, "failure": None}
    t0 = time.monotonic()
    cond = threading.Condition()
    events: list[tuple[float, dict]] = []
    with open(log, "w", encoding="utf-8", errors="replace") as f:
        def note(text: str) -> None:
            with cond:
                f.write(f"release_gate leg {SERVER_LEG} warm [{time.monotonic() - t0:8.3f}] {text}\n")
                f.flush()

        note(f"start {utc()}: {subprocess.list2cmdline(cmd)}")
        try:
            p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 creationflags=getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0))
        except OSError as e:
            rec["failure"] = f"could not start {cmd[0]}: {e}"
            note(rec["failure"])
            return rec

        def read_events() -> None:
            for raw in p.stdout:
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                t = time.monotonic() - t0
                try:
                    ev = json.loads(line)
                    if not isinstance(ev, dict) or not isinstance(ev.get("event"), str):
                        raise ValueError("no event")
                except ValueError:
                    ev = {"event": "?bad-line", "line": line}
                with cond:
                    f.write(f"[{t:8.3f}] event {line}\n")
                    f.flush()
                    events.append((t, ev))
                    cond.notify_all()
            with cond:
                events.append((time.monotonic() - t0, {"event": "?eof"}))
                cond.notify_all()

        def read_log() -> None:
            for raw in p.stderr:
                with cond:
                    f.write(f"[{time.monotonic() - t0:8.3f}] log {raw.decode('utf-8', 'replace').rstrip()}\n")
                    f.flush()

        threads = [threading.Thread(target=read_events, daemon=True), threading.Thread(target=read_log, daemon=True)]
        for th in threads:
            th.start()
        seen = [0]

        def wait(pred, timeout: float):
            """The next event (after the last one waited for) that satisfies pred, or an error/eof/timeout: (t, ev)."""
            deadline = time.monotonic() + timeout
            with cond:
                while True:
                    while seen[0] < len(events):
                        t, ev = events[seen[0]]
                        seen[0] += 1
                        if pred(ev):
                            return t, ev
                        if ev["event"] in ("error", "?eof", "?bad-line"):
                            return t, ev
                    left = deadline - time.monotonic()
                    if left <= 0:
                        return None, None
                    cond.wait(min(left, 0.05))

        def send(obj: dict) -> float:
            line = json.dumps(obj, separators=(",", ":"))
            note(f"command {line}")
            p.stdin.write((line + "\n").encode())
            p.stdin.flush()
            return time.monotonic() - t0

        def expect(what: str, pred, timeout: float):
            t, ev = wait(pred, timeout)
            if ev is None:
                raise RuntimeError(f"no {what} within {timeout:g} s")
            if not pred(ev):
                raise RuntimeError(f"{ev['event']} instead of {what}: {json.dumps(ev)[:300]}")
            return t, ev

        def is_(kind: str, id_: str | None = None):
            return lambda ev: ev.get("event") == kind and (id_ is None or ev.get("id") == id_)

        def host(n: int) -> dict:
            gid = f"gate-{n}"
            t_send = send(control_host(gid, f"GateS{n}"))
            t, ev = expect(f"listening of {gid}", is_("listening", gid), step_timeout)
            host_, _, port = str(ev.get("addr")).rpartition(":")
            game = {"id": gid, "addr": ev.get("addr"), "host_to_listening_s": round(t - t_send, 3)}
            if host_ != SERVER_LOOPBACK:
                raise RuntimeError(f"{gid} listened on {ev.get('addr')}, not the loopback {SERVER_LOOPBACK}")
            if not port.isascii() or not port.isdigit() or not 1 <= int(port) <= 65535 or int(port) == SERVER_GAME_PORT:
                raise RuntimeError(f"{gid} listened on port {port} (want a free port, never {SERVER_GAME_PORT})")
            rec["games"].append(game)
            return game

        try:
            try:
                _, ready = expect("ready", is_("ready"), ready_timeout)
                rec |= {"ready_s": round(time.monotonic() - t0, 3), "protocol": ready.get("protocol"), "server": ready.get("server"),
                        "data": ready.get("data"), "data_build": ready.get("data_build"), "load_ms": ready.get("load_ms")}
                protocol = ready.get("protocol")
                if type(protocol) is not int or protocol != CONTROL_PROTOCOL:
                    shown = protocol if type(protocol) is int else "invalid"
                    raise RuntimeError(f"control protocol {shown}, the client speaks {CONTROL_PROTOCOL}")
                first = host(1)
                t_stop = send({"cmd": "stop-host", "id": "gate-1"})
                t, ev = expect("host-ended of gate-1", is_("host-ended", "gate-1"), step_timeout)
                first |= {"stop_to_host_ended_s": round(t - t_stop, 3), "ended": ev.get("reason")}
                if first["ended"] != "stopped":
                    raise RuntimeError(f"gate-1 ended with {first['ended']!r} after stop-host")
                second = host(2)
                t_shut = send({"cmd": "shutdown"})
                t, ev = expect("host-ended of gate-2 at shutdown", is_("host-ended", "gate-2"), stop_timeout)
                second["ended"] = ev.get("reason")
                if second["ended"] != "stopped":
                    raise RuntimeError(f"gate-2 ended with {second['ended']!r} at shutdown")
                t, ev = expect("bye", is_("bye"), stop_timeout)
                rec |= {"bye": True, "shutdown_s": round(t - t_shut, 3)}
                try:
                    p.stdin.close()
                except OSError:
                    pass
                try:
                    rec["exit_code"] = p.wait(stop_timeout)
                except subprocess.TimeoutExpired:
                    raise RuntimeError(f"no exit within {stop_timeout:g} s after bye") from None
                if rec["exit_code"] != 0:
                    raise RuntimeError(f"exit code {rec['exit_code']} after bye (want 0)")
            except RuntimeError as e:
                rec["failure"] = str(e)
            except OSError as e:  # a command could not be written: the process is gone
                rec["failure"] = f"the server's stdin broke: {e}"
        finally:
            if p.poll() is None:  # a failed step or an exception: the orderly stop (stdin closed), kill as the fallback
                try:
                    p.stdin.close()
                except OSError:
                    pass
                try:
                    rec["exit_code"] = p.wait(kill_grace)
                except subprocess.TimeoutExpired:
                    rec["killed"] = True
                    p.kill()
                    rec["exit_code"] = p.wait()
                    note(f"killed: no exit within {kill_grace:g} s after stdin closed")
                rec["failure"] = rec["failure"] or "the gate was interrupted"
            elif rec["exit_code"] is None:
                rec["exit_code"] = p.returncode
            for th in threads:
                th.join(5)
            known = {"ready", "listening", "game", "player", "save", "host-ended", "error", "status", "bye", "?eof"}
            rec["unknown_events"] = sum(1 for _, ev in events if ev["event"] not in known)
            note(f"exit {rec['exit_code']} ready_s {rec['ready_s']} server {rec['server']} games {rec['games']} bye {rec['bye']} "
                 f"killed {rec['killed']} {'PASS' if rec['failure'] is None else 'FAIL: ' + rec['failure']} {utc()}")
    return rec


def server_leg(stage_dir: Path, data_dir: Path, kind: str, bin_dir: Path, log: Path, want_rev: str | None = None,
               ready_timeout: float = SERVER_READY_TIMEOUT_S, runner=run_server, warm_runner=run_server_control) -> dict:
    """Leg s: loads and verifies the server stage (package_server.load_stage), stages its d2-server.exe into `bin_dir`
    (the gate's staged package), runs it (`runner`, run_server; tests pass a fake) and returns the verdict's `server`
    record: result, the exe's SHA-256, size and revisions, the data folder and kind, and the run."""
    ps = package_server_module()
    rec: dict = {"leg": SERVER_LEG, "result": "fail", "stage": str(stage_dir), "data_dir": str(data_dir), "log": str(log),
                 "started_utc": utc()}
    try:
        manifest, exe, _files = ps.load_stage(stage_dir, want_rev)
    except SystemExit as e:
        rec["failure"] = f"server stage: {e}"
        return rec
    rec |= {"revision": manifest["revision"], "built_utc": manifest["built_utc"], "sources": manifest["sources"],
            "sha256": manifest["exe"]["sha256"], "bytes": manifest["exe"]["bytes"],
            "stage_json_sha256": hashlib.sha256((stage_dir / ps.STAGE_JSON).read_bytes()).hexdigest()}
    if not data_dir.is_dir():
        rec["failure"] = f"the game folder {data_dir} does not exist (--server-data-dir: the installed game)"
        return rec
    try:
        kind = server_data_kind(data_dir, kind)
    except ValueError as e:
        rec["failure"] = str(e)
        return rec
    bin_dir.mkdir(parents=True, exist_ok=True)
    staged = bin_dir / SERVER_EXE
    staged.write_bytes(exe)
    rec |= {"exe": str(staged), "data": kind}
    if sha256(staged) != rec["sha256"]:
        rec["failure"] = f"the staged {staged} is not the stage's d2-server.exe"
        return rec
    run = runner(server_command(staged, data_dir, kind), log, log.parent, ready_timeout=ready_timeout, env=clean_env())
    rec |= {k: v for k, v in run.items() if k != "failure"}
    # the warm server the client keeps (tcpip-warm-server), on its own log beside the one-shot run's
    warm_log = log.with_name(log.stem + "-warm" + log.suffix)
    warm = warm_runner(control_command(staged, data_dir, kind), warm_log, log.parent, ready_timeout=ready_timeout, env=clean_env())
    rec["warm"] = warm | {"log": str(warm_log)}
    after = sha256(staged)
    rec["finished_utc"] = utc()
    rec["failure"] = "; ".join(filter(None, [run["failure"], warm["failure"] and f"warm server: {warm['failure']}"])) or None
    if after != rec["sha256"]:
        rec["failure"] = "; ".join(filter(None, [rec["failure"], f"{staged} changed during the run (sha256 {after})"]))
    rec["result"] = "pass" if rec["failure"] is None else "fail"
    return rec


def apply_server(verdict: dict, record: dict | None) -> dict:
    """Folds leg s into a verdict: no record is a coverage failure (the packaged server untested), a failed record a
    hard `server-smoke` failure. The verdict's `server` holds the record; `result` is recomputed."""
    if record is None:
        verdict["coverage_failures"].insert(0, f"leg {SERVER_LEG} (d2-server.exe) was not run: the packaged server is not covered")
    else:
        verdict["server"] = record
        if record.get("result") != "pass":
            verdict["hard_failures"].append({"rule": "server-smoke", "scenario": f"leg {SERVER_LEG}", "line": None,
                                             "text": str(record.get("failure"))[:400]})
            verdict["rule_counts"]["server-smoke"] = verdict["rule_counts"].get("server-smoke", 0) + 1
    verdict["result"] = "pass" if verdict["result"] == "pass" and not verdict["hard_failures"] and not verdict["coverage_failures"] else "fail"
    return verdict


def server_summary(rec: dict) -> str:
    if rec.get("result") != "pass" or rec.get("failure"):
        return f"leg {SERVER_LEG} FAIL: see private server log"
    warm = rec.get("warm") or {}
    games = ", ".join(f"{g.get('id')} {g.get('host_to_listening_s')} s" for g in warm.get("games", []))
    return (f"leg {SERVER_LEG} {rec.get('result', '?').upper()}: d2-server {str(rec.get('revision'))[:12]} sha256 "
            f"{rec.get('sha256')} data {rec.get('data')} listen {rec.get('addr')}:{rec.get('port')} ready {rec.get('ready_s')} s "
            f"exit {rec.get('exit_code')} stop {rec.get('stop_s')} s; warm ready {warm.get('ready_s')} s protocol "
            f"{warm.get('protocol')} hosts [{games}] bye {warm.get('bye')} exit {warm.get('exit_code')}")


def native_violations(wt: Path) -> list[dict]:
    """deps 1209: scripts/native_deps_guard.py on the tree (no native C/C++ build pieces may come back)."""
    path = Path(__file__).with_name("native_deps_guard.py")
    if not path.is_file():
        print(f"release_gate: {path} is missing (merge deps b1c7392bc first)")
        return [{"rule": "guard-missing", "path": str(path), "detail": "native_deps_guard.py not found"}]
    spec = importlib.util.spec_from_file_location("native_deps_guard", path)
    ndg = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ndg)
    vs = ndg.check(wt)
    ndg.report(vs, "release_gate: native deps")
    # Reject Bevy dependencies and Rust imports in the product workspaces.
    bpath = Path(__file__).with_name("bevy_guard.py")
    if not bpath.is_file():
        print(f"release_gate: {bpath} is missing (merge nobevy/remove first)")
        return vs + [{"rule": "guard-missing", "path": str(bpath), "detail": "bevy_guard.py not found"}]
    spec = importlib.util.spec_from_file_location("bevy_guard", bpath)
    bg = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(bg)
    bvs = bg.check(wt)
    bg.report(bvs, "release_gate: bevy")
    return vs + bvs


def gpu_runner_problem(legs: str) -> str | None:
    """Every leg but the server leg runs under the host GPU runner (the gpu_run setting)."""
    if set(legs) - {SERVER_LEG} and not (LAYOUT.setting("gpu_run") and GPU_RUN.is_file()):
        return "set D2R_GPU_RUN_PY (the gpu_run setting) to the host GPU runner script"
    return None


def cmd_run(a: argparse.Namespace) -> int:
    wt = Path(a.worktree)
    problem = gpu_runner_problem(a.legs or SERVER_LEG + FRONTEND_LEG + "".join(LEGS))
    if problem:
        print(f"release_gate: {problem}")
        return 2
    # The layout root: the commit is d2r-client's; the sources are every revision the build is
    # made of (the pinned siblings and the fork commits of the lock files, tools/d2layout.py).
    if not LAYOUT.is_repo(wt / "d2r-client"):
        print(f"release_gate: {wt} is not a layout root (no d2r-client checkout)")
        return 2
    head = wt / "d2r-client"
    src = LAYOUT.sources("d2r-client", wt)
    commit = src["repos"]["d2r-client"]["head"]
    revisions = {name: e["head"] for name, e in src["repos"].items()}
    sources = LAYOUT.flat(src)
    dirty = "\n".join(f"{name}: {line}" for name in src["repos"] for line in LAYOUT.dirty(wt / name))
    if dirty and not a.allow_dirty:
        print(f"release_gate: worktree {wt} is not clean; a verdict must describe a commit:\n{dirty}")
        return 2
    mismatched = [p for p in src["problems"] if "has tracked changes" not in p]
    if mismatched:
        print("release_gate: the layout does not describe one release:\n  " + "\n  ".join(mismatched))
        return 2
    comp = Path(a.companions) if a.companions else Path(a.target_dir).parent / "runtime"
    try:
        gateway_files = gateway.load(comp, a.gateway_rev, a.gateway_sha256, client=head)
    except ValueError as exc:
        print(f"release_gate: {exc}")
        return 2
    if native_violations(wt):
        print(f"release_gate: FAIL for {commit}: native dependency / Bevy guard (see above); no launch")
        return 1
    branch = git(head, "rev-parse", "--abbrev-ref", "HEAD")
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    root = Path(a.out_root) / commit
    run = root / f"run-{stamp}"
    run.mkdir(parents=True, exist_ok=True)
    print(f"release_gate: commit {commit} ({branch}) -> {run}")
    rel = Path(a.target_dir) / "x86_64-pc-windows-msvc/release"
    if not a.skip_build:
        rc = build(wt, Path(a.target_dir), run / "build.log", a.jobs)
        print(f"release_gate: build exit {rc}")
        if rc:
            return 2
    for exe in ("d2r-client.exe", "d2r-realm.exe"):
        if not (rel / exe).is_file():
            print(f"release_gate: {rel / exe} missing")
            return 2
    # Binaries of an external build: its build.json must name this layout's revisions.
    build_json = Path(a.target_dir).parent / "build.json"
    if a.skip_build and build_json.is_file():
        try:
            build_record = json.loads(build_json.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
            gateway.check_build(build_record, a.gateway_rev, a.gateway_sha256)
        except (OSError, ValueError):
            print("release_gate: invalid build record or mismatched gateway")
            return 2
        built = build_record["revisions"]
        wrong = [f"{k} built {str(built.get(k))[:12]} != layout {v[:12]}" for k, v in revisions.items() if built.get(k) != v]
        if wrong:
            print(f"release_gate: {build_json} is a build of other revisions: " + ", ".join(wrong))
            return 2
    # Stage
    stage = run / "bin"
    stage.mkdir()
    for name, data in gateway_files.items():
        (stage / name).write_bytes(data)
    for name in ("d2r-client.exe", "d2r-realm.exe"):
        shutil.copy2(rel / name, stage / name)
    translator = rel / "dxbc-shader-translator.exe"
    if not translator.is_file():
        if not a.skip_build:
            print(f"release_gate: {translator} missing after the build")
            return 2
        translator = comp / "dxbc-shader-translator.exe"
        print(f"release_gate: --skip-build and no built translator; staging the companions copy {translator}")
    shutil.copy2(translator, stage / "dxbc-shader-translator.exe")
    try:
        dxcompiler_sha = stage_dxcompiler(comp, stage)
    except OSError as e:
        print(f"release_gate: {e}")
        return 2
    shutil.copy2(companion_play_cmd(comp), stage / PLAY_CMD)
    stack = client_stack_problem((stage / "d2r-client.exe").read_bytes())
    if stack:
        print(f"release_gate: {rel / 'd2r-client.exe'}: {stack}")
        return 2
    print("release_gate: d2r-client.exe reserves the 64 MB main stack (link time; editbin is a no-op)")
    client_sha = sha256(stage / "d2r-client.exe")
    # The launcher logs the `source` lines (every sibling and fork revision of the build) next to the client revision.
    lines = [f"revision {commit}", f"client-sha256 {client_sha}", *LAYOUT.manifest_lines(src),
             f"source d2-gateway {a.gateway_rev}"]
    (stage / "d2r-realm.manifest").write_text("".join(f"{line}\n" for line in lines), encoding="utf-8")
    # The move script (a test driver) only arms for `play ... --test-drivers`, which the realm launcher never
    # appends. Play.cmd `--client` starts this wrapper instead. It lives in a subdirectory because the launcher checks
    # the manifest next to the client path (it then logs "Client revision unrecorded"), so it echoes the revision.
    drivers = stage / "drivers"
    drivers.mkdir()
    (drivers / "d2r-client.cmd").write_text(
        "@echo off\r\n"
        f"echo release_gate client revision {commit} client-sha256 {client_sha} (test drivers)\r\n"
        'cd /d "%~dp0.."\r\n'
        '"%~dp0..\\d2r-client.exe" %* --test-drivers\r\n'
        "exit /b %errorlevel%\r\n", encoding="ascii", newline="")
    route = run / "route.txt"
    route_text = build_route()
    route.write_text(route_text, encoding="utf-8")
    caches = {k: run / k for k in ("game-cache", "prepared-cache", "translated-cache")}
    for p in caches.values():
        p.mkdir()
    env = clean_env() | {
        "D2R_GAME_FILES": str(caches["game-cache"]),
        "D2R_PREPARED_DIR": str(caches["prepared-cache"]),
        "D2R_TRANSLATED": str(caches["translated-cache"]),
    }
    legs = a.legs or SERVER_LEG + FRONTEND_LEG + "".join(LEGS)
    gpu_legs = [lg for lg in legs if lg != SERVER_LEG]
    acct = pwd = character = ""
    profile_path = resolve_profile_path(a.profile)
    env_creds: tuple[str, str] | None = None
    if gpu_legs:  # leg s alone (`--legs s`) needs neither the cast cache nor the realm profile
        if getattr(a, "madwars", False):
            try:
                a.realm_host = REALM_ACCOUNTS.resolve_madwars_ipv4()
            except (RuntimeError, ValueError) as e:
                print(f"release_gate: {e}")
                return 2
        with open(run / "prepare.log", "w", encoding="utf-8") as f:
            prc = subprocess.call([str(stage / "d2r-client.exe"), "prepare-casts"], cwd=stage, env=env, stdout=f, stderr=subprocess.STDOUT)
        print(f"release_gate: prepare-casts exit {prc}")
        if prc:
            return 2
        idx = getattr(a, "account_index", 1) - 1
        override = None
        if not a.profile:
            try:
                override = REALM_ACCOUNTS.env_account(idx)
            except ValueError as e:
                print(f"release_gate: {e}")
                return 2
        if override is not None:
            acct, pwd, character = override.account, override.password, override.character
            env_creds = (acct, pwd)
        else:
            try:
                acct, pwd = read_profile(profile_path, index=idx)
            except OSError:
                print(f"release_gate: profile {profile_path} is unreadable")
                return 2
            if not acct or not pwd:
                print(f"release_gate: profile {profile_path} has no account/password")
                return 2
            character = profile_character(profile_path, index=idx)
    env |= {
        "MSYS_NO_PATHCONV": "1",
        "D2R_CLIENT_EXIT_AFTER_WORLD_S": str(a.cap - 10),
        "D2R_CLIENT_MOVE_SCRIPT": "steps",
        "D2R_MOVE_DEADLINE_MS": str(min(ROUTE_DEADLINE_MS, (a.cap - 40) * 1000)),
        "D2R_MOVE_STEP_TIMEOUT_MS": str(STEP_TIMEOUT_MS),
        "D2R_CLIENT_MOVE_SCRIPT_DUMP_MS": str(STRIP_MS),
        # The window publishes the roof-fade INSIDE boxes (`Roof` steps) only under the roof tour switch; a budget of
        # 0 on level 0 publishes them without touring anything (the cast script tour never runs here).
        "D2R_CLIENT_CAST_SCRIPT_ROOF_TOUR": "0:0",
        "D2R_WINDOW_SIZE": "1920x1080",
        "D2R_REALM_PASSWORD": pwd,
    }
    # One gpu_run launch per leg (each is capped at 480 s), the same staged build; the verdict analyzes the legs' logs
    # as one (each starts with its `release_gate leg` header). Leg s (the packaged d2-server.exe, no GPU and no GPU
    # lock) runs first, then leg f (the front end) on its own cold caches; legs a and b share theirs.
    started = utc()
    exits: dict[str, int] = {}
    leg_logs: dict[str, Path] = {}
    leg_frames: dict[str, Path] = {}
    server_rec = None
    for lg in legs:
        if lg == SERVER_LEG:
            server_rec = server_leg(Path(a.server_stage) if a.server_stage else Path(a.target_dir).parent / "d2-server-stage",
                                    Path(a.server_data_dir), a.server_data, stage, run / f"server-{lg}.log", a.server_rev,
                                    a.server_timeout)
            print(f"release_gate: {server_summary(server_rec)}")
            continue
        if lg == FRONTEND_LEG:
            frames = run / f"frames-{lg}"
            frames.mkdir()
            leg_frames[lg], leg_logs[lg] = frames, run / f"client-{lg}.log"
            exits[lg] = frontend_leg(a, stage, run, frames, leg_logs[lg], commit, client_sha,
                                     profile_path=profile_path, env_creds=env_creds, character=character)
            print(f"release_gate: leg {lg} (front end) gpu launch exit {exits[lg]}")
            continue
        leg_route = run / f"route-{lg}.txt"
        leg_route.write_text(route_leg(route_text, lg), encoding="utf-8")
        frames = run / f"frames-{lg}"
        frames.mkdir()
        leg_frames[lg] = frames
        lenv = env | {
            "D2R_MOVE_STEPS": str(leg_route),
            "D2R_CLIENT_MOVE_SCRIPT_DUMP": str(frames),
            "D2R_CLIENT_FRAME_DUMP_DIR": str(frames),
        }
        cmd = [sys.executable, "-I", str(GPU_RUN), a.gpu_job, "--cap", str(a.cap), "--stop-env", "--",
               "cmd.exe", "/d", "/c", "call", str(stage / PLAY_CMD), *realm_args(a), "--id", acct, "--charslot", str(a.charslot),
               "--client", str(drivers / "d2r-client.cmd")]
        log = run / f"client-{lg}.log"
        leg_logs[lg] = log
        with open(log, "w", encoding="utf-8", errors="replace") as f:
            f.write(f"release_gate leg {lg} {commit} client_sha256 {client_sha} start {utc()}\n")
            f.flush()
            exits[lg] = subprocess.call(cmd, cwd=stage, env=lenv, stdout=f, stderr=subprocess.STDOUT)
        print(f"release_gate: leg {lg} gpu launch exit {exits[lg]}")
    finished = utc()
    log = run / "client.log"
    log.write_text("".join(leg_logs[lg].read_text(encoding="utf-8", errors="replace") for lg in leg_logs), encoding="utf-8")
    verdict = analyze_log(log.read_text(encoding="utf-8"), route_text, load_registry(), legs=tuple(leg_logs))
    for lg, rc in exits.items():
        if rc not in (0, 75):
            verdict["hard_failures"].append({"rule": "client-exit", "scenario": f"leg {lg}", "line": None, "text": f"gpu_run / client exit code {rc}"})
            verdict["rule_counts"]["client-exit"] = verdict["rule_counts"].get("client-exit", 0) + 1
            verdict["result"] = "fail"
    rc = max(exits.values(), key=lambda c: c not in (0, 75)) if exits else 0
    apply_server(verdict, server_rec if SERVER_LEG in legs else None)
    verify_dxcompiler(verdict, stage, dxcompiler_sha)
    verify_gateway(verdict, stage, a.gateway_rev, a.gateway_sha256)
    if server_rec is not None:
        exits[SERVER_LEG] = server_rec.get("exit_code")
    sheets: list[str] = []
    shots: dict[str, str] = {}
    for lg, frames in leg_frames.items():
        sheets += contact_sheets(frames, run / f"sheets-{lg}")
        shots |= {m["name"]: str(p) for p in frames.glob("*-ui.png") if (m := SHOT_RE.match(p.name))}
        if lg == FRONTEND_LEG:  # the realm loop's own screenshots (01-select-initial.png, 02-select-return.png)
            shots |= {f"frontend.{p.stem}": str(p) for p in frames.glob("0*-select-*.png")}
    verdict["warnings"] += shot_size_warnings(shots)
    verdict.update({
        "schema": SCHEMA,
        "commit": commit,
        "branch": branch,
        "worktree": str(wt),
        "revisions": revisions,
        "sources": sources,
        "client_sha256": client_sha,
        "realm_sha256": sha256(stage / "d2r-realm.exe"),
        # The packager ships this translator and checks it against the verdict.
        "translator_sha256": sha256(stage / "dxbc-shader-translator.exe"),
        "started_utc": started,
        "finished_utc": finished,
        "exit_code": rc,
        "leg_exit_codes": exits,
        "legs": legs,
        "leg_logs": {lg: str(p) for lg, p in leg_logs.items()},
        "run_dir": str(run),
        "log": str(log),
        "route": str(route),
        "frames_dirs": {lg: str(p) for lg, p in leg_frames.items()},
        "contact_sheets": sheets,
        "inspect": [{"shot": s, "frame": shots.get(s), "check": c} for s, c in INSPECT],
        "registry": str(REGISTRY),
        "dirty_tree": bool(dirty),
    })
    for p in caches.values():  # cold caches are per run; keep the log, frames and verdict only
        shutil.rmtree(p, ignore_errors=True)
    text = json.dumps(verdict, indent=2) + "\n"
    (run / "verdict.json").write_text(text, encoding="utf-8")
    (root / "verdict.json").write_text(text, encoding="utf-8")
    summarize(verdict)
    return 0 if verdict["result"] == "pass" else 1


def summarize(v: dict) -> None:
    print(f"release_gate: {v['result'].upper()} commit {v.get('commit')} client {v.get('client_sha256', '')[:16]}")
    if v.get("server"):
        print(f"  {server_summary(v['server'])}")
    for rule, n in v["rule_counts"].items():
        if rule == "server-smoke":
            print(f"  HARD {rule} x{n} (see private server log)")
            continue
        first = next(f for f in v["hard_failures"] if f["rule"] == rule)
        print(f"  HARD {rule} x{n} (first: [{first['scenario']}] line {first['line']}: {first['text'][:160]})")
    for c in v["coverage_failures"]:
        print(f"  COVERAGE {c}")
    for s in v.get("contact_sheets", []):
        print(f"  sheet {s}")


def cmd_analyze(a: argparse.Namespace) -> int:
    v = analyze_log(Path(a.log).read_text(encoding="utf-8", errors="replace"), None, None if a.frontend else load_registry(),
                    frontend_only=a.frontend)
    if a.frames:
        v["contact_sheets"] = contact_sheets(Path(a.frames), Path(a.out).parent if a.out else Path(a.frames))
    if a.out:
        Path(a.out).write_text(json.dumps(v, indent=2) + "\n", encoding="utf-8")
    summarize(v)
    return 0 if v["result"] == "pass" else 1


def verdict_for(commit: str, out_root: Path) -> dict | None:
    p = out_root / commit / "verdict.json"
    try:
        verdict = json.loads(p.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
        return verdict if isinstance(verdict, dict) else None
    except (OSError, ValueError, RecursionError):
        return None


def _display_hex(value: object, size: int) -> str:
    """Only display complete hashes. Never use the diagnostic label for comparisons."""
    return value if isinstance(value, str) and re.fullmatch(rf"[0-9a-fA-F]{{{size}}}", value) else "unknown"


def check(commit: str, client_sha: str | None, out_root: Path = DEFAULT_OUT, server_sha: str | None = None,
          server_rev: str | None = None, *, dxcompiler_sha: str | None = None,
          gateway_rev: str | None = None, gateway_sha: str | None = None) -> tuple[bool, str]:
    """Check a passing commit and client verdict, optionally requiring the exact server, gateway and compiler."""
    label = _display_hex(commit, 40)
    v = verdict_for(commit, out_root)
    if v is None:
        return False, f"no release-gate verdict for {label} (verdict.json missing or unreadable)"
    if v.get("schema") != SCHEMA or v.get("commit") != commit:
        return False, f"verdict for {label} is malformed or for another commit"
    if v.get("dirty_tree"):
        return False, f"verdict for {label} was made from a dirty tree (--allow-dirty)"
    if v.get("result") != "pass":
        return False, f"release gate FAILED for {label}. Review rule_counts and coverage_failures in verdict.json."
    if client_sha and v.get("client_sha256") != client_sha:
        return False, "verdict client SHA-256 differs from the packaged client (rebuilt after the gate?)"
    if dxcompiler_sha is not None:
        if not re.fullmatch(r"[0-9a-fA-F]{64}", dxcompiler_sha):
            return False, "expected a full SHA-256 for dxcompiler.dll"
        if v.get("dxcompiler_sha256") != dxcompiler_sha.lower():
            return False, "verdict dxcompiler.dll SHA-256 differs from the required digest"
    if gateway_rev is not None or gateway_sha is not None:
        try:
            gateway.validate(gateway_rev, gateway_sha)
        except ValueError as exc:
            return False, str(exc)
        if v.get("gateway_rev") != gateway_rev or v.get("gateway_sha256") != gateway_sha:
            return False, "Gateway inputs differ from the release verdict"
    finished = v.get("finished_utc")
    timestamp = r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\+00:00"
    if not isinstance(finished, str) or not re.fullmatch(timestamp, finished):
        finished = "unknown"
    if server_sha:
        packaged = _display_hex(server_sha, 64)[:16]
        s = v.get("server")
        if not isinstance(s, dict):
            return False, (f"the verdict of {label} has no leg {SERVER_LEG} (d2-server.exe) record: the packaged server "
                           f"{packaged} is untested (run the gate with leg {SERVER_LEG} on this server stage)")
        if s.get("result") != "pass":
            failure = s.get("failure")
            if not isinstance(failure, str) or not re.fullmatch(r"exit code -?[0-9]{1,10}", failure):
                failure = "see server leg in verdict.json"
            return False, f"leg {SERVER_LEG} of the verdict of {label} FAILED: {failure}"
        revision = _display_hex(s.get("revision"), 40)[:12]
        if s.get("sha256") != server_sha:
            return False, (f"the verdict of {label} tested d2-server.exe {_display_hex(s.get('sha256'), 64)[:16]} "
                           f"({revision}), not the packaged {packaged} (another server stage?)")
        if server_rev and s.get("revision") != server_rev:
            return False, f"the verdict of {label} tested d2-server {revision}, not {_display_hex(server_rev, 40)[:12]}"
        # Older check records omit warm evidence. Validate it whenever supplied.
        if "warm" in s:
            warm = s["warm"]
            if not isinstance(warm, dict) or type(warm.get("protocol")) is not int or warm["protocol"] != CONTROL_PROTOCOL:
                return False, "invalid warm server protocol"
            if warm.get("bye") is not True:
                return False, "missing warm server bye"
        return True, (f"release gate PASS for {label} ({finished}); leg {SERVER_LEG} d2-server "
                      f"{revision} sha256 {packaged}")
    return True, f"release gate PASS for {label} ({finished})"


def cmd_check(a: argparse.Namespace) -> int:
    ok, msg = check(a.commit, a.client_sha256, Path(a.out_root), a.server_sha256, a.server_rev,
                    dxcompiler_sha=a.dxcompiler_sha256, gateway_rev=a.gateway_rev, gateway_sha=a.gateway_sha256)
    print(msg)
    return 0 if ok else 1


def cmd_server(a: argparse.Namespace) -> int:
    """Leg s alone, outside a gate run (no client build, no commit, no verdict): the server stage's exe against the
    installed game. Writes server.json and server-s.log into `<out-root>/server/<utc>/` (or --out DIR)."""
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out = Path(a.out) if a.out else Path(a.out_root) / "server" / f"run-{stamp}"
    out.mkdir(parents=True, exist_ok=True)
    stage = Path(a.server_stage) if a.server_stage else Path(a.target_dir).parent / "d2-server-stage"
    rec = server_leg(stage, Path(a.server_data_dir), a.server_data, out / "bin", out / f"server-{SERVER_LEG}.log",
                     a.server_rev, a.server_timeout)
    (out / "server.json").write_text(json.dumps(rec, indent=2) + "\n", encoding="utf-8")
    print(f"release_gate: {server_summary(rec)}")
    report = out / "server.json" if rec["result"] == "pass" else "server.json"
    print(f"release_gate: {report}")
    return 0 if rec["result"] == "pass" else 1


def server_args(p: argparse.ArgumentParser) -> None:
    p.add_argument("--server-stage", help="d2-server stage (package_server.py fetch; default <target-dir>/../d2-server-stage, "
                   "the packager's default)")
    p.add_argument("--server-rev", help="require this d2-server revision in the stage")
    p.add_argument("--server-data-dir", default=DEFAULT_GAME, help="the installed game the server reads (default: D2R_GAME, "
                   "else %(default)s)")
    p.add_argument("--server-data", choices=SERVER_DATA_KINDS, default="auto",
                   help="`--data d2r` for a D2R installation (auto: when .build.info exists), legacy: no --data")
    p.add_argument("--server-timeout", type=float, default=SERVER_READY_TIMEOUT_S, help="seconds until the ready line")


def main() -> int:
    if sys.argv[1:2] == ["feed"]:  # internal: leg f's gpu_run child (see `feed`)
        return feed(sys.argv[2:])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--worktree", default=str(DEFAULT_WT))
    r.add_argument("--target-dir", default=str(DEFAULT_TARGET))
    r.add_argument("--out-root", default=str(DEFAULT_OUT))
    r.add_argument("--companions", help="runtime directory (default: <target-dir>/../runtime)")
    r.add_argument("--gateway-rev", required=True, help="full pinned d2-gateway revision")
    r.add_argument("--gateway-sha256", required=True, help="expected d2-gateway.exe SHA-256")
    r.add_argument("--profile", default=None,
                   help="account profile or local accounts file (default: gate_profile, else .workspace/realm-test-accounts.md)")
    r.add_argument("--account-index", type=positive_index, default=1,
                   help="1-based entry to select from a multi-account file or indexed env override (default: 1)")
    realm_target = r.add_mutually_exclusive_group()
    realm_target.add_argument("--realm-host", type=realm_host, metavar="DNS-OR-IPV4",
                              help="override the realm server for legs f, a and b (default: client and launcher defaults)")
    realm_target.add_argument("--madwars", action="store_true",
                              help="resolve the live MadWars Classic IPv4 address for legs f, a and b")
    r.add_argument("--charslot", type=int, default=1)
    r.add_argument("--gpu-job", default="release-gate", help="job name the GPU runner records for its lock and log")
    r.add_argument("--cap", type=int, default=GPU_CAP_S)
    r.add_argument("--jobs", type=int, default=4)  # Gate builds run at BelowNormal priority on Windows.
    r.add_argument("--skip-build", action="store_true")
    r.add_argument("--allow-dirty", action="store_true", help="development only: the verdict then names HEAD of a dirty tree")
    r.add_argument("--legs", help="development only: run these legs (e.g. `a`, `s`); a verdict without every leg fails coverage")
    server_args(r)
    z = sub.add_parser("analyze")
    z.add_argument("--log", required=True)
    z.add_argument("--frames")
    z.add_argument("--out")
    z.add_argument("--frontend", action="store_true", help="the log is a front-end log alone (leg f or frontend_check.py)")
    c = sub.add_parser("check")
    c.add_argument("--commit", required=True)
    c.add_argument("--client-sha256")
    c.add_argument("--dxcompiler-sha256", help="require the gate to have tested exactly this dxcompiler.dll")
    c.add_argument("--out-root", default=str(DEFAULT_OUT))
    c.add_argument("--gateway-rev", help="with --gateway-sha256, require this d2-gateway revision")
    c.add_argument("--gateway-sha256", help="with --gateway-rev, require this staged d2-gateway.exe")
    c.add_argument("--server-sha256", help="also require a passing leg s on exactly this d2-server.exe")
    c.add_argument("--server-rev", help="with --server-sha256: and this d2-server revision")
    s = sub.add_parser("server", help=f"leg {SERVER_LEG} alone (no GPU, no client build, no verdict)")
    s.add_argument("--target-dir", default=str(DEFAULT_TARGET))
    s.add_argument("--out-root", default=str(DEFAULT_OUT))
    s.add_argument("--out", help="result folder (default <out-root>/server/run-<utc>)")
    server_args(s)
    o = sub.add_parser("route")
    o.add_argument("--out")
    o.add_argument("--check", action="store_true", help=f"exit 1 unless {EMBEDDED_ROUTE} (the gate case) equals the route")
    a = ap.parse_args()
    if a.cmd == "route":
        text = build_route()
        if a.check:
            emb = EMBEDDED_ROUTE.read_text(encoding="utf-8") if EMBEDDED_ROUTE.is_file() else ""
            same = emb.replace("\r\n", "\n") == text
            print(f"release_gate: {EMBEDDED_ROUTE} {'matches' if same else 'DIFFERS from'} build_route()"
                  + ("" if same else f"; regenerate: release_gate.py route --out {EMBEDDED_ROUTE}"))
            return 0 if same else 1
        if a.out:
            Path(a.out).write_text(text, encoding="utf-8")
        else:
            sys.stdout.write(text)
        return 0
    return {"run": cmd_run, "analyze": cmd_analyze, "check": cmd_check, "server": cmd_server}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
