"""Offline unit tests for scripts/gpu_harness.

Run with:
    python -I scripts/test_gpu_harness.py
"""
from __future__ import annotations

import json
import socket
import struct
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts import release_privacy
from scripts.gpu_harness import (
    __main__ as cli,
    blood_moor_walk,
    chronicle_portal,
    colossal_jewels,
    colossal_summit,
    common,
    devtools,
    diablo_clone,
    gateway_restart,
    heavy_armor_drift,
    mosaic_assassin,
    realm_char_create,
    tooltip_matrix,
    warlock_lifecycle,
)


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _make_d2s(version: int, class_id: int, level: int = 1) -> bytes:
    buf = bytearray(765)
    struct.pack_into("<3I", buf, 0, 0xAA55AA55, version, len(buf))
    if version >= 104:
        buf[24] = class_id
        buf[27] = level
    else:
        buf[40] = class_id
        buf[43] = level
    checksum = 0
    for i, b in enumerate(buf):
        checksum = ((checksum << 1) + (checksum >> 31) + (0 if 12 <= i < 16 else b)) & 0xFFFFFFFF
    struct.pack_into("<I", buf, 12, checksum)
    return bytes(buf)


class CommonMetricsTests(unittest.TestCase):
    def test_png_encode_crop_and_contact_sheet(self):
        w, h = 16, 12
        buf = bytes([10, 20, 30, 255] * (w * h))
        cw, ch, cropped = common.crop_rgba(buf, w, h, (2, 2, 10, 8))
        self.assertEqual((cw, ch), (8, 6))
        sw, sh, sheet = common.compose_contact_sheet([(cw, ch, cropped), (cw, ch, cropped)], columns=2, padding=4)
        self.assertEqual((sw, sh), (4 + 2 * (8 + 4), 4 + 6 + 4))
        png = common.encode_png_rgba(sw, sh, sheet)
        self.assertTrue(png.startswith(b"\x89PNG\r\n\x1a\n"))
        self.assertIn(b"IHDR", png)
        self.assertIn(b"IEND", png)

    def test_aba_backjump_distinguishes_smooth_and_oscillating_frames(self):
        smooth = [bytes([i * 10] * 16) for i in range(6)]
        res_smooth = common.count_aba_backjumps(smooth)
        self.assertEqual(res_smooth["backjumps"], 0)
        self.assertGreater(res_smooth["median_ratio"], 1.5)

        flicker = [bytes([10 if i % 2 == 0 else 40] * 16) for i in range(6)]
        res_flicker = common.count_aba_backjumps(flicker)
        self.assertEqual(res_flicker["backjumps"], 4)
        self.assertLess(res_flicker["median_ratio"], 0.1)

    def test_grass_trace_monotonicity(self):
        good = (
            "grass trace s 0.7796 cb10.2w 0.7796\n"
            "grass trace s 1.1387 cb10.2w 1.1387\n"
            "world scene ready at 2326 ms\n"
            "grass trace s 1.0281 cb10.2w 1.0281\n"
            "grass trace s 2.1050 cb10.2w 2.1050\n"
            "grass trace s 29.8574 cb10.2w 29.8574\n"
            "hand: SaveExit chose=Ok(()) quit_requested=true\n"
            "grass trace s 0.3627 cb10.2w 0.3627\n"
        )
        ok = common.check_grass_time_monotonic(good)
        self.assertTrue(ok["monotonic"])
        self.assertEqual(ok["samples"], 3)

        bad = "grass trace: time=1.000\ngrass trace: time=1.050\ngrass trace: time=1.010\n"
        res = common.check_grass_time_monotonic(bad)
        self.assertFalse(res["monotonic"])
        self.assertEqual(len(res["regressions"]), 1)

    def test_grass_trace_ignores_concurrent_stderr_interleave(self):
        interleaved = (
            "world scene ready at 2326 ms\n"
            "grass trace s 3.2373 cb10.2w 3.2373 wind55 [1.000 0.000 0.000 0.500]\n"
            "grass trace s 906 primeline t 9186 plan census window id 18: 333 textures\n"
            "3.2659 cb10.2w 3.2659 wind55 [1.000 0.000 0.000 0.500]\n"
            "grass trace s 3.2993 cb10.2w 3.2993 wind55 [1.000 0.000 0.000 0.500]\n"
            "hand: SaveExit chose=Ok(()) quit_requested=true\n"
        )
        ok = common.check_grass_time_monotonic(interleaved)
        self.assertTrue(ok["monotonic"], ok)
        self.assertEqual(ok["samples"], 2)
        self.assertEqual(ok["regressions"], [])

        real_regression = (
            "world scene ready at 2326 ms\n"
            "grass trace s 3.2373 cb10.2w 3.2373\n"
            "grass trace s 906 primeline t 9186 plan census\n"
            "grass trace s 3.1000 cb10.2w 3.1000\n"
            "hand: SaveExit chose=Ok(()) quit_requested=true\n"
        )
        bad = common.check_grass_time_monotonic(real_regression)
        self.assertFalse(bad["monotonic"])
        self.assertEqual(bad["samples"], 2)
        self.assertEqual(len(bad["regressions"]), 1)

    def test_present_trace_summary_and_window(self):
        log = "\n".join(
            [
                "d2r-client present: t_us=1000000 dt_us=16000 mouse=0 area=2 world=1",
                "d2r-client present: t_us=1016000 dt_us=17000 mouse=0 area=2 world=1",
                "d2r-client present: t_us=1033000 dt_us=25000 mouse=0 area=2 world=1",
                "d2r-client present: t_us=3000000 dt_us=15000 mouse=0 area=2 world=1",
            ]
        )
        samples = common.parse_present_trace(log)
        self.assertEqual(len(samples), 4)
        win = common.window_frame_times(samples, center_ms=1020.0, half_window_ms=100.0)
        self.assertEqual(len(win), 3)
        stats = common.summarize_frame_times(win)
        self.assertEqual(stats["max_ms"], 25.0)
        self.assertEqual(stats["median_ms"], 17.0)

    def test_d2s_header_inspection(self):
        with tempfile.TemporaryDirectory() as tmp:
            p105 = Path(tmp) / "Ash.d2s"
            p105.write_bytes(_make_d2s(105, 7, 1))
            info = common.inspect_d2s_header(p105)
            self.assertEqual(info["version"], 105)
            self.assertEqual(info["class_id"], 7)
            self.assertEqual(info["level"], 1)
            self.assertTrue(info["checksum_ok"])

            p96 = Path(tmp) / "Classic.d2s"
            p96.write_bytes(_make_d2s(96, 3, 50))
            info96 = common.inspect_d2s_header(p96)
            self.assertEqual(info96["version"], 96)
            self.assertEqual(info96["class_id"], 3)
            self.assertEqual(info96["level"], 50)
            self.assertTrue(info96["checksum_ok"])


class HarnessModuleTests(unittest.TestCase):
    def test_cli_registers_all_subcommands(self):
        parser = cli.build_parser()
        subparsers = [a for a in parser._actions if isinstance(a, unittest.mock.MagicMock) or getattr(a, "choices", None)]
        choices = set(subparsers[0].choices.keys())
        expected = {
            "blood-moor-walk",
            "realm-char-create",
            "tooltip-matrix",
            "diablo-clone",
            "gateway-restart",
            "chronicle-portal",
            "heavy-armor-drift",
            "warlock-lifecycle",
            "mosaic-assassin",
            "colossal-summit",
            "colossal-jewels",
        }
        self.assertEqual(choices, expected)

    def test_blood_moor_walk_script_and_analysis(self):
        self.assertEqual(blood_moor_walk.AA_ENV_MAP, {"off": "0", "smaa-1x": "2", "smaa-t2x": "3"})
        phases = blood_moor_walk.parse_phases("still:8,sweep:12,still:6,sweep:8")
        script = blood_moor_walk.build_hand_script(phases)
        self.assertIn("level:45:2", script)
        self.assertIn("sweep:12", script)
        self.assertIn("rec:0.5", script)
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "client.log"
            log.write_text(
                "world scene ready at 2000 ms\ngrass trace s 0.50 cb10.2w 0.50\ngrass trace s 0.52 cb10.2w 0.52\nd2r-client present: t_us=500000 dt_us=16666\nhand: SaveExit chose=Ok(()) quit_requested=true\n",
                encoding="utf-8",
            )
            smooth = [bytes([i * 8] * 8) for i in range(5)]
            res = blood_moor_walk.analyze_run(log, smooth)
            self.assertTrue(res["passed"])

    def test_realm_char_create_log_verification(self):
        with tempfile.TemporaryDirectory() as tmp:
            d1, d2 = Path(tmp) / "c1", Path(tmp) / "c2"
            d1.mkdir()
            d2.mkdir()
            (d1 / "01-select-initial.png").write_bytes(b"png")
            (d2 / "01-select-initial.png").write_bytes(b"png")
            log1 = (
                "REALM_LOOP: created character visible idx=0 name=\"StarterSorc\" class=1 rows=1\n"
                "hand: HeroState lvl_str_ene_dex_vit=(Some(1), Some(10), Some(35), Some(25), Some(10)) "
                "stat_pts=None skill_pts=None gold=Some(0) belt=0([]) merc=None tomes=[] recent_chat=[] "
                "class=Some(1) left_skill=Some(0) right_skill=Some(36)\n"
                "hand: HeroState lvl_str_ene_dex_vit=(Some(1), Some(10), Some(35), Some(25), Some(10)) "
                "stat_pts=None skill_pts=None gold=Some(0) belt=0([]) merc=None tomes=[] recent_chat=[] "
                "class=Some(1) left_skill=Some(0) right_skill=Some(0)\n"
            )
            log2 = (
                "REALM_LOOP: 01-select-initial rows=1 selected=Some(0) looks=1\n"
                "hand: HeroState lvl_str_ene_dex_vit=(Some(1), Some(10), Some(35), Some(25), Some(10)) "
                "stat_pts=None skill_pts=None gold=Some(0) belt=0([]) merc=None tomes=[] recent_chat=[] "
                "class=Some(1) left_skill=Some(0) right_skill=Some(0)\n"
            )
            res = realm_char_create.verify_two_process_logs(
                log1, log2, expected_class=1, expected_right_skill=0, create_dir=d1, rejoin_dir=d2
            )
            self.assertTrue(res["passed"], res)

    def _tooltip_dump(self, dump):
        dump.mkdir(parents=True, exist_ok=True)
        captures = []
        for row in [*range(401, 407), *range(426, 438)]:
            for show in (False, True):
                tag = "on" if show else "off"
                name = f"sunder_{row}_{tag}_4x4.rgba"
                (dump / name).write_bytes(bytes([row - 400, int(show), 0, 255]) * 16)
                body = [f"Charm {row}", "Grand Charm", "Required Level: 75"]
                if show:
                    body.insert(2, "Item Level: 83")
                captures.append(dict(row=row, show_item_level=show, file=name, rect=[0, 0, 2, 2], body=body))
        data = dict(width=4, height=4, captures=captures)
        (dump / "manifest.json").write_text(json.dumps(data), encoding="utf-8")
        return data

    def test_tooltip_matrix_builds_18_off_and_18_on_contact_sheets(self):
        with tempfile.TemporaryDirectory() as tmp:
            dump, sheets = Path(tmp) / "dump", Path(tmp) / "sheets"
            data = self._tooltip_dump(dump)
            captures = data["captures"]
            captures[1::2] = reversed(captures[1::2])
            (dump / "manifest.json").write_text(json.dumps(data), encoding="utf-8")
            with mock.patch.object(tooltip_matrix, "compose_contact_sheet", wraps=common.compose_contact_sheet) as compose:
                report = tooltip_matrix.build_contact_sheets(dump, sheets)
            pairs = compose.call_args.args[0]
            self.assertEqual([tile[2][:2] for tile in pairs],
                             [bytes([row - 400, mode]) for row in [*range(401, 407), *range(426, 438)] for mode in (0, 1)])
            self.assertEqual((report["off_count"], report["on_count"]), (18, 18))
            self.assertTrue(report["level_diff_ok"])
            for name in ("sunder-18-off.png", "sunder-18-on.png", "sunder-18-off-vs-on.png"):
                p = sheets / name
                self.assertTrue(p.is_file() and p.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"))

    def test_tooltip_matrix_rejects_bad_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            dump = Path(tmp) / "dump"
            for case in ("duplicate", "wrong row", "mode", "level", "twice", "title", "off level", "short", "rect", "file"):
                with self.subTest(case=case):
                    data = self._tooltip_dump(dump)
                    off, on, _, other = data["captures"][:4]
                    if case == "duplicate":
                        data["captures"][1] = other
                    elif case == "wrong row":
                        off["row"] = on["row"] = 407
                    elif case == "mode":
                        on["show_item_level"] = 1
                    elif case == "level":
                        on["body"][2] = "Item Level: 75"
                    elif case == "twice":
                        on["body"].append("Item Level: 83")
                    elif case == "title":
                        on["body"][0] = "Other charm"
                    elif case == "off level":
                        off["body"].append("Item Level: 83")
                        on["body"].append("Item Level: 83")
                    elif case == "short":
                        (dump / on["file"]).write_bytes(bytes(60))
                    elif case == "rect":
                        on["rect"] = [-1, 0, 2, 2]
                    else:
                        on["file"] = other["file"]
                    (dump / "manifest.json").write_text(json.dumps(data), encoding="utf-8")
                    with self.assertRaises(ValueError):
                        tooltip_matrix.build_contact_sheets(dump, Path(tmp) / "sheets", margin=0)

    def test_tooltip_matrix_requires_fresh_dump_and_selected_test(self):
        from argparse import Namespace

        with tempfile.TemporaryDirectory() as tmp:
            args = Namespace(out=tmp, test_exe="unused", cap=1)
            self._tooltip_dump(Path(tmp) / "dump")
            passed = f"test {tooltip_matrix.TEST_SELECTOR} ... diagnostics\nok\ntest result: ok. 1 passed; 0 failed; 0 ignored;"
            for fresh, log, expected in ((False, passed, 1), (True, "running 0 tests", 1),
                                         (True, passed.replace(tooltip_matrix.TEST_SELECTOR, "other"), 1), (True, passed, 0)):
                def fake_run(argv, log_path, *, env, **kwargs):
                    log_path.write_text(log, encoding="utf-8")
                    if fresh:
                        self._tooltip_dump(Path(env["D2R_UI_DUMP_DIR"]))
                    return 0

                with self.subTest(fresh=fresh, log=log), mock.patch.object(tooltip_matrix, "run_logged", fake_run):
                    self.assertEqual(tooltip_matrix.run_tooltip_matrix(args), expected)
                    self.assertEqual(json.loads((Path(tmp) / "verdict.json").read_text())["passed"], expected == 0)

    def test_diablo_clone_script_and_log_verification(self):
        steps = diablo_clone.build_clone_steps(111)
        self.assertIn("VendorSell", steps)
        self.assertIn("WaypointTravel 111", steps)
        log = (
            'move script: akara.sell: VendorSell item 1 Some(ItemCode("rin")) from Bag { column: 0, row: 0 }\n'
            "1 Stones of Jordan Sold to Merchants\n"
            "realm clone: walk received (pending=1)\n"
            "move script: clone.hunt: hunt diabloclone: unit 901 at (3778, 5075), d 4\n"
        )
        verdict = diablo_clone.verify_clone_log(log)
        self.assertTrue(verdict["passed"], verdict)

        # Missing clone must not false-positive on the Hunt log line.
        miss_log = (
            'move script: akara.sell: VendorSell item 1 Some(ItemCode("rin")) from Bag { column: 0, row: 0 }\n'
            "move script: clone.hunt: hunt diabloclone: no living monster of that kind is known (hero (3778, 5089))\n"
        )
        miss = diablo_clone.verify_clone_log(miss_log)
        self.assertTrue(miss["sold_ring"])
        self.assertFalse(miss["clone_spawned"])
        self.assertFalse(miss["passed"])

    def test_chronicle_portal_script_and_switching_cost(self):
        steps = chronicle_portal.build_chronicle_portal_steps(record=True)
        self.assertIn("ChronicleReward runeword on", steps)
        self.assertIn("ChronicleReward runeword off", steps)
        log = "\n".join(
            [
                "move script: portal.default_cast: TownPortal",
                "d2r-client present: t_us=5000000 dt_us=16500",
                "move script: portal.enable: chronicle reward kind=Runeword enabled=true gen=2 mask_before=0x0 mask_after=0x4 t_ms=5020",
                "d2r-client present: t_us=5020000 dt_us=19000",
                "move script: portal.chronicle_cast: TownPortal",
                "move script: portal.disable: chronicle reward kind=Runeword enabled=false gen=2 mask_before=0x4 mask_after=0x0 t_ms=8000",
                "d2r-client present: t_us=8005000 dt_us=17500",
                "move script: portal.restore_cast: TownPortal",
            ]
        )
        res = chronicle_portal.analyze_chronicle_portal_log(log)
        self.assertTrue(res["passed"], res)
        self.assertEqual(len(res["switch_frame_times"]), 2)
        self.assertEqual(res["switch_frame_times"][0]["frame_times"]["max_ms"], 19.0)

    def test_heavy_armor_drift_pair_analysis(self):
        with tempfile.TemporaryDirectory() as tmp:
            heavy = Path(tmp) / "heavy.csv"
            light = Path(tmp) / "light.csv"
            # Heavy moves 6 subtiles/s in segment 3; light moves 9 subtiles/s; both settle to <=0.2 drift.
            heavy_rows = ["ms,segment,down,cursor_x,cursor_y,hero_x,hero_y,server_x,server_y"]
            light_rows = ["ms,segment,down,cursor_x,cursor_y,hero_x,hero_y,server_x,server_y"]
            for step in range(11):
                ms = step * 500
                heavy_rows.append(f"{ms},3,1,960,540,{100 + step * 3.0},100,{100 + step * 3.0},100")
                light_rows.append(f"{ms},3,1,960,540,{100 + step * 4.5},100,{100 + step * 4.5},100")
            # Early segment 4 deceleration (before settle_ms) must not fail post-stop drift.
            light_rows.append("5500,4,0,960,540,141.0,100.0,145.0,100.0")
            for seg in (4, 5):
                for step in range(4):
                    ms = 5500 + (seg - 4) * 2000 + (step + 1) * 450
                    heavy_rows.append(f"{ms},{seg},0,960,540,130.1,100.1,130.0,100.0")
                    light_rows.append(f"{ms},{seg},0,960,540,145.1,100.0,145.0,100.0")
            heavy.write_text("\n".join(heavy_rows) + "\n", encoding="utf-8")
            light.write_text("\n".join(light_rows) + "\n", encoding="utf-8")
            verdict = heavy_armor_drift.analyze_drift_pair(heavy, light)
            self.assertTrue(verdict["passed"], verdict)
            self.assertLess(
                verdict["heavy"]["speed"]["speed_subtiles_per_s"],
                verdict["light"]["speed"]["speed_subtiles_per_s"],
            )

    def test_warlock_lifecycle_verification(self):
        with tempfile.TemporaryDirectory() as tmp:
            saves_dir = Path(tmp) / "d2r-saves"
            saves_dir.mkdir()
            save = saves_dir / "warlock-6b201a1f-65c9acdd.d2s"
            save.write_bytes(_make_d2s(105, 7, 1))
            log1 = (
                'tcpip-auto: created warlock "AshWarlock" class=7\n'
                "move script: warlock.select: SelectRight { skill: 395 }\n"
                "move script: warlock.cast: CastRight { dx: 6, dy: 0 }\n"
                "hand: HeroState lvl_str_ene_dex_vit=(Some(1), Some(15), Some(20), Some(20), Some(25)) "
                "stat_pts=None skill_pts=None gold=Some(0) belt=4([]) merc=None tomes=[] recent_chat=[] "
                "class=Some(7) left_skill=Some(0) right_skill=Some(395)\n"
                f"tcpip-ui: save 1 of 765 bytes written to {save}\n"
            )
            found = warlock_lifecycle.find_written_warlock_save(log1, [saves_dir], "AshWarlock")
            self.assertEqual(found, save)
            info = common.inspect_d2s_header(found)
            log2 = (
                "hand: HeroState lvl_str_ene_dex_vit=(Some(1), Some(15), Some(20), Some(20), Some(25)) "
                "stat_pts=None skill_pts=None gold=Some(0) belt=4([]) merc=None tomes=[] recent_chat=[] "
                "class=Some(7) left_skill=Some(0) right_skill=Some(395)\n"
            )
            verdict = warlock_lifecycle.verify_warlock_lifecycle(log1, log2, info)
            self.assertTrue(verdict["passed"], verdict)

    def test_gateway_restart_supervisor_roundtrip_with_mock_processes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "store" / "realm.redb"
            ports = gateway_restart.ServicePorts(
                bncs=_free_port(),
                mcp=_free_port(),
                store=_free_port(),
                game=_free_port(),
            )
            # Mock gateway binds bncs + store, touches db, and exits 0 on stdin EOF.
            mock_gw = (
                "import socket, sys, pathlib; "
                f"p=pathlib.Path({str(db)!r}); p.parent.mkdir(parents=True, exist_ok=True); "
                "p.write_bytes(p.read_bytes() + b'epoch' if p.exists() else b'epoch'); "
                f"s1=socket.socket(); s1.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s1.bind(('127.0.0.1', {ports.bncs})); s1.listen(1); "
                f"s2=socket.socket(); s2.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s2.bind(('127.0.0.1', {ports.store})); s2.listen(1); "
                "sys.stdin.read(); s1.close(); s2.close()"
            )
            # Mock game server binds game port and exits 0 on stdin EOF.
            mock_srv = (
                "import socket, sys; "
                f"s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(('127.0.0.1', {ports.game})); s.listen(1); "
                "sys.stdin.read(); s.close()"
            )
            # Mock client creates <nonce>.closed, waits for <nonce>.reopened, and exits 0.
            mock_client = (
                "import os, pathlib, time, sys\n"
                "sync = pathlib.Path(os.environ['D2R_GATEWAY_SUPERVISOR_SYNC'])\n"
                "nonce = os.environ['D2R_GATEWAY_SUPERVISOR_NONCE']\n"
                "(sync / f'{nonce}.closed').write_bytes(b'')\n"
                "reopened = sync / f'{nonce}.reopened'\n"
                "end = time.monotonic() + 30\n"
                "while time.monotonic() < end and not reopened.is_file():\n"
                "    time.sleep(0.05)\n"
                "sys.exit(0 if reopened.is_file() else 2)\n"
            )
            verdict = gateway_restart.supervise_restart(
                client_argv=[sys.executable, "-I", "-c", mock_client],
                gateway_argv=[sys.executable, "-I", "-c", mock_gw],
                server_argv=[sys.executable, "-I", "-c", mock_srv],
                work_root=root / "work",
                database_path=db,
                ports=ports,
                timeout_s=45.0,
            )
            self.assertTrue(verdict["passed"], verdict)
            self.assertTrue(verdict["restarted"])
            self.assertEqual(verdict["epoch1_exits"], [0, 0])
            self.assertEqual(verdict["epoch2_exits"], [0, 0])
            self.assertGreater(verdict["store_bytes_after"], verdict["store_bytes_before"])

    def test_chronicle_portal_render_dx12_analysis(self):
        with tempfile.TemporaryDirectory() as tmp:
            frames = Path(tmp) / "frames"
            frames.mkdir()
            for name in chronicle_portal.RENDER_EXPECTED_PNGS:
                (frames / name).write_bytes(b"\x89PNG\r\n\x1a\n")
            log = "\n".join(
                [
                    "phase 00-off confirmed masks [0, 0]",
                    "phase 01-local confirmed masks [7, 0]",
                    "portal-host-frame 01-local/000 elapsed_ms=14.250",
                    "phase 02-peer confirmed masks [0, 7]",
                    "phase 03-split confirmed masks [2, 1]",
                    "phase 04-off confirmed masks [0, 0]",
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
                ]
            )
            res = chronicle_portal.analyze_render_cosmetics(log, frames)
            self.assertTrue(res["passed"], res)
            self.assertEqual(res["missing_pngs"], [])
            self.assertEqual(res["max_switch_frame_ms"], 14.25)

    def test_mosaic_assassin_script_and_log_analysis(self):
        steps = mosaic_assassin.build_mosaic_steps()
        self.assertIn("AwaitLevel 3", steps)
        self.assertIn("skill:0.4:280", steps)
        self.assertIn("skill:0.4:255", steps)
        log = "\n".join(
            [
                "move script: mosaic.arrive: level 3 ready (in_town Some(false))",
                "melee: press 1200 ms Right skill 280 unit 99: in reach -> written at once",
                "[d2gs-header] seq=210 subsystem=d2gs phase=world dir=s2c opcode=0xa8 outcome=decoded len=15",
                "clientwire: held overlay progressive_other_1 (row 236) on Local { id: 1, assignment: SkillOwner { unit: 1, generation: 1 } }: started",
                "melee: press 4500 ms Right skill 255 unit 99: in reach -> written at once",
                "[d2gs-header] seq=250 subsystem=d2gs phase=world dir=s2c opcode=0x4d outcome=decoded len=17",
                "sound trace voice 12",
            ]
        )
        debug_events = [
            {"op": "warp", "ok": True, "level": 3},
            {"op": "spawn-monster", "ok": True, "class": 5, "guid": 99},
        ]
        res = mosaic_assassin.analyze_mosaic_log(log, debug_events)
        self.assertTrue(res["passed"], res)
        self.assertEqual(res["charge_overlays_started"], ["progressive_other_1"])
        self.assertEqual(res["finisher_casts"], 1)

        all_steps = mosaic_assassin.build_all_stacks_mosaic_steps(record=True)
        for skill_id in (254, 255, 259, 265, 269, 270, 274, 275, 280):
            self.assertIn(f"skill:0.25:{skill_id}", all_steps)
        self.assertIn("rec:0.4", all_steps)
        all_log = "\n".join(
            [
                "move script: mosaic.arrive: level 3 ready (in_town Some(false))",
                "clientwire: held overlay progressive_damage_3 (row 232) on Local { id: 1 }: started",
                "clientwire: held overlay progressive_steal_3 (row 235) on Local { id: 1 }: started",
                "clientwire: held overlay progressive_fire_3 (row 241) on Local { id: 1 }: started",
                "clientwire: held overlay progressive_lightning_3 (row 251) on Local { id: 1 }: started",
                "clientwire: held overlay progressive_cold_3 (row 246) on Local { id: 1 }: started",
                "clientwire: held overlay progressive_other_3 (row 238) on Local { id: 1 }: started",
                "melee: press 1000 ms Right skill 255 unit 10",
                "melee: press 2000 ms Right skill 270 unit 10",
                "world player cast (equip) skill 275: dragon flight ht2_dragonflight_start -> ht2_dragonflight_kick (ht2 family, 0.933 s)",
                *[f"[d2gs-header] opcode=0xa3 outcome=decoded len=24" for _ in range(12)],
                "d2r-client world: Assassin Martial Arts release skill 254 charge 3 at [10.0, 20.0]: 2/2 units",
                "d2r-client world: Assassin Martial Arts release skill 259 charge 3 at [10.0, 20.0]: 6/6 units",
                "d2r-client world: Assassin Martial Arts release skill 265 charge 3 at [10.0, 20.0]: 1/1 units",
                "d2r-client world: Assassin Martial Arts release skill 269 charge 3 at [10.0, 20.0]: 24/24 units",
                "d2r-client world: Assassin Martial Arts release skill 274 charge 3 at [10.0, 20.0]: 6/6 units",
                "d2r-client world: Assassin Martial Arts release skill 280 charge 1 at [10.0, 20.0]: 8/8 units",
                "d2r-client world: Assassin Martial Arts release skill 280 charge 2 at [10.0, 20.0]: 8/8 units",
                "d2r-client world: Assassin Martial Arts release skill 280 charge 3 at [10.0, 20.0]: 16/16 units",
                *[f"sound trace: started cue_{i} voice {i}" for i in range(25)],
            ]
        )
        all_dbg = [{"op": "warp", "ok": True, "level": 3}] + [
            {"op": "spawn-monster", "ok": True, "class": 9, "guid": 100 + i} for i in range(6)
        ]
        all_res = mosaic_assassin.analyze_mosaic_log(all_log, all_dbg, all_stacks=True)
        self.assertTrue(all_res["passed"], all_res)
        self.assertEqual(all_res["finisher_skills_seen"], [255, 270, 275])
        self.assertEqual(all_res["dragon_flight_sequences"], 1)
        self.assertEqual(all_res["ma_units_started"], all_res["ma_units_expected"])
        self.assertEqual(all_res["ma_release_errors"], 0)
        self.assertEqual(all_res["withheld_kick_effects"], 0)

    def test_colossal_summit_script_and_log_analysis(self):
        steps = colossal_summit.build_summit_steps()
        self.assertIn("AwaitLevel 137", steps)
        self.assertIn("BossNav 583 2", steps)
        log = "\n".join(
            [
                "move script: summit.arrive: level 137 ready (in_town Some(false))",
                "move script: summit.altar_press: BossNav press rec=583 guid=12 mode=0",
                "monster admission unit 501 class=745",
                "monster admission unit 502 class=746",
                "monster admission unit 503 class=747",
            ]
        )
        # Cross-act warp returns ok=True with the pre-warp act/level before Act 5 finishes loading.
        debug_events = [{"op": "warp", "ok": True, "act": 0, "level": 1}]
        res = colossal_summit.analyze_summit_log(log, debug_events)
        self.assertTrue(res["passed"], res)
        self.assertTrue(res["warped_colossal_summit"])
        self.assertEqual(res["uber_ancient_classes_seen"], [745, 746, 747])

    def test_colossal_jewels_contact_sheets_and_live_analysis(self):
        with tempfile.TemporaryDirectory() as tmp:
            dump = Path(tmp) / "dump"
            sheets = Path(tmp) / "sheets"
            dump.mkdir()
            w, h = 64, 48
            rgba = bytes([50, 70, 90, 255] * (w * h))
            captures = [
                {
                    "row": 420,
                    "identified": False,
                    "show_item_level": False,
                    "file": "colossal_420_unid.rgba",
                    "rect": [10.0, 8.0, 30.0, 20.0],
                    "body": ["Jewel", "Unidentified"],
                }
            ]
            (dump / "colossal_420_unid.rgba").write_bytes(rgba)
            for row in range(420, 426):
                for show in (False, True):
                    tag = "on" if show else "off"
                    fname = f"colossal_{row}_{tag}.rgba"
                    (dump / fname).write_bytes(rgba)
                    body = [f"Colossal {row}", "Jewel", "Required Level: 75"]
                    if show:
                        body.insert(2, "Item Level: 110")
                    captures.append(
                        {
                            "row": row,
                            "identified": True,
                            "show_item_level": show,
                            "file": fname,
                            "rect": [10.0, 8.0, 30.0, 20.0],
                            "body": body,
                        }
                    )
            (dump / "manifest.json").write_text(
                json.dumps({"width": w, "height": h, "captures": captures}),
                encoding="utf-8",
            )
            report = colossal_jewels.build_colossal_jewel_contact_sheets(dump, sheets)
            self.assertEqual((report["off_count"], report["on_count"]), (6, 6))
            self.assertTrue(report["level_diff_ok"])
            for name in ("colossal-6-off.png", "colossal-6-on.png", "colossal-6-off-vs-on.png", "colossal-unid-and-6-on.png"):
                p = sheets / name
                self.assertTrue(p.is_file() and p.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"))

        live_log = "\n".join(
            [
                "items-parity jewel.pick_1: PickGround(Code) PASS cjw id 55 Bag { x: 2, y: 0 }",
                "items-parity jewel.identify_1: Identify(Code) PASS cjw id 55 identified=true row=Row(422) view=Some((\"Protector's Frost\", None))",
                "items-parity jewel.pick_2: PickGround(Code) PASS cjw id 56 Bag { x: 3, y: 0 }",
                "items-parity jewel.identify_2: Identify(Code) PASS cjw id 56 identified=true row=NotDecoded view=Some((\"Rune Eye\", None))",
            ]
        )
        live_res = colossal_jewels.analyze_live_jewel_log(
            live_log,
            [
                {"op": "spawn-item", "ok": True, "code": "cjw", "guid": 55},
                {"op": "spawn-item", "ok": True, "code": "cjw", "guid": 56},
            ],
        )
        self.assertTrue(live_res["passed"], live_res)
        self.assertEqual(live_res["identified_count"], 2)
        self.assertEqual(live_res["valid_colossal_rows"], [422])
        self.assertEqual(live_res["rare_fallback_count"], 1)

    def test_devtools_commands_go_through_the_client(self):
        # A stand-in for the client: it logs like one and answers as `src/mods/devtools/stdio.rs` does.
        stand_in = (
            "import json, sys\n"
            "print('level 1 ready', flush=True)\n"
            "asked = 0\n"
            "for line in sys.stdin:\n"
            "    body = json.loads(line)\n"
            "    number, op = body.pop('id'), body.pop('op')\n"
            "    asked += op == 'ready'\n"
            "    answer = {'id': number, 'op': op, 'ok': op != 'fly', **body}\n"
            "    if op == 'ready': answer['commands'] = ['warp'] if asked > 1 else []\n"
            "    if op == 'end': sys.exit(3)\n"
            "    print('devtools: {broken', flush=True)\n"
            "    print('devtools: ' + json.dumps(answer), flush=True)\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            mods = devtools.install(out / "mods")
            manifest = (mods / "devtools" / "mod.toml").read_text(encoding="utf-8")
            self.assertIn("enabled = true", manifest)
            self.assertTrue((mods / "devtools" / "server.wasm").read_bytes().startswith(b"\0asm"))
            self.assertEqual(devtools.client_env(mods)["D2R_DEVTOOLS_STDIN"], "1")
            log = out / "client.log"
            client = devtools.DevToolsClient([sys.executable, "-I", "-c", stand_in], log, cwd=out, env=common.base_env())
            try:
                self.assertEqual(client.wait_ready(10.0), ["warp"])
                self.assertEqual(client.run("warp", level=3)["level"], 3)
                with self.assertRaisesRegex(RuntimeError, "fly failed"):
                    client.run("fly")
                with self.assertRaisesRegex(RuntimeError, "the client ended"):
                    client.run("end", timeout_s=10.0)
                self.assertEqual(client.wait(timeout=10.0), 3)
            finally:
                if client.poll() is None:
                    client.kill()
                    client.wait(timeout=10.0)
                client.proc.stdin.close()
            self.assertIn("level 1 ready", log.read_text(encoding="utf-8"))

    def test_harness_sources_contain_no_private_paths_or_lan_ips(self):
        harness_dir = ROOT / "scripts" / "gpu_harness"
        for py_file in sorted(harness_dir.glob("*.py")):
            release_privacy.check_binary(py_file.name, py_file.read_bytes())


if __name__ == "__main__":
    import unittest.mock

    unittest.main()
