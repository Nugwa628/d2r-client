"""18-charm Sunder tooltip matrix GPU harness (item level off and on).

Runs the DX12 test `installed_sunder_tooltip_matrix_dx12` with `D2R_UI_DUMP_DIR`,
validates that all 18 Sunder charms were rendered for both `show_item_level=false`
and `show_item_level=true` (36 captures), and composes pure-Python PNG contact sheets.
"""
from __future__ import annotations

import argparse
import json
import math
import sys
import tempfile
from pathlib import Path

from .common import (
    base_env,
    compose_contact_sheet,
    crop_rgba,
    encode_png_rgba,
    run_logged,
    write_verdict,
)

TEST_SELECTOR = "presentation::window::tooltip_cases_gpu::sunder_tooltip_matrix::installed_sunder_tooltip_matrix_dx12"


def build_contact_sheets(dump_dir: Path, out_dir: Path, *, margin: int = 8) -> dict[str, object]:
    """Validate `manifest.json` and build off, on, and side-by-side PNG contact sheets."""
    manifest_path = dump_dir / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest, dict) or not isinstance(manifest.get("captures"), list):
        raise ValueError("invalid tooltip manifest")
    width, height = manifest.get("width"), manifest.get("height")
    if any(type(n) is not int or n <= 0 for n in (width, height)):
        raise ValueError("invalid frame dimensions")

    # Preserve the producer's family ordering even if the two modes arrive in different orders.
    expected = {*range(401, 407), *range(426, 438)}
    off, on = {}, {}
    for entry in manifest["captures"]:
        if not isinstance(entry, dict) or type(entry.get("show_item_level")) is not bool:
            raise ValueError("invalid tooltip capture mode")
        row, show = entry.get("row"), entry["show_item_level"]
        group = on if show else off
        if type(row) is not int or row not in expected or row in group:
            raise ValueError(f"unexpected or duplicate row {row} (show_item_level={show})")
        tag = "on" if show else "off"
        if entry.get("file") != f"sunder_{row}_{tag}_{width}x{height}.rgba":
            raise ValueError(f"wrong frame for row {row} ({tag})")
        body = entry.get("body")
        if not isinstance(body, list) or len(body) < 2 or not all(isinstance(line, str) for line in body):
            raise ValueError(f"invalid tooltip body for row {row}")
        group[row] = entry
    if off.keys() != expected or on.keys() != expected:
        raise ValueError("expected the 18 Sunder rows in each mode")
    for row, entry in off.items():
        # The installed 95032 matrix uses strings_en. Level 75 is the requirement.
        body = entry["body"]
        if any(line.startswith("Item Level:") for line in body) or on[row]["body"] != body[:2] + ["Item Level: 83"] + body[2:]:
            raise ValueError(f"unexpected item level or changed tooltip text for row {row}")

    def extract_tile(entry: dict) -> tuple[int, int, bytes]:
        rgba = (dump_dir / entry["file"]).read_bytes()
        if len(rgba) != width * height * 4:
            raise ValueError(f"wrong RGBA length for {entry['file']}")
        bounds = entry.get("rect")
        if not isinstance(bounds, list) or len(bounds) != 4 or not all(
            type(n) in (float, int) and math.isfinite(n) for n in bounds
        ):
            raise ValueError("invalid tooltip rectangle")
        rx, ry, rw, rh = bounds
        if rx < 0 or ry < 0 or rw <= 0 or rh <= 0 or rx + rw > width or ry + rh > height:
            raise ValueError("tooltip rectangle outside frame")
        rect = (
            int(rx) - margin,
            int(ry) - margin,
            int(rx + rw) + margin,
            int(ry + rh) + margin,
        )
        return crop_rgba(rgba, width, height, rect)

    off_tiles = [extract_tile(c) for c in off.values()]
    on_tiles = [extract_tile(on[row]) for row in off]
    interleaved = []
    for off_tile, on_tile in zip(off_tiles, on_tiles):
        interleaved.append(off_tile)
        interleaved.append(on_tile)

    out_dir.mkdir(parents=True, exist_ok=True)
    written: dict[str, str] = {}
    for name, tiles, cols in (
        ("sunder-18-off.png", off_tiles, 6),
        ("sunder-18-on.png", on_tiles, 6),
        ("sunder-18-off-vs-on.png", interleaved, 6),
    ):
        sw, sh, buf = compose_contact_sheet(tiles, columns=cols)
        target = out_dir / name
        target.write_bytes(encode_png_rgba(sw, sh, buf))
        written[name] = str(target)

    return {
        "charm_count": 18,
        "off_count": len(off),
        "on_count": len(on),
        "level_diff_ok": True,
        "sheets": written,
    }


def run_tooltip_matrix(args: argparse.Namespace) -> int:
    out_dir = Path(args.out).resolve()
    dump_dir = out_dir / "dump"
    sheets_dir = out_dir / "sheets"
    out_dir.mkdir(parents=True, exist_ok=True)

    # Never reuse a previous manifest or any of its frames.
    try:
        dump_dir.mkdir()
    except FileExistsError:
        dump_dir = Path(tempfile.mkdtemp(prefix="dump-", dir=out_dir))

    test_exe = Path(args.test_exe).resolve()
    env = base_env(
        {
            "D2R_UI_DUMP_DIR": str(dump_dir),
            "RUST_MIN_STACK": "67108864",
        }
    )
    argv = [str(test_exe), "--ignored", "--exact", "--test-threads=1", "--nocapture", TEST_SELECTOR]
    log_path = out_dir / "test.log"
    rc = run_logged(argv, log_path, cwd=test_exe.parent, env=env, timeout_s=args.cap)

    verdict: dict[str, object] = {"exit_code": rc, "selector": TEST_SELECTOR, "dump": str(dump_dir), "passed": False}
    if rc == 0:
        try:
            lines = log_path.read_text(encoding="utf-8", errors="replace").splitlines()
            # With --nocapture, diagnostics can appear between the selector and its result.
            if not any(s.startswith(f"test {TEST_SELECTOR} ...") for s in lines) or not any(
                s.startswith("test result: ok. 1 passed; 0 failed; 0 ignored;") for s in lines
            ):
                raise ValueError("missing successful exact tooltip test")
            verdict.update(build_contact_sheets(dump_dir, sheets_dir))
            verdict["passed"] = True
        except (OSError, ValueError, OverflowError) as error:
            verdict["error"] = str(error)
    write_verdict(out_dir / "verdict.json", verdict)
    print(f"tooltip_matrix: exit={rc} passed={verdict['passed']}")
    return 0 if verdict["passed"] else 1


def add_parser(subparsers: argparse._SubParsersAction) -> None:
    p = subparsers.add_parser("tooltip-matrix", help="Run 18-charm Sunder tooltip DX12 verification (off and on)")
    p.add_argument("--test-exe", required=True, help="Path to d2r_client test binary")
    p.add_argument("--out", required=True, help="Output directory for dump, sheets, and verdict.json")
    p.add_argument("--cap", type=int, default=180, help="Timeout in seconds")
    p.set_defaults(func=run_tooltip_matrix)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    add_parser(ap.add_subparsers(dest="cmd", required=True))
    ns = ap.parse_args(["tooltip-matrix", *sys.argv[1:]])
    raise SystemExit(ns.func(ns))
