"""Offline hosted staging checks. Run python -I -B tools/ci/test_component_inventory.py."""
import contextlib
import io
import json
import os
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import warnings
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import component_inventory as ci
import gate_release
from test_licence_inventory import (LINKED_FORKS, SERVER_CRATES, changed_fork, client_notices,
                                    install_reviewed_inputs, server_notices, rehashed)

pl, ps = ci.licences, ci.server
REV = "b" * 40
GATEWAY_REV = "7" * 40
UTC = "2026-12-12T05:40:38+00:00"
PRIVATE = "C:/private/profile.json"


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def pe(name):
    return b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0\x64\x86" + bytes(18) + b"\x0b\x02" + name.encode()


def member_digest(files):
    return pl.sha(b"".join(pl.sha(files[name]).encode() + b"  " + name.encode() + b"\n" for name in sorted(files)))


def download(root, entries, *, digest=None):
    """Run the isolated downloader's Python with synthetic GitHub responses and an in-memory server ZIP."""
    data = io.BytesIO()
    with warnings.catch_warnings(), zipfile.ZipFile(data, "w") as archive:
        warnings.filterwarnings("ignore", "Duplicate name:", UserWarning)
        for name, content in entries:
            archive.writestr(name, content)
    blob = data.getvalue()
    asset = "d2-server-windows-x64.zip"
    output = root / "step-output"
    env = dict(SERVER_TAG="v1.2.3", SERVER_REV=REV, SERVER_SHA256=digest or pl.sha(blob), GITHUB_OUTPUT=str(output))
    tag = {"object": {"type": "commit", "sha": REV}}
    release = {"tag_name": env["SERVER_TAG"], "draft": False,
               "assets": [{"name": name, "state": "uploaded", "id": i}
                          for i, name in enumerate((asset, asset + ".sha256"), 1)]}
    responses = [json.dumps(tag).encode(), json.dumps(release).encode(), env["SERVER_SHA256"].encode(), blob]
    script = Path(__file__).with_name("windows-server.ps1").read_text(encoding="utf-8")
    with contextlib.chdir(root), patch.dict(os.environ, env, clear=True), patch("http.client.HTTPSConnection") as https:
        https.return_value.getresponse.side_effect = [Mock(status=200, read=Mock(return_value=r)) for r in responses]
        exec(script.split("@'\n")[1].split("\n'@")[0], {})
    return env["SERVER_SHA256"]


def synthetic_classic_save(name, klass, last_byte=0):
    data = bytearray(800)
    struct.pack_into("<III", data, 0, 0xaa55aa55, 96, len(data))
    data[20:20 + len(name)] = name.encode("ascii")
    data[36], data[40], data[43], data[-1] = 0x20, klass, 99, last_byte
    struct.pack_into("<I", data, 12, ci.package.save_checksum(data))
    return bytes(data)


def synthetic_d2r_save(name, klass, last_byte=0):
    data = bytearray(900)
    struct.pack_into("<III", data, 0, 0xaa55aa55, 105, len(data))
    data[20], data[21], data[24], data[27] = 0, 15, klass, 99
    data[248] = 3
    data[299:299 + len(name)] = name.encode("ascii")
    data[-1] = last_byte
    struct.pack_into("<I", data, 12, ci.package.save_checksum(data))
    return bytes(data)


class ComponentFixture:
    """Synthetic hosted inputs shared with the download and publication tests."""
    def make_components(self, built=UTC):
        self.enterContext(patch.object(ci.layout, "FORKS", (*ci.layout.FORKS, "example-lib", "unlinked")))
        self.base = self.root / "components"
        self.client = self.base / "licence-stage"
        self.server = self.base / "d2-server-stage"
        self.licence_json, self.server_json = self.client / pl.STAGE_JSON, self.server / ps.STAGE_JSON
        self.dxc = {name: pe(name) for name in pl.DXC_FILES}
        self.dxc.update({f"{pl.DXC_DIR}/{k}": k.encode() for k in pl.DXC_NOTICES})
        self.enterContext(patch.object(pl, "DXC_FILES", {k: pl.sha(self.dxc[k]) for k in pl.DXC_FILES}))
        self.enterContext(patch.object(pl, "DXC_NOTICES", {k: pl.sha(k.encode()) for k in pl.DXC_NOTICES}))
        members = {k: (v, pl.dxc_pins()[v]) for k, (v, _) in ci.fetch_dxc.MEMBERS.items()}
        self.enterContext(patch.object(ci.fetch_dxc, "MEMBERS", members))
        for name, data in self.dxc.items():
            write(self.base / "runtime" / name, data)
        for name in ci.LAUNCHERS:
            data = ci.package.launcher_bytes(name)
            write(self.base / "runtime" / name, data)
            write(ci.package.launcher_path(name, self.root / "d2r-client"), data)
        pin = self.root / "d2r-client/tools/ci/gateway.rev"
        write(pin, (GATEWAY_REV + "\n").encode())
        notice = b"reviewed gateway notice\n"
        write(self.root / "d2-gateway/NOTICE.md", notice)
        write(self.base / "runtime" / ci.package.GATEWAY_NOTICE, notice)
        exe = pe(ci.package.GATEWAY_EXE)
        write(self.base / "runtime" / ci.package.GATEWAY_EXE, exe)
        self.env["GATEWAY_SHA256"] = pl.sha(exe)
        self.enterContext(patch.object(ci.package.gateway, "PIN", pin))
        self.enterContext(patch.object(ci.package.gateway, "NOTICE_SHA256", pl.sha(notice)))
        self.enterContext(patch.object(ci.layout, "head", return_value=GATEWAY_REV))
        self.make_client()
        self.make_server(built)
        self.make_saves()
        self.members = {p.relative_to(self.server).as_posix(): p.read_bytes()
                        for p in self.server.rglob("*") if p.is_file()}
        self.assertEqual(len(self.members), 11)
        self.env["SERVER_MEMBERS_SHA256"] = member_digest(self.members)

    def make_saves(self):
        roster = ci.package.roster
        classic_pins = {}
        d2r_pins = {}
        saves_root = self.base / "saves"
        for i, name in enumerate(("Hero", "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot")):
            data = synthetic_classic_save(name, i)
            write(saves_root / roster.CLASSIC_DIR / f"{name}.d2s", data)
            classic_pins[f"{name}.d2s"] = pl.sha(data)
        for i, name in enumerate(("Hero", "Alpha", "Bravo", "Charlie", "Delta", "Echo", "MosaicSin", "TestWarlock")):
            data = synthetic_d2r_save(name, i)
            write(saves_root / roster.D2R_DIR / f"{name}.d2s", data)
            d2r_pins[f"{name}.d2s"] = pl.sha(data)
        self.enterContext(patch.object(roster, "CLASSIC_SAVE_SHA256", classic_pins))
        self.enterContext(patch.object(roster, "D2R_SAVE_SHA256", d2r_pins))
        self.save_pins = roster.archive_hashes()

    def reviewed_download(self):
        self.server.rename(self.root / "original")
        digest = download(self.root, [("licenses/", b""), *reversed(self.members.items())])
        output = (self.root / "step-output").read_text(encoding="utf-8")
        self.assertEqual(output, f"server_members_sha256={self.env['SERVER_MEMBERS_SHA256']}\n")
        return digest

    def replace_server(self, change):
        for name, data in self.members.items():
            write(self.server / name, data)
        record = json.loads(self.members[ps.STAGE_JSON])
        if change == "protocol":
            record["sources"]["d2-proto"] = self.sources["d2-proto"]
            files = {}
            server_notices(files, record["sources"])
            name = f"{ps.LICENCE_DIR}/README.txt"
            write(self.server / name, files[name])
            record["files"][name] = pl.sha(files[name])
        elif change == "binary":
            data = self.members[ps.EXE] + b"another build"
            write(self.server / ps.EXE, data)
            record["exe"].update(sha256=pl.sha(data), bytes=len(data))
        else:
            self.assertEqual(change, "raw manifest")
            return write(self.server_json, self.members[ps.STAGE_JSON] + b"\n")
        write(self.server_json, json.dumps(record).encode())

    def make_client(self):
        # Match package_licences.generate, including a linked subset of lockfile forks.
        programs = {}
        for p in pl.PROGRAMS:
            data = pe(p.exe)
            write(self.base / ci.RELEASE / p.exe, data)
            programs[p.exe] = {"workspace": pl.TRANSLATOR_REPO if p.gpl_ok else p.workspace, "package": p.package,
                               "features": list(p.features), "crates": 15, "sha256": pl.sha(data)}
        names = [
            "LICENSE.txt", "README.txt", "crate-licences.txt", "MPL-2.0-SOURCE.txt",
            "notices/THIRD-PARTY-SOURCES.txt", "notices/d2r-client/NOTICE.md", "notices/d2r-client/RUSTY_ALLOC-LICENSE",
            "notices/d2-proto/NOTICE.md", "notices/d2r-engine/NOTICE.md", "notices/d2r-engine/STRUCTURED-ZSTD-NOTICE",
            "notices/dxbc-shader-translator/STRUCTURED-ZSTD-NOTICE",
            "dxbc-shader-translator/GPL-SOURCE.txt", "dxbc-shader-translator/BUILD.txt",
            *(f"standard-licences/{key}.txt" for key in ("MIT", "Apache-2.0", "MPL-2.0", "GPL-3.0")),
            *(f"crates/{exe}.txt" for exe in programs),
            *(f"notices/{n.repo}/{n.path}" for n in pl.PORTED if n.path),
        ]
        files = {"licenses/" + k: k.encode() for k in names}
        revs = {k: self.sources[k] for k in (*pl.OWN_REPOS, pl.TRANSLATOR_REPO, "fork/wgpu", "fork/example-lib")}
        client_notices(self.root, revs, programs, files)
        self.assertEqual(len(files), 27)
        pl.write_stage(self.client, {"schema": pl.SCHEMA, "revisions": revs, "dirty": [], "programs": programs,
                                     "files": {k: pl.sha(v) for k, v in files.items()}}, files)

    def make_server(self, built):
        names = ("LICENSE.txt", "README.txt", "crates.txt", "crate-licences.txt", "standard-licences/MIT.txt",
                 "notices/d2-server/NOTICE.md", "notices/d2-proto/NOTICE.md", "notices/casc-reader-rs/NOTICE.md")
        files = {f"{ps.LICENCE_DIR}/{k}": k.encode() for k in names}
        sources = {"d2-server": REV, "d2-proto": "c" * 40, "casc-reader-rs": "d" * 40}
        server_notices(files, sources)
        ps.write_stage(self.server, {"revision": REV, "revision_text": f"{REV} {built}\n".encode(), "built_utc": built,
                                     "exe": pe(ps.EXE), "copy": ps.EXE}, sources, files, len(SERVER_CRATES))


class InventoryTests(ComponentFixture, unittest.TestCase):
    def setUp(self):
        install_reviewed_inputs(self)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "hosted job"
        src = {"repos": {k: {"head": str(i) * 40} for i, k in enumerate(sorted(ci.REPOS), 1)},
               "forks": LINKED_FORKS | {"unlinked": "2" * 40}, "problems": []}
        self.sources = ci.layout.flat(src)
        self.env = dict(GITHUB_RUN_ID="42", GITHUB_SHA=self.sources["d2r-client"],
                        SERVER_REV=REV, SERVER_TAG="v1.2.3", SERVER_SHA256="F" * 64)
        self.enterContext(patch.object(ci.layout, "sources", return_value=src))
        self.make_components()
        self.build = self.base / "build.json"

    def refused(self):
        for event in ("workflow_dispatch", "push"):
            with self.subTest(event=event):
                with self.assertRaises((ci.Refused, SystemExit)) as caught:
                    ci.stage(self.root, self.env | {"GITHUB_EVENT_NAME": event})
                self.assertNotIn(PRIVATE, str(caught.exception))
                self.assertFalse(self.build.exists())

    def test_runtime_handoff(self):
        with patch.object(pl, "verify_dxc", wraps=pl.verify_dxc) as verify:
            ci.stage(self.root, self.env)
            verify.assert_called_once_with(self.dxc)
        original = self.build.read_bytes()
        build = json.loads(original)
        self.assertEqual(build["server_release"], {"tag": "v1.2.3", "sha256": "f" * 64})
        self.assertEqual(build["d2_server"]["stage"], "d2-server-stage")
        self.assertEqual(build["revisions"], self.sources | {"d2-gateway": GATEWAY_REV})
        self.assertEqual({k: build["sha256"]["runtime/" + k] for k in self.dxc}, pl.dxc_pins())
        self.assertEqual(build["sha256"], {p.relative_to(self.base).as_posix(): pl.sha(p.read_bytes())
                                          for p in self.base.rglob("*") if p.is_file() and p != self.build})
        with patch.dict(os.environ, self.env, clear=True):
            components = gate_release.verify_components(self.root, self.sources, REV)
            del os.environ["SERVER_TAG"], os.environ["SERVER_SHA256"]
            with self.assertRaisesRegex(ci.Refused, "server release"):
                gate_release.verify_components(self.root, self.sources, REV)
        self.assertEqual(components.licence_record["files"], 35)
        self.assertEqual(components.server_built_utc, UTC)
        self.assertEqual(self.build.read_bytes(), original)

    def test_gateway_requires_independent_digest_pin_and_notice(self):
        for digest in ("", "f" * 64):
            with patch.dict(self.env, GATEWAY_SHA256=digest):
                self.refused()
        with patch.object(ci.layout, "head", return_value="8" * 40):
            self.refused()
        write(self.root / "d2-gateway/NOTICE.md", b"changed")
        self.refused()

    def test_reviewed_download_before_upload(self):
        self.env["SERVER_SHA256"] = self.reviewed_download()
        ci.stage(self.root, self.env)
        with patch.dict(os.environ, self.env, clear=True):
            gate_release.verify_components(self.root, self.sources, REV)
        self.build.unlink()
        for change in ("protocol", "binary", "raw manifest"):
            with self.subTest(change=change):
                self.replace_server(change)
                for event in ("workflow_dispatch", "push"):
                    with self.assertRaisesRegex(ci.Refused, "server members"):
                        ci.stage(self.root, self.env | {"GITHUB_EVENT_NAME": event})
                    self.assertFalse(self.build.exists())

    def test_downloader_only_emits_for_exact_reviewed_inventory(self):
        paths = list(self.members.items())
        for label, entries, pin in (
            ("wrong digest", paths, "0" * 64),
            ("missing", paths[:-1], None),
            ("duplicate", paths + [paths[0]], None),
            ("extra", paths + [(f"{ps.LICENCE_DIR}/extra.txt", b"extra")], None),
            ("alias", paths + [("revision", b"alias")], None),
            ("traversal", paths + [("licenses/../unsafe", b"unsafe")], None),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                with self.assertRaises(SystemExit):
                    download(root, entries, digest=pin)
                self.assertFalse((root / "step-output").exists())

    def test_independent_members_digest_required(self):
        for digest in (None, "", PRIVATE, self.env["SERVER_SHA256"], self.env["SERVER_MEMBERS_SHA256"] + "\n"):
            with self.subTest(digest=digest):
                env = self.env.copy()
                if digest is None:
                    del env["SERVER_MEMBERS_SHA256"]
                else:
                    env["SERVER_MEMBERS_SHA256"] = digest
                with self.assertRaisesRegex(ci.Refused, "server members") as caught:
                    ci.stage(self.root, env)
                self.assertNotIn(PRIVATE, str(caught.exception))
                self.assertFalse(self.build.exists())
                ci.stage(self.root, self.env)
                with patch.dict(os.environ, env, clear=True), self.assertRaisesRegex(ci.Refused, "server members"):
                    gate_release.verify_components(self.root, self.sources, REV)
                self.build.unlink()

    def test_digest_binds_each_raw_server_file(self):
        hashes = ci.component_hashes(self.base, downloaded=False)
        ci.verify_server_members(hashes, self.env)
        for name in self.members:
            with self.subTest(name=name), self.assertRaisesRegex(ci.Refused, "server members"):
                ci.verify_server_members(hashes | {"d2-server-stage/" + name: "0" * 64}, self.env)

    def test_server_manifest_changed_after_inventory(self):
        hashes = ci.component_hashes(self.base, downloaded=False)
        self.replace_server("raw manifest")
        with patch.object(ci, "component_hashes", return_value=hashes), self.assertRaisesRegex(ci.Refused, "manifest"):
            ci.stage(self.root, self.env)
        self.assertFalse(self.build.exists())

    def test_download_scans_links_and_directories_before_opening_build_record(self):
        ci.stage(self.root, self.env)
        extra = self.base / "extra"
        extra.mkdir()
        with patch.object(Path, "read_text", side_effect=AssertionError), self.assertRaisesRegex(ci.Refused, "directory"):
            gate_release.verify_components(self.root, self.sources, REV)
        extra.rmdir()
        (self.root / "other").hardlink_to(self.build)
        with patch.object(Path, "read_text", side_effect=AssertionError), self.assertRaisesRegex(ci.Refused, "file"):
            gate_release.verify_components(self.root, self.sources, REV)

    def test_rehashed_licences_refused_before_upload(self):
        for key, rev in (("fork/example-lib", None), ("fork/unlinked", self.sources["fork/unlinked"])):
            with self.subTest(key=key), changed_fork(self.client, key, rev):
                self.refused()
        for stage, module, name, old in (
            (self.client, pl, "licenses/README.txt", b"distributed under AGPL"),
            (self.client, pl, "licenses/dxbc-shader-translator/GPL-SOURCE.txt", b"Source repository"),
            (self.client, pl, "licenses/crates/d2r-client.exe.txt", b"MIT"),
            (self.client, pl, "licenses/DXC.txt", b"LICENSE-MS.txt"),
            (self.server, ps, "licenses/d2-server/README.txt", b"AGPL"),
        ):
            with self.subTest(name=name), rehashed(stage, module, name, old, PRIVATE.encode()):
                self.refused()

    def test_rehashed_private_pe_refused_before_upload(self):
        for name in (*(p.exe for p in pl.PROGRAMS), ps.EXE):
            manifest = self.server_json if name == ps.EXE else self.licence_json
            path = (self.server if name == ps.EXE else self.base / ci.RELEASE) / name
            original, stage = path.read_bytes(), manifest.read_bytes()
            for encoding in ("utf-8", "utf-16le"):
                with self.subTest(name=name, encoding=encoding):
                    data = original + "C:\\Users\\Fictional\\build.pdb\0".encode(encoding)
                    record = json.loads(stage)
                    if name == ps.EXE:
                        record["exe"].update(sha256=pl.sha(data), bytes=len(data))
                    else:
                        record["programs"][name]["sha256"] = pl.sha(data)
                    path.write_bytes(data)
                    manifest.write_text(json.dumps(record), encoding="utf-8")
                    gate_release.x64(path)
                    for event in ("workflow_dispatch", "push"):
                        with self.assertRaises(ci.Refused) as caught:
                            ci.stage(self.root, self.env | {"GITHUB_EVENT_NAME": event})
                        self.assertEqual(str(caught.exception), f"{name}: home-path=1, private-endpoint=0")
                        self.assertFalse(self.build.exists())
            path.write_bytes(original)
            manifest.write_bytes(stage)

    def test_unexpected_files_and_empty_directories(self):
        for name in ("sentinel.log", f"{ci.RELEASE}/sentinel.log", "licence-stage/profile.json",
                     "d2-server-stage/sentinel.log", "runtime/dxil.dll", "runtime/licenses/DXC/WindowsSDK-sdk_license.rtf"):
            with self.subTest(name=name):
                path = self.base / name
                path.write_bytes(b"sentinel")
                self.refused()
                path.unlink()
        (self.base / "extra").mkdir()
        self.refused()

    def test_stale_manifest_is_never_overwritten(self):
        self.build.write_bytes(b"old")
        with self.assertRaises(ci.Refused):
            ci.stage(self.root, self.env)
        self.assertEqual(self.build.read_bytes(), b"old")

    def test_manifest_digest_does_not_authorize_unrelated_files(self):
        for path, name in ((self.server_json, "licenses/d2-server/sentinel.log"),
                           (self.server_json, "licenses/d2-server/notices/.profile.json"),
                           (self.licence_json, "licenses/notices/.profile.json"),
                           (self.licence_json, "licenses/misc/profile.json"),
                           (self.licence_json, "licenses/notices/d2r-client/NOTICE.log")):
            with self.subTest(name=name):
                original = path.read_bytes()
                record = json.loads(original)
                data = PRIVATE.encode()
                write(path.parent / name, data)
                record["files"][name] = pl.sha(data)
                path.write_text(json.dumps(record), encoding="utf-8")
                loader = ps.load_stage if path == self.server_json else pl.load_stage
                self.assertEqual(loader(path.parent)[-1][name], data)
                self.refused()
                (path.parent / name).unlink()
                if name.startswith("licenses/misc/"):
                    (path.parent / "licenses/misc").rmdir()
                path.write_bytes(original)

    def test_metadata_fields_and_values(self):
        for path, keys, value in (
            (self.server_json, ("path",), PRIVATE),
            (self.server_json, ("exe", "stage"), PRIVATE),
            (self.server_json, ("exe", "release_copy"), PRIVATE),
            (self.server_json, ("exe", "name"), PRIVATE),
            (self.server_json, ("sources", "path"), PRIVATE),
            (self.server_json, ("built_utc",), PRIVATE),
            (self.server_json, ("crates",), True),
            (self.server_json, ("crates",), 9999),
            (self.licence_json, ("path",), PRIVATE),
            (self.licence_json, ("revisions", "fork/profile"), "e" * 40),
            (self.licence_json, ("dirty",), {}),
            (self.licence_json, ("programs", "extra.exe"), {}),
            *((self.licence_json, ("programs", "d2r-client.exe", key), value) for key, value in (
                ("path", PRIVATE), ("workspace", PRIVATE), ("package", PRIVATE), ("features", [PRIVATE]),
                ("crates", False), ("sha256", PRIVATE))),
        ):
            with self.subTest(path=path.name, keys=keys):
                original = path.read_bytes()
                record = target = json.loads(original)
                for key in keys[:-1]:
                    target = target[key]
                target[keys[-1]] = value
                path.write_text(json.dumps(record), encoding="utf-8")
                self.refused()
                path.write_bytes(original)

    def test_duplicate_keys_and_noncanonical_licence_names(self):
        for path in (self.server_json, self.licence_json):
            original = path.read_bytes()
            path.write_bytes(b'{"schema":"hidden",' + original[1:])
            self.refused()
            record = json.loads(original)
            name = next(iter(record["files"]))
            record["files"][name.replace("/", "//", 1)] = record["files"].pop(name)
            path.write_text(json.dumps(record), encoding="utf-8")
            self.refused()
            path.write_bytes(original)

    def test_revision_is_one_exact_line(self):
        path = self.server / ps.REVISION
        line = f"{REV} {UTC}"
        for value in (line, line + "\r\n", line + "\n\n", " " + line + "\n", line + "\n" + PRIVATE,
                      f"{REV} 2026-12-13T05:40:38+00:00\n"):
            with self.subTest(value=value):
                path.write_bytes(value.encode())
                self.refused()

    def test_wrong_case_in_files_and_directories(self):
        for path in (self.base, self.base / "runtime/licenses/DXC", self.base / ci.RELEASE / "d2r-client.exe",
                     self.server / ps.REVISION, self.server / "licenses/d2-server/README.txt",
                     self.client / "licenses/README.txt"):
            with self.subTest(path=path.name):
                changed = path.rename(path.with_name("temp")).rename(path.with_name(path.name.swapcase()))
                self.refused()
                changed.rename(path.with_name("temp")).rename(path)

    def test_links_at_allowed_paths(self):
        target = self.root / "outside"
        runtime = self.base / "runtime"
        runtime.rename(target)
        if sys.platform == "win32":
            import _winapi
            _winapi.CreateJunction(str(target), str(runtime))
        else:
            runtime.symlink_to(target, target_is_directory=True)
        self.refused()
        if sys.platform == "win32":
            runtime.rmdir()
        else:
            runtime.unlink()
        target.rename(runtime)
        (self.root / "other").hardlink_to(self.licence_json)
        self.refused()

    @unittest.skipUnless(sys.platform == "win32", "requires Windows PowerShell")
    def test_wrapper_stops_before_upload_without_logging_rejected_name(self):
        (self.base / "private-sentinel.log").touch()
        wrapper = Path(ci.__file__).with_name("windows-stage.ps1")
        for event in ("workflow_dispatch", "push"):
            result = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy",
                                     "RemoteSigned", "-File", wrapper], cwd=self.root, capture_output=True,
                                    env=os.environ | self.env | {"GITHUB_EVENT_NAME": event})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"Unexpected component file", result.stderr)
            self.assertNotIn(b"private-sentinel", result.stdout + result.stderr)
            self.assertFalse(self.build.exists())

    def test_reparse_points_before_manifest_or_file_reads(self):
        real = Path.lstat
        for link in (self.base, self.server, self.licence_json, self.base / "runtime/dxcompiler.dll"):
            def reparse(path):
                info = real(path)
                if path == link:
                    return SimpleNamespace(st_mode=info.st_mode, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
                return info

            with self.subTest(path=link.name), patch.object(Path, "lstat", reparse), \
                    patch.object(Path, "read_bytes", side_effect=AssertionError), \
                    patch.object(Path, "read_text", side_effect=AssertionError):
                self.refused()

    def test_required_licence_material(self):
        for name in ("dxbc-shader-translator/dxbc-shader-translator-source.zip", "dxbc-shader-translator/BUILD.txt",
                     "dxbc-shader-translator/GPL-SOURCE.txt", "notices/d2r-client/NOTICE.md"):
            with self.subTest(name=name):
                path = self.client / "licenses" / name
                data = path.read_bytes()
                original = self.licence_json.read_bytes()
                record = json.loads(original)
                del record["files"]["licenses/" + name]
                self.licence_json.write_text(json.dumps(record), encoding="utf-8")
                path.unlink()
                self.refused()
                path.write_bytes(data)
                self.licence_json.write_bytes(original)

    def test_pins_and_content_still_checked(self):
        with patch.dict(ci.fetch_dxc.MEMBERS, clear=True):
            self.refused()
        for path in (self.base / "runtime/Play.cmd", self.base / "runtime/dxcompiler.dll",
                     *(self.base / "runtime" / name for name in ci.GATEWAY_FILES),
                     self.base / ci.RELEASE / "d2r-realm.exe", self.server / ps.EXE,
                     self.server / ps.LICENCE_DIR / "README.txt", self.client / "licenses/LICENSE.txt"):
            with self.subTest(path=path.name):
                original = path.read_bytes()
                path.write_bytes(b"changed")
                self.refused()
                path.write_bytes(original)


if __name__ == "__main__":
    unittest.main()
