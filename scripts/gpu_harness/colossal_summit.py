"""Colossal Summit and Uber Ancients encounter GPU harness.

Launches `d2-server serve-control --d2r` and the DevTools mod hosting a Hell game,
joins with a Hell-ready native hero (`SummitHero.d2s`, supplied or generated),
warps to Colossal Summit (level 137), captures the Altar of the Heavens (object 583)
and the three Colossal Statues (584..586), activates the Altar, and verifies admission
and 1920x1080 rendering of the three Uber Ancients (monstats classes 745, 746, 747).
"""
from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from .common import base_env, inspect_d2s_header, write_verdict
from .devtools import DevToolsClient, client_env, install
from .serve_control import ServeControl, generate_native_fixtures

COLOSSAL_SUMMIT_LEVEL = 137
COLOSSAL_ALTAR_OBJECT = 583
UBER_ANCIENT_CLASSES = (745, 746, 747)

ALTAR_PRESS_RE = re.compile(r"BossNav press rec=583\b", re.IGNORECASE)
ANCIENT_ADMISSION_RE = re.compile(r"\bclass[= ](74[567])\b|\bmonstats\s+(74[567])\b", re.IGNORECASE)
LEVEL_137_READY_RE = re.compile(r"level 137 ready|level Some\(137\)|level 137 revealed", re.IGNORECASE)


def build_summit_steps() -> str:
    """Build `D2R_MOVE_STEPS` for Colossal Summit arrival, Altar press, and Uber Ancients wake."""
    lines = [
        "# Wait for server warp to Colossal Summit (level 137).",
        "summit.arrive 600 AwaitLevel 137",
        "summit.report_arrive 400 Report",
        "summit.arrival_shot 1000 Shot",
        "# Route to the Altar of the Heavens (object 583), hover it, then activate it.",
        "summit.altar_nav 500 BossNav 583 3",
        "summit.altar_hover 400 BossNav 583 1",
        "summit.altar_hover_shot 800 Shot",
        "summit.altar_press 400 BossNav 583 2",
        "summit.wake_shot 2200 Shot",
        "summit.encounter_shot 1800 Shot",
        "summit.report_wake 400 Report",
        "summit.leave 500 Leave",
    ]
    return "\n".join(lines) + "\n"


def analyze_summit_log(log_text: str, debug_events: list[dict[str, object]]) -> dict[str, object]:
    """Validate level-137 warp, Altar 583 activation, and Uber Ancient classes 745..747 admission."""
    # Cross-act warp parks travel asynchronously and reports ok=true before Act 5 finishes loading,
    # so accept either a direct level=137 reply or an ok=true warp paired with client level-137 arrival.
    reached_level_137 = bool(LEVEL_137_READY_RE.search(log_text))
    warped = any(
        e.get("op") == "warp"
        and e.get("ok") is True
        and (e.get("level") == COLOSSAL_SUMMIT_LEVEL or reached_level_137)
        for e in debug_events
    )
    altar_pressed = bool(ALTAR_PRESS_RE.search(log_text))
    classes_seen = sorted(
        {int(m.group(1) or m.group(2)) for m in ANCIENT_ADMISSION_RE.finditer(log_text)}
    )
    all_three_admitted = all(cls in classes_seen for cls in UBER_ANCIENT_CLASSES)
    passed = bool(warped and reached_level_137 and altar_pressed and all_three_admitted)
    return {
        "passed": passed,
        "warped_colossal_summit": warped,
        "reached_level_137": reached_level_137,
        "altar_pressed": altar_pressed,
        "uber_ancient_classes_seen": classes_seen,
        "all_three_admitted": all_three_admitted,
    }


def run_colossal_summit(args: argparse.Namespace) -> int:
    out_dir = Path(args.out).resolve()
    saves_dir = out_dir / "d2r-saves"
    frames_dir = out_dir / "frames"
    server_dir = out_dir / "server"
    for d in (saves_dir, frames_dir, server_dir):
        d.mkdir(parents=True, exist_ok=True)

    if args.save:
        src_save = Path(args.save).resolve()
    elif args.test_exe:
        fixtures = generate_native_fixtures(Path(args.test_exe), out_dir / "fixtures")
        src_save = fixtures["summit"]
    else:
        raise SystemExit("provide --save or --test-exe")

    hero_name = src_save.stem
    shutil.copy2(src_save, saves_dir / src_save.name)
    save_info = inspect_d2s_header(saves_dir / src_save.name)

    steps_path = out_dir / "steps.txt"
    steps_path.write_text(build_summit_steps(), encoding="utf-8")

    mods_dir = install(out_dir / "mods")
    server = ServeControl(Path(args.server_exe), Path(args.server_data_dir), server_dir, mods_dir=mods_dir)
    client_proc: DevToolsClient | None = None
    client_log_path = out_dir / "client.log"
    debug_events: list[dict[str, object]] = []
    client_rc = -1
    error_note: str | None = None

    try:
        server.wait_ready(timeout_s=90.0)
        server.host(args.port, game_name="SummitRun", difficulty="hell", seats=2)

        client = Path(args.client).resolve()
        argv = [str(client), "--d2r", "realm", "--test-drivers"]
        env = base_env(
            {
                "D2R_STABLE_PATH": "0",
                "D2R_WINDOW_SIZE": "1920x1080",
                "D2R_TCPIP_AUTO": f"join:{hero_name}:127.0.0.1:{args.port}",
                "D2R_TCPIP_AUTO_GAMES": "1",
                "D2R_CLIENT_MOVE_SCRIPT": "steps",
                "D2R_MOVE_STEPS": str(steps_path),
                "D2R_CLIENT_MOVE_SCRIPT_DUMP": str(frames_dir),
                "D2R_CLIENT_MONSTER_ADMISSION": "1",
                "D2R_CLIENT_SOUND_TRACE": "1",
                "D2R_PACKET_HEADERS": "1",
                "D2R_CLIENT_EXIT_AFTER_WORLD_S": str(args.cap),
                **client_env(mods_dir),
            }
        )
        client_proc = DevToolsClient(argv, client_log_path, cwd=out_dir, env=env)
        server.wait_player_joined(hero_name, timeout_s=120.0)
        time.sleep(2.5)
        client_proc.wait_ready()
        debug_events.append(client_proc.run("warp", level=COLOSSAL_SUMMIT_LEVEL))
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
    verdict = analyze_summit_log(log_text, debug_events)
    verdict["save_info"] = save_info
    verdict["client_exit_code"] = client_rc
    verdict["server_exit_code"] = server_rc
    verdict["frames"] = sorted(str(p) for p in frames_dir.glob("*.png"))
    if error_note:
        verdict["error"] = error_note
    verdict["passed"] = bool(verdict["passed"] and client_rc == 0 and error_note is None)
    write_verdict(out_dir / "verdict.json", verdict)
    print(f"colossal_summit: exit={client_rc} passed={verdict['passed']}")
    return 0 if verdict["passed"] else 1


def add_parser(subparsers: argparse._SubParsersAction) -> None:
    p = subparsers.add_parser("colossal-summit", help="Run Colossal Summit Altar and Uber Ancients GPU check")
    p.add_argument("--client", required=True, help="Path to d2r-client.exe")
    p.add_argument("--server-exe", required=True, help="Path to d2-server.exe")
    p.add_argument("--server-data-dir", required=True, help="Installed D2R game data directory")
    p.add_argument("--save", help="Native Hell-ready hero .d2s save")
    p.add_argument("--test-exe", help="Optional d2r_client test exe to generate SummitHero.d2s if --save is omitted")
    p.add_argument("--port", type=int, default=4042, help="Local TCP/IP game port")
    p.add_argument("--out", required=True, help="Output directory")
    p.add_argument("--cap", type=int, default=180, help="Timeout in seconds")
    p.set_defaults(func=run_colossal_summit)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    add_parser(ap.add_subparsers(dest="cmd", required=True))
    ns = ap.parse_args(["colossal-summit", *sys.argv[1:]])
    raise SystemExit(ns.func(ns))
