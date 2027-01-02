"""Colossal Jewels (rows 420..425) DX12 tooltip matrix and live drop/pickup/identify GPU harness.

Supports two complementary verification legs (either or both):
1. Tooltip Matrix (`--test-exe`): runs `installed_colossal_jewel_tooltip_matrix_dx12` on DX12
   at 1920x1080 across all 6 Colossal Jewels (`cjw`, rows 420..425), checking unidentified
   presentation plus `show_item_level=false` and `show_item_level=true`, and composes PNG
   contact sheets + full 1920x1080 PNGs.
2. Live Connected Run (`--client` + `--server-exe` + `--server-data-dir`): spawns unique `cjw`
   (ilvl 110) drops via `d2-server serve-control --d2r` and the DevTools mod, picks them up from
   the ground, identifies them with `isc`, opens Inventory, and captures 1920x1080 PNGs.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from .common import (
    base_env,
    compose_contact_sheet,
    crop_rgba,
    encode_png_rgba,
    inspect_d2s_header,
    run_logged,
    write_verdict,
)
from .devtools import DevToolsClient, client_env, install
from .serve_control import ServeControl, generate_native_fixtures

MATRIX_SELECTOR = (
    "presentation::window::tooltip_cases_gpu::colossal_jewel_tooltip_matrix::"
    "installed_colossal_jewel_tooltip_matrix_dx12"
)
COLOSSAL_ROWS = (420, 421, 422, 423, 424, 425)

PICKUP_PASS_RE = re.compile(r"^items-parity\s+\S+:\s+PickGround\(.*?\)\s+PASS\s+cjw\b", re.IGNORECASE | re.MULTILINE)
IDENTIFY_PASS_RE = re.compile(
    r"^items-parity\s+\S+:\s+Identify\(.*?\)\s+PASS\s+cjw\s+id\s+(\d+)\s+identified=true\s+row=(Row\((\d+)\)|NotDecoded)",
    re.IGNORECASE | re.MULTILINE,
)


def build_colossal_jewel_contact_sheets(dump_dir: Path, out_dir: Path, *, margin: int = 8) -> dict[str, object]:
    """Validate `manifest.json` and build PNG contact sheets plus full 1920x1080 PNGs."""
    manifest = json.loads((dump_dir / "manifest.json").read_text(encoding="utf-8"))
    width = int(manifest["width"])
    height = int(manifest["height"])
    captures = manifest.get("captures", [])
    unid_caps = [c for c in captures if not c.get("identified")]
    off_caps = [c for c in captures if c.get("identified") and not c.get("show_item_level")]
    on_caps = [c for c in captures if c.get("identified") and c.get("show_item_level")]
    if len(unid_caps) < 1 or len(off_caps) != 6 or len(on_caps) != 6:
        raise ValueError(
            f"expected >=1 unid, 6 off, and 6 on captures, got {len(unid_caps)}/{len(off_caps)}/{len(on_caps)}"
        )
    rows_off = tuple(sorted(int(c["row"]) for c in off_caps))
    rows_on = tuple(sorted(int(c["row"]) for c in on_caps))
    if rows_off != COLOSSAL_ROWS or rows_on != COLOSSAL_ROWS:
        raise ValueError(f"unexpected Colossal Jewel rows: off={rows_off} on={rows_on}")

    out_dir.mkdir(parents=True, exist_ok=True)
    full_dir = out_dir / "full-1920x1080"
    full_dir.mkdir(parents=True, exist_ok=True)
    full_pngs: list[str] = []

    def extract_tile(entry: dict[str, object], save_full: bool = False) -> tuple[int, int, bytes]:
        rgba = (dump_dir / str(entry["file"])).read_bytes()
        if save_full:
            png_path = full_dir / (Path(str(entry["file"])).stem + ".png")
            png_path.write_bytes(encode_png_rgba(width, height, rgba))
            full_pngs.append(str(png_path))
        rx, ry, rw, rh = [float(v) for v in entry["rect"]]  # type: ignore[index]
        rect = (int(rx) - margin, int(ry) - margin, int(rx + rw) + margin, int(ry + rh) + margin)
        return crop_rgba(rgba, width, height, rect)

    unid_tiles = [extract_tile(c, save_full=True) for c in unid_caps]
    off_tiles = [extract_tile(c, save_full=False) for c in off_caps]
    on_tiles = [extract_tile(c, save_full=True) for c in on_caps]
    interleaved = []
    for off_t, on_t in zip(off_tiles, on_tiles):
        interleaved.append(off_t)
        interleaved.append(on_t)

    written: dict[str, str] = {}
    for name, tiles, cols in (
        ("colossal-6-off.png", off_tiles, 3),
        ("colossal-6-on.png", on_tiles, 3),
        ("colossal-6-off-vs-on.png", interleaved, 4),
        ("colossal-unid-and-6-on.png", unid_tiles + on_tiles, 4),
    ):
        sw, sh, buf = compose_contact_sheet(tiles, columns=cols)
        target = out_dir / name
        target.write_bytes(encode_png_rgba(sw, sh, buf))
        written[name] = str(target)

    level_diff_ok = all(
        any(line.startswith("Item Level:") for line in on_c["body"])
        and not any(line.startswith("Item Level:") for line in off_c["body"])
        for off_c, on_c in zip(off_caps, on_caps)
    )
    return {
        "jewel_count": 6,
        "unid_count": len(unid_caps),
        "off_count": len(off_caps),
        "on_count": len(on_caps),
        "rows": list(rows_on),
        "level_diff_ok": level_diff_ok,
        "sheets": written,
        "full_pngs": full_pngs,
    }


def build_live_jewel_steps(count: int = 3) -> str:
    """Build `D2R_MOVE_STEPS` to pick up and identify server-spawned ground `cjw` drops."""
    lines = [
        "# Wait for the spawn-item drops of unique cjw next to the hero.",
        "jewel.wait_drop 3500 Report",
        "jewel.ground_shot 800 Shot",
    ]
    for idx in range(1, count + 1):
        lines.extend(
            [
                f"jewel.pick_{idx} 500 Item PickGround cjw",
                f"jewel.use_scroll_{idx} 500 Item UseBag isc",
                f"jewel.identify_{idx} 500 Item Identify cjw",
            ]
        )
    lines.extend(
        [
            "jewel.open_inv 500 Panel 2",
            "jewel.inv_shot 1000 Shot",
            "jewel.close_inv 400 Panel 8",
            "jewel.leave 500 Leave",
        ]
    )
    return "\n".join(lines) + "\n"


def analyze_live_jewel_log(log_text: str, debug_events: list[dict[str, object]]) -> dict[str, object]:
    """Validate ground spawn, pickup, and identification of live `cjw` jewels.

    Note: the `spawn-item` command has no `DropConditionCalc` / unique-row override,
    so `code=cjw quality=unique` falls back to Rare `cjw` (`row=NotDecoded`). Unique rows
    420..425 are verified by the DX12 tooltip matrix leg (`--test-exe`), while this live leg
    verifies wire spawn, ground pickup, `isc` scroll identification, and Inventory rendering.
    """
    spawned = sum(
        1
        for e in debug_events
        if e.get("op") == "spawn-item" and e.get("ok") is True and e.get("code") == "cjw"
    )
    pickups = len(PICKUP_PASS_RE.findall(log_text))
    ident_matches = list(IDENTIFY_PASS_RE.finditer(log_text))
    identified_rows = [int(m.group(3)) for m in ident_matches if m.group(3) is not None]
    rare_fallbacks = sum(1 for m in ident_matches if m.group(3) is None)
    valid_rows = [r for r in identified_rows if r in COLOSSAL_ROWS]
    passed = bool(spawned >= 1 and pickups >= 1 and len(ident_matches) >= 1)
    return {
        "passed": passed,
        "spawned_cjw": spawned,
        "pickups_passed": pickups,
        "identified_count": len(ident_matches),
        "identified_rows": identified_rows,
        "valid_colossal_rows": sorted(set(valid_rows)),
        "rare_fallback_count": rare_fallbacks,
    }


def _run_matrix_leg(test_exe: Path, out_dir: Path, cap: int, game_files: str | None = None) -> dict[str, object]:
    dump_dir = out_dir / "dump"
    sheets_dir = out_dir / "sheets"
    out_dir.mkdir(parents=True, exist_ok=True)
    extra: dict[str, str] = {"D2R_UI_DUMP_DIR": str(dump_dir)}
    resolved_game = game_files or os.environ.get("D2R_GAME_FILES")
    if resolved_game:
        extra["D2R_GAME_FILES"] = str(Path(resolved_game).resolve())
    env = base_env(extra)
    argv = [str(test_exe.resolve()), "--ignored", "--exact", "--test-threads=1", "--nocapture", MATRIX_SELECTOR]
    rc = run_logged(argv, out_dir / "matrix_test.log", cwd=test_exe.resolve().parent, env=env, timeout_s=cap)
    result: dict[str, object] = {"exit_code": rc, "selector": MATRIX_SELECTOR}
    if rc == 0 and (dump_dir / "manifest.json").is_file():
        report = build_colossal_jewel_contact_sheets(dump_dir, sheets_dir)
        result.update(report)
        result["passed"] = bool(report["level_diff_ok"])
    else:
        result["passed"] = False
    return result


def _run_live_leg(args: argparse.Namespace, out_dir: Path) -> dict[str, object]:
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
        raise SystemExit("live colossal-jewels leg requires --save or --test-exe")

    hero_name = src_save.stem
    shutil.copy2(src_save, saves_dir / src_save.name)
    save_info = inspect_d2s_header(saves_dir / src_save.name)

    drop_count = int(args.drops)
    steps_path = out_dir / "steps.txt"
    steps_path.write_text(build_live_jewel_steps(count=drop_count), encoding="utf-8")

    mods_dir = install(out_dir / "mods")
    server = ServeControl(Path(args.server_exe), Path(args.server_data_dir), server_dir, mods_dir=mods_dir)
    client_proc: DevToolsClient | None = None
    client_log_path = out_dir / "client.log"
    debug_events: list[dict[str, object]] = []
    client_rc = -1
    error_note: str | None = None

    try:
        server.wait_ready(timeout_s=90.0)
        server.host(args.port, game_name="JewelRun", difficulty="hell", seats=2)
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
                "D2R_PACKET_HEADERS": "1",
                "D2R_CLIENT_EXIT_AFTER_WORLD_S": str(args.cap),
                **client_env(mods_dir),
            }
        )
        client_proc = DevToolsClient(argv, client_log_path, cwd=out_dir, env=env)
        server.wait_player_joined(hero_name, timeout_s=120.0)
        time.sleep(2.0)
        client_proc.wait_ready()
        for _ in range(drop_count):
            debug_events.append(client_proc.run("spawn-item", code="cjw", quality="unique", level=110))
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
    result = analyze_live_jewel_log(log_text, debug_events)
    result["save_info"] = save_info
    result["client_exit_code"] = client_rc
    result["server_exit_code"] = server_rc
    result["frames"] = sorted(str(p) for p in frames_dir.glob("*.png"))
    if error_note:
        result["error"] = error_note
    result["passed"] = bool(result["passed"] and client_rc == 0 and error_note is None)
    return result


def run_colossal_jewels(args: argparse.Namespace) -> int:
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    if not args.test_exe and not args.client:
        raise SystemExit("provide --test-exe (tooltip matrix) and/or --client + --server-exe + --server-data-dir (live leg)")

    verdict: dict[str, object] = {}
    leg_results: list[bool] = []
    if args.test_exe:
        matrix = _run_matrix_leg(Path(args.test_exe), out_dir / "matrix", args.cap, args.server_data_dir)
        verdict["matrix"] = matrix
        leg_results.append(bool(matrix["passed"]))
    if args.client:
        if not args.server_exe or not args.server_data_dir:
            raise SystemExit("--client requires --server-exe and --server-data-dir")
        live = _run_live_leg(args, out_dir / "live")
        verdict["live"] = live
        leg_results.append(bool(live["passed"]))

    verdict["passed"] = bool(leg_results and all(leg_results))
    write_verdict(out_dir / "verdict.json", verdict)
    print(f"colossal_jewels: passed={verdict['passed']}")
    return 0 if verdict["passed"] else 1


def add_parser(subparsers: argparse._SubParsersAction) -> None:
    p = subparsers.add_parser("colossal-jewels", help="Run Colossal Jewels tooltip matrix and live drop/identify GPU checks")
    p.add_argument("--test-exe", help="Path to d2r_client test binary (for 6-jewel DX12 tooltip matrix and fixture generation)")
    p.add_argument("--client", help="Optional path to d2r-client.exe for live server drop/pickup/identify leg")
    p.add_argument("--server-exe", help="Path to d2-server.exe (used with --client)")
    p.add_argument("--server-data-dir", help="Installed D2R game data directory (used with --client)")
    p.add_argument("--save", help="Optional native hero .d2s save with Identify tome (used with --client)")
    p.add_argument("--drops", type=int, default=3, help="Number of unique cjw drops to pick up and identify in live leg")
    p.add_argument("--port", type=int, default=4043, help="Local TCP/IP game port (used with --client)")
    p.add_argument("--out", required=True, help="Output directory")
    p.add_argument("--cap", type=int, default=180, help="Timeout in seconds")
    p.set_defaults(func=run_colossal_jewels)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    add_parser(ap.add_subparsers(dest="cmd", required=True))
    ns = ap.parse_args(["colossal-jewels", *sys.argv[1:]])
    raise SystemExit(ns.func(ns))
