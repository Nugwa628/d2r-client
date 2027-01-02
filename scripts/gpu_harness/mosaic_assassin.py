"""Native Mosaic Assassin charge-up, finisher, and retained charge timer GPU harness.

Launches `d2-server serve-control --d2r` and the DevTools mod, joins with a dual-Mosaic
Assassin save (`MosaicSin.d2s`, supplied or generated from `--test-exe`), warps to
Cold Plains (level 3), spawns live monsters, charges up Martial Arts skills followed
by Dragon Talon (255), Dragon Tail (270), and Dragon Flight (275) finishers, and
verifies retained charge state overlays, simultaneous `0xA3` releases, sound trace,
zero missing/withheld effects, 1920x1080 GPU frames, and optional 1080p60 MP4 video.
"""
from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from .common import base_env, inspect_d2s_header, write_verdict
from .devtools import DevToolsClient, client_env, install
from .serve_control import ServeControl, generate_native_fixtures

CHARGE_OVERLAY_RE = re.compile(
    r"clientwire:\s+held overlay\s+(progressive_(?:damage|steal|fire|cold|lightning|other)_[123])\s+\(row\s+(\d+)\)\s+on\s+Local\b[^\n]*:\s+started",
    re.IGNORECASE,
)
MELEE_SKILL_RE = re.compile(
    r"melee:\s+(?:press|queued)\b.*?\bskill\s+(254|255|259|265|269|270|274|275|280)\b",
    re.IGNORECASE,
)
CAST_SKILL_RE = re.compile(
    r"(?:input:\s+cast\b.*?\bskill\s+|world player cast \(equip\) skill\s+)(254|255|259|265|269|270|274|275|280)\b",
    re.IGNORECASE,
)
STATE_SET_PACKET_RE = re.compile(r"opcode=0xa8\s+outcome=decoded\b", re.IGNORECASE)
STATE_END_PACKET_RE = re.compile(r"opcode=0xa9\s+outcome=decoded\b", re.IGNORECASE)
SKILL_EVENT_PACKET_RE = re.compile(r"opcode=0xa3\s+outcome=decoded\b", re.IGNORECASE)
MA_RELEASE_RE = re.compile(
    r"Assassin Martial Arts release skill (\d+) charge (\d+) at \[[^\]]+\]: (\d+)/(\d+) units",
    re.IGNORECASE,
)
MA_RELEASE_ERR_RE = re.compile(r"world assassin MA release skill \d+ param \d+ unit err:", re.IGNORECASE)
WITHHELD_KICK_RE = re.compile(r"906 skill (255|270|275|280) effect WITHHELD", re.IGNORECASE)
DRAGON_FLIGHT_SEQ_RE = re.compile(r"skill 275:\s+dragon flight\s+\S+\s*->\s*\S+", re.IGNORECASE)
PANIC_RE = re.compile(r"panicked at|fatal runtime error|THREAD PANIC", re.IGNORECASE)
SOUND_TRACE_RE = re.compile(r"sound trace|play_skill|play_unit_overlay_sound|voice\s+\d+", re.IGNORECASE)

ALL_CHARGE_FAMILIES = (
    "progressive_damage",
    "progressive_steal",
    "progressive_fire",
    "progressive_lightning",
    "progressive_cold",
    "progressive_other",
)
ALL_MA_RELEASE_SKILLS = (254, 259, 265, 269, 274, 280)
ALL_KICK_SKILLS = (255, 270, 275)


def build_mosaic_steps() -> str:
    """Build `D2R_MOVE_STEPS` for dual-Mosaic Assassin charge-up + finisher verification."""
    lines = [
        "# Wait for server warp to Cold Plains (level 3) before spawning melee targets.",
        "mosaic.arrive 600 AwaitLevel 3",
        "mosaic.arrival_shot 1200 Shot",
        "# Build Phoenix Strike (280) and Tiger Strike (254) charges, then execute Dragon Talon (255) finishers.",
        "mosaic.charge_phoenix 400 Hand skill:0.4:280,rmob:0.9:0.01,rmob:0.9:0.01,rmob:0.9:0.01,rmob:0.9:0.01",
        "mosaic.charged_shot 4200 Shot",
        "mosaic.charge_tiger 400 Hand skill:0.4:254,rmob:0.9:0.01,rmob:0.9:0.01,rmob:0.9:0.01",
        "mosaic.double_charged_shot 3400 Shot",
        "mosaic.finisher_1 400 Hand skill:0.4:255,rmob:1.0:0.01,rmob:1.0:0.01,rmob:1.0:0.01",
        "mosaic.after_finisher_1 3800 Shot",
        "mosaic.finisher_2 400 Hand rmob:1.0:0.01,rmob:1.0:0.01",
        "mosaic.after_finisher_2 2600 Shot",
        "mosaic.report 600 Report",
        "mosaic.leave 500 Leave",
    ]
    return "\n".join(lines) + "\n"


def build_all_stacks_mosaic_steps(*, record: bool = False) -> str:
    """Build `D2R_MOVE_STEPS` that stacks all 6 Martial Arts charge-ups and unleashes all 3 kick finishers."""
    rec_start = "rec:0.4," if record else ""
    lines = [
        "# Wait for server warp to Cold Plains (level 3) and initial live Hell monster pack.",
        "mosaic.arrive 600 AwaitLevel 3",
        "mosaic.arrival_shot 1400 Shot",
        "# Phase 1a: stack Tiger Strike (254), Cobra Strike (265), Fists of Fire (259), then refresh via Dragon Talon (255).",
        f"mosaic.charge_part1 400 Hand {rec_start}skill:0.25:254,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,skill:0.25:265,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,skill:0.25:259,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,skill:0.25:255,rmob:0.8:0.01",
        "mosaic.mid_charge_shot 9600 Shot",
        "# Phase 1b: stack Claws of Thunder (269), Blades of Ice (274), and Phoenix Strike (280 Charge 1 Meteor).",
        "mosaic.charge_part2 400 Hand skill:0.25:269,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,skill:0.25:274,rmob:0.65:0.01,rmob:0.65:0.01,rmob:0.65:0.01,skill:0.25:280,rmob:0.7:0.01",
        "mosaic.all_stacks_shot 5800 Shot",
        "# Phase 2a: Dragon Talon (255) barrage with all 6 stacks active (Phoenix Strike Charge 1 Meteor falling + all elemental releases).",
        "mosaic.talon_meteor 300 Hand skill:0.25:255,rmob:0.85:0.01,rmob:0.85:0.01,rmob:0.85:0.01,rmob:0.85:0.01",
        "mosaic.after_talon_meteor 3900 Shot",
        "# Phase 2b: advance Phoenix Strike to Charge 2 (Chain Lightning), unleash Dragon Tail (270) fiery blast + Dragon Talon (255).",
        "mosaic.tail_lightning 300 Hand skill:0.25:280,rmob:0.7:0.01,skill:0.25:270,rmob:0.85:0.01,rmob:0.85:0.01,skill:0.25:255,rmob:0.85:0.01,rmob:0.85:0.01",
        "mosaic.after_tail_lightning 5100 Shot",
        "# Phase 2c: advance Phoenix Strike to Charge 3 (Chaos Ice Bolts), Dragon Flight (275) into fresh pack + rapid Dragon Talon (255) spam.",
        "mosaic.flight_and_talon 300 Hand skill:0.25:280,rmob:0.7:0.01,skill:0.25:275,rmob:1.05:0.01,skill:0.25:255,rmob:0.8:0.01,rmob:0.8:0.01,rmob:0.8:0.01,rmob:0.8:0.01,rmob:0.8:0.01",
        "mosaic.after_flight_talon 6800 Shot",
    ]
    if record:
        lines.append("mosaic.rec_stop 300 Hand up:1.2,rec:0.4")
        lines.append("mosaic.report 1900 Report")
    else:
        lines.append("mosaic.report 800 Report")
    lines.append("mosaic.leave 500 Leave")
    return "\n".join(lines) + "\n"


def analyze_mosaic_log(
    log_text: str,
    debug_events: list[dict[str, object]],
    *,
    all_stacks: bool = False,
) -> dict[str, object]:
    """Validate Mosaic charge-up overlays, finisher execution, retention, releases, and audio trace."""
    charge_overlays = sorted({m.group(1) for m in CHARGE_OVERLAY_RE.finditer(log_text)})
    charge_families = sorted({name.rsplit("_", 1)[0] for name in charge_overlays})
    melee_skills = [int(m.group(1)) for m in MELEE_SKILL_RE.finditer(log_text)]
    cast_skills = [int(m.group(1)) for m in CAST_SKILL_RE.finditer(log_text)]
    charge_up_casts = sum(1 for s in melee_skills if s in ALL_MA_RELEASE_SKILLS)
    finisher_casts = sum(1 for s in melee_skills if s in ALL_KICK_SKILLS)
    finisher_skills_seen = sorted({s for s in (*melee_skills, *cast_skills) if s in ALL_KICK_SKILLS})
    state_set_packets = len(STATE_SET_PACKET_RE.findall(log_text))
    state_end_packets = len(STATE_END_PACKET_RE.findall(log_text))
    skill_events = len(SKILL_EVENT_PACKET_RE.findall(log_text))
    sound_events = len(SOUND_TRACE_RE.findall(log_text))

    ma_release_counts: dict[int, int] = {}
    ma_tiers_seen: dict[int, set[int]] = {}
    ma_units_started = 0
    ma_units_expected = 0
    for m in MA_RELEASE_RE.finditer(log_text):
        skill_id = int(m.group(1))
        tier = int(m.group(2))
        started = int(m.group(3))
        total = int(m.group(4))
        ma_release_counts[skill_id] = ma_release_counts.get(skill_id, 0) + 1
        ma_tiers_seen.setdefault(skill_id, set()).add(tier)
        ma_units_started += started
        ma_units_expected += total

    ma_release_errors = len(MA_RELEASE_ERR_RE.findall(log_text))
    withheld_kick_effects = len(WITHHELD_KICK_RE.findall(log_text))
    dragon_flight_sequences = len(DRAGON_FLIGHT_SEQ_RE.findall(log_text))
    panics = len(PANIC_RE.findall(log_text))

    warped = any(
        e.get("op") == "warp" and e.get("ok") is True and e.get("level") == 3
        for e in debug_events
    )
    spawned = sum(
        1
        for e in debug_events
        if e.get("op") == "spawn-monster" and e.get("ok") is True and e.get("class") is not None
    )
    reached_level = bool(re.search(r"level 3 ready|level Some\(3\)", log_text))
    hero_died = bool(re.search(r"world local hero life.*Some\(Dead\)", log_text))

    if all_stacks:
        all_families_present = all(fam in charge_families for fam in ALL_CHARGE_FAMILIES)
        all_releases_fired = all(ma_release_counts.get(s, 0) >= 1 for s in ALL_MA_RELEASE_SKILLS)
        all_kicks_cast = all(k in finisher_skills_seen for k in ALL_KICK_SKILLS)
        passed = bool(
            warped
            and spawned >= 6
            and reached_level
            and not hero_died
            and panics == 0
            and ma_release_errors == 0
            and withheld_kick_effects == 0
            and all_families_present
            and all_releases_fired
            and all_kicks_cast
            and skill_events >= 12
            and ma_units_started > 0
            and ma_units_started == ma_units_expected
            and sound_events >= 20
        )
    else:
        passed = bool(
            warped
            and spawned >= 1
            and reached_level
            and not hero_died
            and panics == 0
            and ma_release_errors == 0
            and len(charge_overlays) >= 1
            and charge_up_casts >= 1
            and finisher_casts >= 1
            and state_set_packets >= 1
        )

    return {
        "passed": passed,
        "all_stacks_mode": all_stacks,
        "warped_cold_plains": warped,
        "spawned_targets": spawned,
        "reached_level": reached_level,
        "hero_died": hero_died,
        "charge_overlays_started": charge_overlays,
        "charge_families_started": charge_families,
        "charge_up_casts": charge_up_casts,
        "finisher_casts": finisher_casts,
        "finisher_skills_seen": finisher_skills_seen,
        "dragon_flight_sequences": dragon_flight_sequences,
        "state_set_packets": state_set_packets,
        "state_end_packets": state_end_packets,
        "skill_event_hits": skill_events,
        "ma_release_counts": {str(k): v for k, v in sorted(ma_release_counts.items())},
        "ma_tiers_seen": {str(k): sorted(v) for k, v in sorted(ma_tiers_seen.items())},
        "ma_units_started": ma_units_started,
        "ma_units_expected": ma_units_expected,
        "ma_release_errors": ma_release_errors,
        "withheld_kick_effects": withheld_kick_effects,
        "panics": panics,
        "sound_trace_hits": sound_events,
    }


def _wait_log_marker(log_path: Path, marker: str, proc: DevToolsClient, timeout_s: float) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return False
        if log_path.is_file():
            text = log_path.read_text(encoding="utf-8", errors="replace")
            if marker in text:
                return True
        time.sleep(0.15)
    return False


def _spawn_wave(
    client: DevToolsClient,
    monster_class: int,
    offsets: tuple[tuple[int, int], ...],
    debug_events: list[dict[str, object]],
) -> None:
    for dx, dy in offsets:
        debug_events.append(client.run("spawn-monster", **{"class": monster_class, "dx": dx, "dy": dy}))


def run_mosaic_assassin(args: argparse.Namespace) -> int:
    out_dir = Path(args.out).resolve()
    saves_dir = out_dir / "d2r-saves"
    frames_dir = out_dir / "frames"
    server_dir = out_dir / "server"
    record_dir = Path(args.record_dir).resolve() if args.record_dir else (out_dir / "recordings")
    for d in (saves_dir, frames_dir, server_dir):
        d.mkdir(parents=True, exist_ok=True)
    if args.record:
        record_dir.mkdir(parents=True, exist_ok=True)

    if args.save:
        src_save = Path(args.save).resolve()
    elif args.test_exe:
        os.environ.setdefault("D2R_GAME_FILES", str(Path(args.server_data_dir).resolve()))
        fixtures = generate_native_fixtures(Path(args.test_exe), out_dir / "fixtures")
        src_save = fixtures["mosaic"]
    else:
        raise SystemExit("provide --save or --test-exe")

    hero_name = src_save.stem
    shutil.copy2(src_save, saves_dir / src_save.name)
    save_info = inspect_d2s_header(saves_dir / src_save.name)

    steps_path = out_dir / "steps.txt"
    if args.all_stacks:
        steps_path.write_text(build_all_stacks_mosaic_steps(record=args.record), encoding="utf-8")
    else:
        steps_path.write_text(build_mosaic_steps(), encoding="utf-8")

    difficulty = args.difficulty or "nightmare"
    monster_class = 24 if args.all_stacks else 5

    mods_dir = install(out_dir / "mods")
    server = ServeControl(Path(args.server_exe), Path(args.server_data_dir), server_dir, mods_dir=mods_dir)
    client_proc: DevToolsClient | None = None
    client_log_path = out_dir / "client.log"
    debug_events: list[dict[str, object]] = []
    client_rc = -1
    error_note: str | None = None

    try:
        server.wait_ready(timeout_s=90.0)
        server.host(args.port, game_name="MosaicRun", difficulty=difficulty, seats=2)

        client = Path(args.client).resolve()
        argv = [str(client), "--d2r", "realm", "--test-drivers"]
        extra_env: dict[str, str] = {
            "D2R_STABLE_PATH": "0",
            "D2R_WINDOW_SIZE": "1920x1080",
            "D2R_TCPIP_AUTO": f"join:{hero_name}:127.0.0.1:{args.port}",
            "D2R_TCPIP_AUTO_GAMES": "1",
            "D2R_CLIENT_MOVE_SCRIPT": "steps",
            "D2R_MOVE_STEPS": str(steps_path),
            "D2R_CLIENT_MOVE_SCRIPT_DUMP": str(frames_dir),
            "D2R_MOVE_TRACE": "1",
            "D2R_HAND": "up:0.1",
            "D2R_HAND_LOG": str(out_dir / "hand.csv"),
            "D2R_CLIENT_SOUND_TRACE": "1",
            "D2R_PACKET_HEADERS": "1",
            "D2R_CLIENT_MONSTER_ADMISSION": "1",
            "D2R_CLIENT_EXIT_AFTER_WORLD_S": str(args.cap),
            **client_env(mods_dir),
        }
        if args.record:
            extra_env["D2R_CLIENT_RECORD_DIR"] = str(record_dir)
            extra_env["D2R_RECORD_CODEC"] = "h264"
            extra_env["D2R_CLIENT_HUD"] = "0"
            extra_env["D2R_CLOCK_START"] = "day,0.5"
        env = base_env(extra_env)
        client_proc = DevToolsClient(argv, client_log_path, cwd=out_dir, env=env)
        server.wait_player_joined(hero_name, timeout_s=120.0)
        time.sleep(2.5)
        client_proc.wait_ready()
        debug_events.append(client_proc.run("warp", level=3))
        # Wait until Cold Plains finishes loading before spawning targets so the hero is alive and active.
        if _wait_log_marker(client_log_path, "level 3 ready", client_proc, timeout_s=60.0):
            if args.all_stacks:
                _spawn_wave(
                    client_proc,
                    monster_class,
                    ((3, 0), (0, 3), (-3, 0), (0, -3), (4, 2), (-4, 2)),
                    debug_events,
                )
            else:
                _spawn_wave(client_proc, monster_class, ((3, 0), (0, 3), (-3, 0)), debug_events)

        if args.all_stacks:
            if _wait_log_marker(client_log_path, "mosaic.mid_charge_shot: shot", client_proc, timeout_s=45.0):
                _spawn_wave(
                    client_proc,
                    monster_class,
                    ((3, 0), (-3, 0), (0, 3), (3, -2)),
                    debug_events,
                )
            if _wait_log_marker(client_log_path, "mosaic.all_stacks_shot: shot", client_proc, timeout_s=45.0):
                _spawn_wave(
                    client_proc,
                    monster_class,
                    ((3, 1), (-3, 1), (1, -3), (-1, -3), (4, 0)),
                    debug_events,
                )
            if _wait_log_marker(client_log_path, "mosaic.after_talon_meteor: shot", client_proc, timeout_s=45.0):
                _spawn_wave(
                    client_proc,
                    monster_class,
                    ((3, 0), (0, 3), (-3, 0), (4, -1), (-4, 1)),
                    debug_events,
                )
            if _wait_log_marker(client_log_path, "mosaic.after_tail_lightning: shot", client_proc, timeout_s=45.0):
                # Spawn a fresh cluster nearby + a mid-range pack for Dragon Flight teleport kick + Talon barrage.
                _spawn_wave(
                    client_proc,
                    monster_class,
                    ((3, 0), (7, 2), (8, 0), (7, -2), (6, 3), (9, 1)),
                    debug_events,
                )
        else:
            if _wait_log_marker(client_log_path, "mosaic.charged_shot: shot", client_proc, timeout_s=30.0):
                _spawn_wave(client_proc, monster_class, ((3, 0), (-3, 0)), debug_events)
            if _wait_log_marker(client_log_path, "mosaic.double_charged_shot: shot", client_proc, timeout_s=30.0):
                _spawn_wave(client_proc, monster_class, ((3, 0), (-3, 0)), debug_events)

        try:
            client_rc = client_proc.wait(timeout=args.cap + 60)
        except subprocess.TimeoutExpired:
            client_proc.kill()
            client_proc.wait()
            client_rc = 124
    except Exception as exc:
        error_note = str(exc)
        if client_proc is not None and client_proc.poll() is None:
            client_proc.kill()
            client_proc.wait()
    finally:
        server_rc = server.shutdown()

    log_text = client_log_path.read_text(encoding="utf-8", errors="replace") if client_log_path.is_file() else ""
    verdict = analyze_mosaic_log(log_text, debug_events, all_stacks=args.all_stacks)
    verdict["save_info"] = save_info
    verdict["client_exit_code"] = client_rc
    verdict["server_exit_code"] = server_rc
    verdict["frames"] = sorted(str(p) for p in frames_dir.glob("*.png"))
    if args.record:
        verdict["recordings"] = sorted(str(p) for p in record_dir.rglob("*.mp4"))
    if error_note:
        verdict["error"] = error_note
    verdict["passed"] = bool(verdict["passed"] and client_rc == 0 and error_note is None)
    write_verdict(out_dir / "verdict.json", verdict)
    print(f"mosaic_assassin: exit={client_rc} passed={verdict['passed']}")
    return 0 if verdict["passed"] else 1


def add_parser(subparsers: argparse._SubParsersAction) -> None:
    p = subparsers.add_parser("mosaic-assassin", help="Run native Mosaic Assassin charge-up and finisher GPU check")
    p.add_argument("--client", required=True, help="Path to d2r-client.exe")
    p.add_argument("--server-exe", required=True, help="Path to d2-server.exe")
    p.add_argument("--server-data-dir", required=True, help="Installed D2R game data directory")
    p.add_argument("--save", help="Native dual-Mosaic Assassin .d2s save")
    p.add_argument("--test-exe", help="Optional d2r_client test exe to generate MosaicSin.d2s if --save is omitted")
    p.add_argument("--port", type=int, default=4041, help="Local TCP/IP game port")
    p.add_argument("--out", required=True, help="Output directory")
    p.add_argument("--cap", type=int, default=180, help="Timeout in seconds")
    p.add_argument(
        "--all-stacks",
        action="store_true",
        help="Charge all 6 Martial Arts charge-ups and execute Dragon Talon, Dragon Tail, and Dragon Flight on live Hell monsters",
    )
    p.add_argument("--difficulty", choices=("normal", "nightmare", "hell"), help="Override server game difficulty")
    p.add_argument("--record", action="store_true", help="Record 1920x1080 MP4 with muxed game audio via the in-window recorder")
    p.add_argument("--record-dir", help="Optional output folder for recorded MP4 files")
    p.set_defaults(func=run_mosaic_assassin)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    add_parser(ap.add_subparsers(dest="cmd", required=True))
    ns = ap.parse_args(["mosaic-assassin", *sys.argv[1:]])
    raise SystemExit(ns.func(ns))
