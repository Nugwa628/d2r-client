"""Offline publication tests. Run with python -I -B scripts/test_package_promotion.py and repeat with -O."""
import contextlib
import io
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package_playtest as pp
import test_release_gateway as gateway
from test_licence_inventory import (LINKED_FORKS, SERVER_CRATES, changed_fork, client_notices,
                                    install_reviewed_inputs, server_notices, rehashed)

REV = "a" * 40
SERVER = "b" * 40
BUILT = "2026-12-12T10:00:00Z"


def save(name, klass, last_byte=0):
    data = bytearray(800)
    struct.pack_into("<III", data, 0, 0xaa55aa55, 96, len(data))
    data[20:20 + len(name)] = name.encode()
    data[36], data[40], data[43], data[-1] = 0x20, klass, 99, last_byte
    struct.pack_into("<I", data, 12, pp.save_checksum(data))
    return bytes(data)


def d2r_save(name, klass, last_byte=0):
    data = bytearray(900)
    struct.pack_into("<III", data, 0, 0xaa55aa55, 105, len(data))
    data[20], data[21], data[24], data[27] = 0, 15, klass, 99
    data[248] = 3
    data[299:299 + len(name)] = name.encode()
    data[-1] = last_byte
    struct.pack_into("<I", data, 12, pp.save_checksum(data))
    return bytes(data)


class PromotionTests(unittest.TestCase):
    def setUp(self):
        install_reviewed_inputs(self)
        self.output = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.errors = self.enterContext(contextlib.redirect_stderr(io.StringIO()))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.private = self.root / "private"
        self.private.mkdir()
        self.enterContext(patch.object(tempfile, "gettempdir", return_value=str(self.private)))
        self.enterContext(patch.object(pp.LAYOUT, "path", return_value=self.root / "share"))
        self.enterContext(patch.object(pp.LAYOUT, "is_repo", return_value=True))
        self.enterContext(patch.object(pp.TS, "check", return_value=[]))
        self.enterContext(patch.object(pp.GATE, "client_stack_problem", return_value=None))
        self.saves = self.root / "saves"
        classic_dir = self.saves / pp.roster.CLASSIC_DIR
        d2r_dir = self.saves / pp.roster.D2R_DIR
        classic_dir.mkdir(parents=True)
        d2r_dir.mkdir(parents=True)
        self.classic_pins = {}
        for i, name in enumerate(("Hero", "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot")):
            path = classic_dir / f"{name}.d2s"
            data = save(name, i)
            path.write_bytes(data)
            self.classic_pins[path.name] = pp.sha(data)
        self.d2r_pins = {}
        for i, name in enumerate(("Hero", "Alpha", "Bravo", "Charlie", "Delta", "Echo", "MosaicSin", "TestWarlock")):
            path = d2r_dir / f"{name}.d2s"
            data = d2r_save(name, i)
            path.write_bytes(data)
            self.d2r_pins[path.name] = pp.sha(data)
        self.enterContext(patch.object(pp.roster, "CLASSIC_SAVE_SHA256", self.classic_pins))
        self.enterContext(patch.object(pp.roster, "D2R_SAVE_SHA256", self.d2r_pins))
        self.pins = pp.roster.archive_hashes()
        self.run = self.enterContext(patch.object(subprocess, "run", side_effect=self.smoke))
        pl, ps = pp.PL, pp.PS
        repos = {"d2r-client": {"head": REV}, "d2r-engine": {"head": "c" * 40},
                 pl.TRANSLATOR_REPO: {"head": "d" * 40}, "d2-proto": {"head": "e" * 40},
                 "casc-reader-rs": {"head": "f" * 40}}
        src = {"repos": repos, "primary": "d2r-client", "problems": [],
               "forks": LINKED_FORKS | {"unlinked": "2" * 40}}
        self.enterContext(patch.object(pp.LAYOUT, "sources", return_value=src))
        self.sources = pp.LAYOUT.flat(src)
        target = self.root / "target"
        release = target / "x86_64-pc-windows-msvc/release"
        release.mkdir(parents=True)
        programs = {}
        for program in pl.PROGRAMS:
            data = program.exe.encode()
            (release / program.exe).write_bytes(data)
            programs[program.exe] = {"workspace": pl.TRANSLATOR_REPO if program.gpl_ok else program.workspace,
                                     "package": program.package, "features": list(program.features),
                                     "crates": 15, "sha256": pp.sha(data)}
        self.runtime = gateway.install(self, self.root)
        launchers = self.root / "d2r-client/tools/package"
        launchers.mkdir()
        for name in (pp.PLAY_CMD, pp.IDS_CMD, pp.IDS_SH, *pp.PRESET_NAMES):
            pp.launcher_path(name, self.root / "d2r-client").write_bytes(pp.launcher_bytes(name))
        self.client = self.root / "licence-stage"
        self.server = self.root / "d2-server-stage"
        self.enterContext(patch.object(pl, "DXC_FILES", {"dxcompiler.dll": pp.sha(b"compiler")}))
        self.enterContext(patch.object(pl, "DXC_NOTICES", {k: pp.sha(k.encode()) for k in pl.DXC_NOTICES}))
        files = {name: name.encode() for name in pp.inventory.CLIENT_FILES}
        revisions = {k: self.sources[k] for k in (*pl.OWN_REPOS, pl.TRANSLATOR_REPO, "fork/wgpu", "fork/example-lib")}
        client_notices(self.root, revisions, programs, files)
        pl.write_stage(self.client, {"schema": pl.SCHEMA, "revisions": revisions, "dirty": [],
                       "files": {k: pp.sha(v) for k, v in files.items()}, "programs": programs}, files)
        sources = {ps.SERVER_REPO: SERVER, **{k: "2" * 40 for k in ps.PINNED}}
        server_files = {name: name.encode() for name in pp.inventory.SERVER_FILES}
        server_notices(server_files, sources)
        self.notices = files | server_files
        server = ps.write_stage(self.server,
                                {"revision": SERVER, "revision_text": f"{SERVER} {BUILT}\n".encode(),
                                 "built_utc": BUILT, "exe": b"server", "copy": None},
                                sources, server_files, len(SERVER_CRATES))
        template = self.root / "template.zip"
        with zipfile.ZipFile(template, "w") as z:
            z.writestr("dxcompiler.dll", b"compiler")
            for name in (*gateway.FILES, "Play-MadWars.cmd", "Play-TCPIP.cmd", "LocalRealm.ps1"):
                z.writestr(name, b"stale")
            for name in pl.DXC_NOTICES:
                z.writestr("licenses/DXC/" + name, name.encode())
        gate = self.root / "gate"
        self.path = gate / REV / "verdict.json"
        self.path.parent.mkdir(parents=True)
        shutdown = {"exit_code": 0, "killed": False, "failure": None}
        self.verdict = {
            "schema": pp.GATE.SCHEMA, "commit": REV, "result": "pass", "legs": "sfab",
            "dirty_tree": False, "sources": self.sources, "revisions": {k: v["head"] for k, v in repos.items()},
            "hard_failures": [], "coverage_failures": [], "rule_counts": {}, "legs_started": ["a", "b"],
            "coverage": {k: {"reached": True, "missing": []} for k in pp.GATE.SCENARIOS},
            "exit_code": 75, "leg_exit_codes": {"s": 0, "f": 75, "a": 0, "b": 75}, "route_started": True,
            "frontend": {"run": True, "shadow": 3, "milestones": {k: 1 for k, _ in pp.GATE.FRONTEND_MILESTONES}},
            "client_sha256": pp.sha(b"d2r-client.exe"), "realm_sha256": pp.sha(b"d2r-realm.exe"),
            "translator_sha256": pp.sha(b"dxbc-shader-translator.exe"), "dxcompiler_sha256": pp.sha(b"compiler"),
            "gateway_rev": gateway.REV, "gateway_sha256": gateway.DIGEST,
            "server": {"leg": "s", "result": "pass", "revision": SERVER, "sources": server["sources"],
                       "built_utc": BUILT, "stage_json_sha256": pp.sha((self.server / ps.STAGE_JSON).read_bytes()),
                       "sha256": pp.sha(b"server"), "bytes": 6, **shutdown,
                       "warm": shutdown | {"protocol": pp.GATE.CONTROL_PROTOCOL, "bye": True}},
        }
        self.path.write_text(json.dumps(self.verdict))
        self.lines = [f"Client revision {REV}",
                      *("Source " + line[7:] for line in pp.LAYOUT.manifest_lines(src) + ps.manifest_lines(server)[1:]),
                      f"Source d2-gateway {gateway.REV}",
                      f"Server {ps.EXE} SHA-256 verified.", "Packaged client SHA-256 verified. No realm connection made."]
        self.argv = ["package_playtest.py", "57a", str(template), "private purpose", "--branch", "private branch",
                     "--saves", str(self.saves), "--worktree", str(self.root), "--target-dir", str(target),
                     "--server-rev", SERVER, *gateway.ARGS, "--gate-root", str(gate), "--out", ""]
        self.enterContext(patch.object(sys, "argv", self.argv))
        self.count = 0

    def destination(self, existing):
        self.count += 1
        self.out = self.root / "share" / str(self.count)
        self.argv[-1] = str(self.out)
        self.archive = self.out / pp.zip_name(self.argv[1], REV[:9])
        self.sidecar = self.archive.with_suffix(".json")
        if existing:
            self.out.mkdir(parents=True)
            self.archive.write_bytes(b"old archive")
            self.sidecar.write_bytes(b"old metadata")
            (self.out / "unrelated").write_bytes(b"keep")
        self.before = self.inventory()

    def inventory(self):
        return {p.name: p.read_bytes() for p in self.out.iterdir()} if self.out.exists() else {}

    def smoke(self, cmd, *, cwd, **kwargs):
        self.assertEqual(self.inventory(), self.before)
        self.assertTrue(cwd.is_relative_to(self.private))
        self.assertEqual((cwd / "d2r-client.exe").read_bytes(), b"d2r-client.exe")
        if cmd[-1] == "-PackageCapabilities":
            self.assertEqual(cmd[-6:], ["-File", str(cwd / "LocalRealm.ps1"), "-RealmProfile", "3.4",
                                        "-Check", "-PackageCapabilities"])
            proof = f"3.4 realm CLI verified: {gateway.DIGEST} {pp.sha(b'server')}\r\n"
            return subprocess.CompletedProcess(cmd, 0, proof.encode(), b"")
        self.assertEqual(cmd[-1], "--check")
        proof = [] if cmd[3] == r".\Play.cmd" else [f"Gateway {gateway.REV} SHA-256 verified."]
        return subprocess.CompletedProcess(cmd, 0, "\n".join(self.lines + proof), "")

    def refused(self, code=1):
        for existing in (False, True):
            with self.subTest(existing=existing):
                self.destination(existing)
                self.assertEqual(pp.main(), code)
                self.assertEqual(self.inventory(), self.before)
                self.assertEqual(list(self.private.iterdir()), [])

    def refused_before_archive(self, code=2):
        with patch.object(zipfile, "ZipFile", wraps=zipfile.ZipFile) as opened:
            self.refused(code)
            for call in opened.call_args_list:
                self.assertEqual(call.args[1] if len(call.args) > 1 else call.kwargs.get("mode", "r"), "r")
        self.run.assert_not_called()

    def test_wrong_forks_even_with_matching_readme(self):
        for key, rev in (("fork/unrelated", "0" * 40), ("fork/unlinked", self.sources["fork/unlinked"]),
                         ("fork/example-lib", None)):
            with self.subTest(key=key), changed_fork(self.client, key, rev):
                self.refused_before_archive()

    def test_exact_licence_stage_fields(self):
        path = self.client / pp.PL.STAGE_JSON
        original = path.read_bytes()
        for keys, value in (
            (("unrelated",), "private-sentinel"), (("dirty",), {}), (("dirty",), None),
            (("revisions", "d2-proto"), None), (("revisions", "fork/wgpu"), REV),
            (("revisions", "casc-reader-rs"), self.sources["casc-reader-rs"]),
            (("programs", "extra.exe"), {}), (("programs", "d2r-realm.exe"), None),
            (("programs", "d2r-client.exe", "extra"), True), (("programs", "d2r-client.exe", "crates"), True),
            (("programs", "d2r-client.exe", "features"), []),
            (("programs", "dxbc-shader-translator.exe", "workspace"), "d2r-engine"),
        ):
            with self.subTest(keys=keys, value=value):
                record = field = json.loads(original)
                for key in keys[:-1]:
                    field = field[key]
                if value is None:
                    del field[keys[-1]]
                else:
                    field[keys[-1]] = value
                path.write_text(json.dumps(record))
                self.refused_before_archive()
        self.assertNotIn("private-sentinel", self.output.getvalue() + self.errors.getvalue())

    def test_server_revision_clock_must_match_stage(self):
        for timestamp in ("2000-01-01T00:00:00Z", BUILT.replace("Z", "+00:00")):
            with self.subTest(timestamp=timestamp):
                (self.server / pp.PS.REVISION).write_bytes(f"{SERVER} {timestamp}\n".encode())
                self.refused_before_archive()

    def rewrite_server_stage_and_gate(self, record):
        path = self.server / pp.PS.STAGE_JSON
        path.write_text(json.dumps(record))
        (self.server / pp.PS.REVISION).write_bytes(f"{SERVER} {record['built_utc']}\n".encode())
        leg = self.verdict["server"] | {"sources": record["sources"], "built_utc": record["built_utc"],
                                         "stage_json_sha256": pp.sha(path.read_bytes())}
        self.path.write_text(json.dumps(self.verdict | {"server": leg}))

    def test_matching_local_server_timestamp_with_offset(self):
        record = json.loads((self.server / pp.PS.STAGE_JSON).read_bytes())
        record["built_utc"] = BUILT.replace("Z", "+00:00")
        record["exe"]["release_copy"] = f"d2-server-{SERVER[:9]}.exe"
        self.rewrite_server_stage_and_gate(record)
        self.destination(False)
        self.assertEqual(pp.main(), 0)
        self.assertEqual(json.loads(self.sidecar.read_bytes())["d2_server"]["built_utc"], record["built_utc"])

    def test_invalid_server_metadata_even_with_matching_gate(self):
        original = json.loads((self.server / pp.PS.STAGE_JSON).read_bytes())
        for change in ({"extra": True}, {"exe": original["exe"] | {"extra": True}}, {"crates": 9999},
                       {"sources": original["sources"] | {"fork/unrelated": REV}},
                       {"built_utc": "2026-02-31T10:00:00Z"}, {"built_utc": "2026-12-12T10:00:00+01:00"}):
            with self.subTest(change=change):
                self.rewrite_server_stage_and_gate(original | change)
                self.refused_before_archive()

    def test_server_manifest_changed_after_gate(self):
        # All files and decoded fields still match. Leg s hashes the exact manifest bytes.
        path = self.server / pp.PS.STAGE_JSON
        original = path.read_bytes()
        path.write_bytes(original + b"\n")
        self.assertEqual(pp.PS.load_stage(self.server)[0], json.loads(original))
        self.refused_before_archive(3)

    def test_gate_requires_exact_server_stage_digest_and_build_time(self):
        for key, wrong in (("stage_json_sha256", "0" * 64), ("built_utc", "2000-01-01T00:00:00Z"),
                           ("built_utc", BUILT.replace("Z", "+00:00"))):
            for missing in (True, False):
                with self.subTest(key=key, wrong=wrong, missing=missing):
                    leg = self.verdict["server"] | {key: wrong}
                    if missing:
                        del leg[key]
                    self.path.write_text(json.dumps(self.verdict | {"server": leg}))
                    self.refused_before_archive(3)

    def test_rehashed_notices_refused_before_archive(self):
        for stage, module, key, old in (
            (self.client, pp.PL, "licenses/README.txt", b"AGPL-3.0-or-later"),
            (self.client, pp.PL, "licenses/crate-licences.txt", b"NOTICE.md"),
            (self.server, pp.PS, "licenses/d2-server/README.txt", b"d2-server.exe"),
        ):
            with self.subTest(key=key), rehashed(stage, module, key, old, b"private-sentinel"):
                self.refused_before_archive()
        self.assertNotIn("private-sentinel", self.output.getvalue() + self.errors.getvalue())

    def test_self_consistent_unreviewed_paths(self):
        for stage, module, prefix in ((self.client, pp.PL, "licenses"), (self.server, pp.PS, pp.PS.LICENCE_DIR)):
            manifest = stage / module.STAGE_JSON
            original = manifest.read_bytes()
            for extra in ("private-sentinel.log", "notices/.private-sentinel.json"):
                name = f"{prefix}/{extra}"
                with self.subTest(name=name):
                    data = b"private content"
                    (stage / name).write_bytes(data)
                    record = json.loads(original)
                    record["files"][name] = pp.sha(data)
                    manifest.write_text(json.dumps(record), encoding="utf-8")
                    # The normal stage hash and membership checks accept this input.
                    self.assertEqual(module.load_stage(stage)[-1][name], data)
                    self.refused_before_archive()
                    (stage / name).unlink()
                    manifest.write_bytes(original)
        self.assertNotIn("private-sentinel", self.output.getvalue() + self.errors.getvalue())

    def test_missing_reviewed_files_even_if_removed_from_manifest(self):
        for stage, module, name in (
            (self.client, pp.PL, "licenses/dxbc-shader-translator/dxbc-shader-translator-source.zip"),
            *self.notice_files(),
        ):
            with self.subTest(name=name):
                manifest = stage / module.STAGE_JSON
                original = manifest.read_bytes()
                record = json.loads(original)
                del record["files"][name]
                manifest.write_text(json.dumps(record), encoding="utf-8")
                path = stage / name
                data = path.read_bytes()
                path.unlink()
                self.refused_before_archive()
                path.write_bytes(data)
                manifest.write_bytes(original)

    def notice_files(self):
        for stage, module, names in ((self.client, pp.PL, pp.inventory.CLIENT_FILES),
                                     (self.server, pp.PS, pp.inventory.SERVER_FILES)):
            for name in sorted(names):
                if name.endswith("/NOTICE.md"):
                    yield stage, module, name

    def test_invalid_notices_refused_before_archive(self):
        for stage, module, name in self.notice_files():
            original = (stage / name).read_bytes()
            for bad in (b"", b"\xff[bad](private-sentinel)", b"[changed](private-sentinel)"):
                with self.subTest(name=name, bad=bad), rehashed(stage, module, name, original, bad):
                    self.refused_before_archive()
        self.assertNotIn("private-sentinel", self.output.getvalue() + self.errors.getvalue())

    def test_manifest_aliases_refused_before_loading(self):
        with patch.object(pp.PL, "load_stage", side_effect=AssertionError):
            for stage, module in ((self.client, pp.PL), (self.server, pp.PS)):
                manifest = stage / module.STAGE_JSON
                original = manifest.read_bytes()
                record = json.loads(original)
                name = next(iter(record["files"]))
                for alias in (name.swapcase(), name.replace("/", "//", 1)):
                    with self.subTest(alias=alias):
                        changed = json.loads(original)
                        changed["files"][alias] = changed["files"].pop(name)
                        manifest.write_text(json.dumps(changed), encoding="utf-8")
                        self.refused_before_archive()
                manifest.write_bytes(b'{"files":{},' + original[1:])
                self.refused_before_archive()
                manifest.write_bytes(original)

    def test_wrong_case_and_links_refused_before_loading(self):
        with patch.object(pp.PL, "load_stage", side_effect=AssertionError):
            for path in (self.client, self.server / "licenses/d2-server", self.client / "licenses/README.txt",
                         self.server / pp.PS.REVISION):
                with self.subTest(case=path):
                    changed = path.rename(path.with_name("temp")).rename(path.with_name(path.name.swapcase()))
                    self.refused_before_archive()
                    changed.rename(path.with_name("temp")).rename(path)
            outside = self.root / "outside"
            for path in (self.client / pp.PL.STAGE_JSON, self.server / "licenses/d2-server/README.txt"):
                with self.subTest(hardlink=path):
                    outside.hardlink_to(path)
                    self.refused_before_archive()
                    outside.unlink()
            for path in (self.client / "licenses", self.server):
                with self.subTest(link=path):
                    path.rename(outside)
                    if sys.platform == "win32":
                        import _winapi
                        _winapi.CreateJunction(str(outside), str(path))
                        self.refused_before_archive()
                        path.rmdir()
                    else:
                        path.symlink_to(outside, target_is_directory=True)
                        self.refused_before_archive()
                        path.unlink()
                    outside.rename(path)

    def test_promotes_verified_pair(self):
        for existing, label in ((False, "57a"), (True, "1.2.3-rc.2+build.4")):
            self.argv[1] = label
            self.destination(existing)
            self.assertEqual(pp.main(), 0)
            self.assertEqual(self.inventory().keys(), self.before.keys() | {self.archive.name, self.sidecar.name})
            meta = json.loads(self.sidecar.read_bytes())
            self.assertIn("private branch - private purpose", self.output.getvalue())
            self.assertTrue(self.output.getvalue().endswith(self.sidecar.read_text(encoding="utf-8")))
            self.assertEqual(self.errors.getvalue(), "")
            self.assertEqual(meta["archive"], self.archive.name)
            self.assertEqual(meta["sha256"], pp.sha(self.archive.read_bytes()))
            self.assertEqual(meta["bytes"], self.archive.stat().st_size)
            self.assertEqual(meta["launcher_check_exit"], 0)
            self.assertEqual(meta["launcher_unreported_sources"], [])
            with zipfile.ZipFile(self.archive) as z:
                self.assertIsNone(z.testzip())
                self.assertEqual(meta["file_count"], len(z.namelist()))
                build = json.loads(z.read("BUILD.json"))
                for key in ("sources", "release_gate", "d2_server", "licences", "zip_number", "save_sha256"):
                    self.assertEqual(meta[key], build[key])
                expected = self.pins
                self.assertEqual(build["save_sha256"], expected)
                self.assertEqual({name: pp.sha(z.read(name)) for name in z.namelist()
                                  if name.lower().endswith(".d2s")}, expected)
                self.assertEqual(build["release_gate"], {"status": "pass"})
                for key, value in pp.gateway_metadata(gateway.REV, gateway.DIGEST).items():
                    self.assertEqual((meta[key], build[key]), (value, value))
                self.assertTrue(z.read("d2r-realm.manifest").endswith(f"source d2-gateway {gateway.REV}\n".encode()))
                self.assertEqual(meta["binaries"][pp.GATEWAY_EXE], [len(gateway.EXE), gateway.DIGEST])
                for name, data in gateway.FILES.items():
                    self.assertEqual(z.read(name), data)
                self.assertEqual({name for name in z.namelist() if name.endswith((".cmd", ".ps1", ".sh"))},
                                 {pp.PLAY_CMD, pp.IDS_CMD, pp.IDS_SH, *pp.PRESET_NAMES})
                self.assertEqual(z.read(pp.IDS_CMD), pp.launcher_bytes(pp.IDS_CMD))
                self.assertEqual(z.read(pp.IDS_SH), pp.launcher_bytes(pp.IDS_SH))
                self.assertEqual(build["realm_presets"], {k: pp.sha(z.read(k)) for k in pp.PRESET_NAMES})
                self.assertEqual(build["d2_server"]["built_utc"], BUILT.replace("Z", "+00:00"))
                self.assertEqual(build["d2_server"]["stage_json_sha256"], self.verdict["server"]["stage_json_sha256"])
                self.assertEqual(build["licences"]["files"], 35)
                self.assertEqual(z.read("licenses/DXC.txt"), pp.PL.dxc_note().encode())
                for name, data in self.notices.items():
                    self.assertEqual(z.read(name), data)
                for name, (size, digest) in meta["binaries"].items():
                    self.assertEqual((size, digest), (len(z.read(name)), pp.sha(z.read(name))))
            self.assertEqual(list(self.private.iterdir()), [])
        self.assertEqual(self.run.call_count, 8)

    def test_offline_checks_alone_cannot_promote(self):
        def offline_only(cmd, **kwargs):
            if cmd[-1] == "-PackageCapabilities":
                return subprocess.CompletedProcess(cmd, 0, "\n".join(self.lines).encode(), b"")
            return self.smoke(cmd, **kwargs)

        self.run.side_effect = offline_only
        self.refused()
        self.argv.insert(2, "--ci-checked-sha256")
        self.output.seek(0)
        self.output.truncate()
        self.refused()
        self.assertEqual(self.output.getvalue(), "")

    def test_hosted_stdout_is_only_the_original_checked_digest(self):
        self.argv[1] = "1.2.3"
        self.argv.insert(2, "--ci-checked-sha256")
        promote = pp.promote

        def replace_pair(archive, out):
            self.assertEqual(self.output.getvalue(), "")
            self.checked = pp.sha(archive.read_bytes())
            promote(archive, out)
            with zipfile.ZipFile(self.archive, "a") as z:
                z.comment = b"changed after promotion"
            meta = json.loads(self.sidecar.read_bytes())
            meta.update(bytes=self.archive.stat().st_size, sha256=pp.sha(self.archive.read_bytes()))
            self.sidecar.write_text(json.dumps(meta))

        self.destination(False)
        with patch.object(pp, "promote", replace_pair):
            self.assertEqual(pp.main(), 0)
        self.assertNotEqual(self.checked, pp.sha(self.archive.read_bytes()))
        self.assertEqual(self.output.getvalue(), self.checked + "\n")
        self.assertIn("private branch - private purpose", self.errors.getvalue())

    def test_hosted_failures_emit_no_digest(self):
        self.argv.insert(2, "--ci-checked-sha256")
        with patch.object(pp, "promote", side_effect=OSError("promotion failed")):
            self.refused()
        self.lines = []
        self.refused()
        self.assertEqual(self.output.getvalue(), "")

    def test_unreviewed_roster_refused_before_staging(self):
        hero = self.saves / pp.roster.CLASSIC_DIR / "Hero.d2s"
        hero.write_bytes(save("Hero", 0, last_byte=1))
        self.assertEqual(len(pp.save_entries(self.saves)), 15)  # Valid headers and recomputed checksums.
        self.refused(2)
        hero.write_bytes(save("Hero", 0))
        (self.saves / "private-sentinel.txt").touch()
        self.refused(2)
        self.assertIn("invalid or unreviewed release roster", self.errors.getvalue())
        self.assertNotIn("private-sentinel", self.output.getvalue() + self.errors.getvalue())
        self.run.assert_not_called()

    def test_changed_hero_in_private_archive_refused_before_extraction(self):
        write = zipfile.ZipFile.writestr

        def substitute(z, name, data):
            write(z, name, save("Hero", 0, last_byte=1) if name == "1.14d-saves/Hero.d2s" else data)

        with patch.object(zipfile.ZipFile, "writestr", substitute), patch.object(zipfile.ZipFile, "extractall") as extract:
            self.refused()
            extract.assert_not_called()
        self.assertIn("Packaged roster differs", self.errors.getvalue())
        self.run.assert_not_called()

    def test_private_executables_refused_even_with_matching_stage_and_gate(self):
        release = self.root / "target/x86_64-pc-windows-msvc/release"
        licence = self.root / "licence-stage" / pp.PL.STAGE_JSON
        server = self.root / "d2-server-stage" / pp.PS.STAGE_JSON
        for name, field in (("d2r-client.exe", "client_sha256"), ("d2r-realm.exe", "realm_sha256"),
                            ("dxbc-shader-translator.exe", "translator_sha256"), (pp.PS.EXE, "server")):
            with self.subTest(name=name):
                manifest = server if name == pp.PS.EXE else licence
                path = (server.parent if name == pp.PS.EXE else release) / name
                original, stage = path.read_bytes(), manifest.read_bytes()
                data = original + b"\0C:\\Users\\Fictional\\build.pdb\0"
                record = json.loads(stage)
                if name == pp.PS.EXE:
                    change = {"sha256": pp.sha(data), "bytes": len(data)}
                    record["exe"].update(change)
                    verdict = self.verdict | {"server": self.verdict["server"] | change}
                else:
                    record["programs"][name]["sha256"] = pp.sha(data)
                    verdict = self.verdict | {field: pp.sha(data)}
                path.write_bytes(data)
                manifest.write_text(json.dumps(record))
                if name == pp.PS.EXE:
                    verdict["server"]["stage_json_sha256"] = pp.sha(manifest.read_bytes())
                self.path.write_text(json.dumps(verdict))
                self.refused(2)
                self.assertIn(f"{name}: home-path=1", self.errors.getvalue())
                path.write_bytes(original)
                manifest.write_bytes(stage)
        self.assertNotIn("Fictional", self.output.getvalue() + self.errors.getvalue())
        self.run.assert_not_called()

    def test_launcher_must_match_selected_worktree(self):
        path = self.root / "d2r-client/tools/package/LocalRealm.ps1"
        path.write_bytes(path.read_bytes() + b"# unreviewed\r\n")
        self.refused_before_archive()

    def test_gateway_inputs_checked_before_archive(self):
        for name, data in gateway.FILES.items():
            path = self.runtime / name
            path.write_bytes(data + b"changed")
            self.refused_before_archive()
            path.write_bytes(data)
        private = gateway.EXE + b"\0C:\\Users\\Fictional\\build.pdb\0"
        (self.runtime / pp.GATEWAY_EXE).write_bytes(private)
        self.argv[self.argv.index("--gateway-sha256") + 1] = pp.sha(private)
        self.path.write_text(json.dumps(self.verdict | {"gateway_sha256": pp.sha(private)}))
        self.refused_before_archive()
        self.assertIn("d2-gateway.exe: home-path=1", self.errors.getvalue())
        self.assertNotIn("Fictional", self.errors.getvalue() + self.output.getvalue())

    def test_gate_refuses_missing_and_contradictory_evidence(self):
        v = self.verdict
        for key in v:
            with self.subTest(missing=key):
                self.path.write_text(json.dumps({k: val for k, val in v.items() if k != key}))
                self.refused(3)
        changes = [{"gateway_rev": SERVER}, {"gateway_sha256": "0" * 64},
                   {"result": "fail"}, {"dirty_tree": True}, {"coverage_failures": ["missing"]},
                   {"hard_failures": [{}]}, {"commit": SERVER}, {"sources": self.sources | {"fork/wgpu": REV}},
                   {"revisions": v["revisions"] | {"d2r-engine": REV}}, {"exit_code": 1}, {"legs_started": ["a"]},
                   {"coverage": {}}, {"coverage": v["coverage"] | {"rogue": {"reached": True, "missing": ["walk"]}}},
                   {"frontend": v["frontend"] | {"milestones": {}}}, {"route_started": False},
                   *({"legs": legs} for legs in ("fab", "sab", "sfa", "sfb", "sfabb", "sfba", ["s", "f", "a", "b"])),
                   *({k: "0" * 64} for k in v if k.endswith("_sha256")),
                   *({"leg_exit_codes": v["leg_exit_codes"] | {k: 1}} for k in "sfab"),
                   {"leg_exit_codes": {"s": 0, "f": 0, "a": 0}},
                   *({"server": v["server"] | change} for change in
                     ({"result": "fail"}, {"sha256": "0" * 64}, {"revision": REV}, {"sources": {}},
                      {"exit_code": 9}, {"failure": "failed"}, {"killed": True}, {"warm": None}))]
        for change in changes:
            with self.subTest(change=change):
                self.path.write_text(json.dumps(v | change))
                self.refused(3)
        for invalid in ("{", "null", '{"result":"fail",' + json.dumps(v)[1:]):
            self.path.write_text(invalid)
            self.refused(3)
        self.path.unlink()
        self.refused(3)
        self.run.assert_not_called()

    def test_missing_gate_diagnostics_keep_fixture_paths_private(self):
        # The temporary worktree name also catches absolute paths in pre-gate progress.
        gate = self.root / "private-gate-marker"
        self.assertFalse(gate.exists())
        self.argv[self.argv.index("--gate-root") + 1] = str(gate)
        markers = [self.root.name, gate.name]
        for option, source in (("--target-dir", self.root / "target"),
                               ("--licences", self.client),
                               ("--server-stage", self.server),
                               ("--companions", self.runtime)):
            marked = source.rename(self.root / f"private-{option[2:]}-marker")
            markers.append(marked.name)
            if option in self.argv:
                self.argv[self.argv.index(option) + 1] = str(marked)
            else:
                self.argv[-2:-2] = [option, str(marked)]  # Keep --out last for destination().

        for hosted in (False, True):
            if hosted:
                self.argv.insert(2, "--ci-checked-sha256")
            with self.subTest(hosted=hosted):
                with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
                    self.refused(3)  # Absent and pre-existing destinations, inventory and staging unchanged.
                self.run.assert_not_called()
                self.assertFalse(gate.exists())
                if hosted:
                    self.assertFalse(out.getvalue(), "failure emitted a hosted receipt")
                for stream in (out, err):
                    text = stream.getvalue().casefold()
                    self.assertFalse(any(marker.casefold() in text for marker in markers),
                                     "fixture path exposed in package diagnostics")
                diagnostic = (err if hosted else out).getvalue()
                self.assertEqual(diagnostic.count("package_playtest: REFUSED: verdict.json: FileNotFoundError"), 2)
                self.assertEqual(diagnostic.count("release_gate.py run"), 2)

    def test_final_gate_disappearance_keeps_fixture_paths_private(self):
        # Let the initial gate check read the valid fixture. Remove it only after
        # the checked archive's sidecar has been written, just before promotion.
        gate = self.root / "private-final-gate-marker"
        verdict = gate / REV / "verdict.json"
        verdict.parent.mkdir(parents=True)
        self.argv[self.argv.index("--gate-root") + 1] = str(gate)
        write = Path.write_bytes

        def remove_after_sidecar(path, data):
            written = write(path, data)
            if path.name == self.sidecar.name and path.parent.parent == self.private:
                verdict.unlink()
            return written

        for hosted in (False, True):
            if hosted:
                self.argv.insert(2, "--ci-checked-sha256")
            for existing in (False, True):
                with self.subTest(hosted=hosted, existing=existing):
                    self.destination(existing)
                    verdict.write_bytes(self.path.read_bytes())
                    with (patch.object(Path, "write_bytes", remove_after_sidecar),
                          patch.object(pp, "promote") as promote,
                          contextlib.redirect_stdout(io.StringIO()) as out,
                          contextlib.redirect_stderr(io.StringIO()) as err):
                        self.assertEqual(pp.main(), 1)
                    self.assertFalse(verdict.exists(), "did not reach sidecar write")
                    promote.assert_not_called()
                    self.assertEqual(self.inventory(), self.before)
                    self.assertEqual(list(self.private.iterdir()), [])
                    if hosted:
                        self.assertFalse(out.getvalue(), "failure emitted a hosted receipt")
                    for stream in (out, err):
                        text = stream.getvalue().casefold()
                        self.assertFalse(gate.name in text or self.root.name.casefold() in text,
                                         "fixture path exposed during final gate reread")
                    reason = "package_playtest: final reread of verdict.json: FileNotFoundError"
                    self.assertEqual(err.getvalue().count(reason), 1)

    def invalid_verdict_cases(self):
        key = "private-key-marker"
        value = "private-value-marker"
        nested = b"[" * 5000 + json.dumps(value).encode() + b"]" * 5000
        # Construct bytes directly so the encoder never sees the deep tree.
        prefix = b'{"private-key-marker":'
        yield "syntax", prefix + b'"private-value-marker",', "invalid JSON at line 1, column "
        yield "encoding", prefix + b'"private-value-marker\xff"}', "invalid UTF-8 at byte "
        yield "duplicate", prefix + b'1,"private-key-marker":2}', "duplicate JSON field"
        coverage = self.verdict["coverage"] | {key: {"missing": [value]}}
        yield "unknown-key", json.dumps(self.verdict | {"coverage": coverage}).encode(), "incomplete all-act coverage"
        yield "untrusted-value", json.dumps(self.verdict | {"result": value}).encode(), (
            "incomplete, dirty, failed or mismatched verdict: result")
        yield "depth", prefix + nested + b"}", "JSON nesting too deep"

    def invalid_warm_cases(self):
        server = self.verdict["server"]
        warm = server["warm"]
        # JSON true and 1.0 compare equal to 1 in Python. Exercise each field independently.
        for field, reason, invalid in (
            ("protocol", "invalid warm server protocol", (True, 1.0, 2, "1", None, [], {"private-key-marker": 1})),
            ("bye", "missing warm server bye", (False, 1, 1.0, "true", None, [True], {"bye": "private-value-marker"})),
        ):
            without = {k: v for k, v in warm.items() if k != field}
            for label, record in [("missing", without), *((type(v).__name__, warm | {field: v}) for v in invalid)]:
                verdict = self.verdict | {"server": server | {"warm": record}}
                yield f"warm-{field}-{label}", json.dumps(verdict).encode(), reason

    def check_verdict_streams(self, out, err, hosted):
        if hosted:
            self.assertFalse(out.getvalue(), "failure emitted a hosted receipt")
        for stream in (out, err):
            text = stream.getvalue().casefold()
            for marker in (self.root.name.casefold(), "private-key-marker", "private-value-marker", "traceback"):
                self.assertFalse(marker in text, "unexpected private content in verdict diagnostics")

    def test_invalid_gate_diagnostics_keep_verdict_content_private(self):
        for hosted in (False, True):
            if hosted:
                self.argv.insert(2, "--ci-checked-sha256")
            for case, payload, reason in (*self.invalid_verdict_cases(), *self.invalid_warm_cases()):
                with self.subTest(case=case, hosted=hosted):
                    self.path.write_bytes(payload)
                    with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
                        self.refused(3)
                    self.run.assert_not_called()
                    self.check_verdict_streams(out, err, hosted)
                    diagnostic = (err if hosted else out).getvalue()
                    refusal = "package_playtest: REFUSED: verdict.json: " + reason
                    if case.startswith("warm-"):
                        self.assertEqual(diagnostic.splitlines().count(refusal), 2)
                    else:
                        self.assertEqual(diagnostic.count(refusal), 2)
                    self.assertEqual(diagnostic.count("release_gate.py run"), 2)

    def test_final_gate_change_keeps_verdict_content_private(self):
        original = self.path.read_bytes()
        write = Path.write_bytes

        def replace_after_sidecar(path, data):
            written = write(path, data)
            if path.name == self.sidecar.name and path.parent.parent == self.private:
                write(self.path, payload)
            return written

        for hosted in (False, True):
            if hosted:
                self.argv.insert(2, "--ci-checked-sha256")
            for case, payload, _ in self.invalid_verdict_cases():
                with self.subTest(case=case, hosted=hosted):
                    self.destination(True)
                    self.path.write_bytes(original)
                    with (patch.object(Path, "write_bytes", replace_after_sidecar),
                          patch.object(pp, "promote") as promote,
                          contextlib.redirect_stdout(io.StringIO()) as out,
                          contextlib.redirect_stderr(io.StringIO()) as err):
                        self.assertEqual(pp.main(), 1)
                    self.assertTrue(self.path.read_bytes() == payload, "verdict was not replaced")
                    promote.assert_not_called()
                    self.assertEqual(self.inventory(), self.before)
                    self.assertEqual(list(self.private.iterdir()), [])
                    self.check_verdict_streams(out, err, hosted)
                    self.assertEqual(err.getvalue().count("gate verdict changed during packaging"), 1)

    def test_no_override(self):
        self.destination(True)
        self.argv.extend(["--override-gate", "reason"])
        with self.assertRaises(SystemExit) as exc:
            pp.main()
        self.assertEqual(exc.exception.code, 2)
        self.assertEqual(self.inventory(), self.before)
        self.run.assert_not_called()

    def test_incomplete_or_wrong_build_record(self):
        for revisions in (None, {}, self.sources | {"d2r-engine": REV}):
            (self.root / "build.json").write_text(json.dumps({"revisions": revisions}))
            self.refused(2)
        self.run.assert_not_called()

    def test_launcher_failure_or_incomplete_stdout(self):
        original = self.lines
        for missing in original:
            with self.subTest(missing=missing):
                self.lines = [line if line != missing else "unverified: " + line for line in original]
                self.refused()
        self.lines = original
        for result in (subprocess.CompletedProcess([], 3, "\n".join(original), ""),
                       subprocess.CompletedProcess([], 0, "", "\n".join(original)), OSError("launcher")):
            self.run.side_effect = result if isinstance(result, Exception) else None
            self.run.return_value = result
            self.refused()

    def test_bad_crc_forbidden_member_and_changed_metadata(self):
        with patch.object(zipfile.ZipFile, "testzip", return_value="BUILD.json"):
            self.refused()
        original = pp.package_entries
        for name in ("licenses/asset.DDS", "licenses/.profile.json", "licenses/d2-server/debug.log"):
            with patch.object(pp, "package_entries", lambda *args: original(*args) + [(name, b"bad")]):
                self.refused_before_archive(1)
        with patch.object(pp, "package_entries", lambda *args: [(n, v) for n, v in original(*args) if n != pp.PRESET_NAMES[0]]):
            self.refused()
        write = zipfile.ZipFile.writestr
        for member in ("BUILD.json", "d2r-realm.manifest", "d2r-realm.exe", *gateway.FILES, "LocalRealm.ps1"):
            def corrupt(z, name, data):
                write(z, name, b"wrong" if name == member else data)
            with patch.object(zipfile.ZipFile, "writestr", corrupt):
                self.refused()
        self.run.assert_not_called()

    def test_changed_during_smoke(self):
        def mutate(cmd, *, cwd, **kwargs):
            result = self.smoke(cmd, cwd=cwd)
            if change_gate:
                self.path.write_text("{}")
            else:
                (cwd.parent / self.archive.name).write_bytes(b"changed")
            return result
        self.run.side_effect = mutate
        for change_gate in (False, True):
            for existing in (False, True):
                self.path.write_text(json.dumps(self.verdict))
                self.destination(existing)
                self.assertEqual(pp.main(), 1)
                self.assertEqual(self.inventory(), self.before)

    def test_write_and_readback_failures(self):
        with patch.object(zipfile.ZipFile, "writestr", side_effect=OSError("disk full")):
            self.refused()
        write = Path.write_bytes
        for damaged in (False, True):
            def faulty_write(path, data):
                if path.is_relative_to(self.private) and path.suffix == ".json":
                    if not damaged:
                        raise OSError("sidecar write failed")
                    data = b"damaged"
                return write(path, data)
            with patch.object(Path, "write_bytes", faulty_write):
                self.refused()

    def test_rollback_at_each_rename(self):
        replace = Path.replace
        for existing in (False, True):
            for fail in range(1, 5 if existing else 3):
                self.destination(existing)
                moves = []

                def interrupted(src, dst):
                    moves.append((src, dst))
                    if len(moves) == fail:
                        raise OSError("rename failed")
                    replace(src, dst)
                    if self.sidecar.exists():
                        self.assertEqual(self.inventory(), self.before)

                with self.subTest(existing=existing, fail=fail), patch.object(Path, "replace", interrupted):
                    self.assertEqual(pp.main(), 1)
                    self.assertEqual(self.inventory(), self.before)
                    self.assertEqual(list(self.private.iterdir()), [])

    def test_interrupted_after_rename(self):
        replace = Path.replace

        def interrupted(src, dst):
            replace(src, dst)
            if dst == self.sidecar and src.name == dst.name:
                raise KeyboardInterrupt

        for existing in (False, True):
            self.destination(existing)
            with patch.object(Path, "replace", interrupted), self.assertRaises(KeyboardInterrupt):
                pp.main()
            self.assertEqual(self.inventory(), self.before)
            self.assertEqual(list(self.private.iterdir()), [])

    def test_rollback_failure_retains_private_backups(self):
        self.destination(True)
        replace = Path.replace

        def interrupted(src, dst):
            if dst == self.sidecar or src == self.archive and dst.name == src.name:
                raise OSError("locked")
            replace(src, dst)

        with patch.object(Path, "replace", interrupted):
            self.assertEqual(pp.main(), 1)
        stage, = self.private.iterdir()
        self.assertIn(str(stage), self.errors.getvalue())
        self.assertFalse(self.sidecar.exists())
        for path in (self.archive, self.sidecar):
            self.assertEqual((stage / ("previous-" + path.name)).read_bytes(), self.before[path.name])

    def test_rejects_staging_in_share(self):
        self.destination(True)
        with patch.object(tempfile, "gettempdir", return_value=str(self.out)):
            self.assertEqual(pp.main(), 1)
        self.assertEqual(self.inventory(), self.before)
        self.run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
