"""Offline Windows workflow checks. Run python -I -B tools/ci/test_windows_workflow.py."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import Mock, patch
import zipfile


CI = Path(__file__).resolve().parent
sys.path.insert(0, str(CI))
import package_release
import test_component_inventory as fixtures

WORKFLOW = (CI.parents[1] / ".github/workflows/windows.yml").read_text(encoding="utf-8")
HEADER, JOBS = WORKFLOW.split("\n  build:\n")
BUILD, PUBLISH = JOBS.split("\n  publish:\n")
SERVER = dict(SERVER_REV="a" * 40, SERVER_TAG="v1.2.3", SERVER_SHA256="b" * 64)
MEMBERS_SHA256 = "0123456789abcdef" * 4
OVERRIDE = dict(OVERRIDE_SERVER_REV="C" * 40, OVERRIDE_SERVER_TAG="v2.0.0-RC.1+build",
                OVERRIDE_SERVER_SHA256="D" * 64)


def embedded(name):
    return (CI / name).read_text(encoding="utf-8").split("@'\n")[1].split("\n'@")[0]


class WorkflowTests(unittest.TestCase):
    def test_job_boundaries_and_linux_runners(self):
        self.assertIn("permissions:\n  contents: read", HEADER)
        self.assertEqual(WORKFLOW.count("contents: write"), 1)
        self.assertIn("contents: write", PUBLISH)
        self.assertNotIn("actions/checkout", PUBLISH)
        self.assertIn("runs-on: ubuntu-latest", BUILD)
        self.assertIn("runs-on: ubuntu-latest", PUBLISH)
        self.assertNotIn("windows-2025", WORKFLOW)
        self.assertNotIn("self-hosted", WORKFLOW)
        self.assertNotIn("d2r-gate", WORKFLOW)
        self.assertNotIn("ref_protected", WORKFLOW)
        self.assertNotIn("\n  gate:\n", WORKFLOW)
        self.assertNotIn("\n  client-components:\n", WORKFLOW)
        self.assertIn("shell: pwsh", BUILD)
        self.assertIn("shell: pwsh", PUBLISH)
        self.assertIn("      no_cache:\n", HEADER)
        self.assertIn("if: github.event_name == 'workflow_dispatch' || "
                      "(github.event_name == 'push' && github.ref_type == 'tag' && !github.event.deleted)\n", BUILD)
        self.assertIn("needs: build\n", PUBLISH)
        self.assertIn("if: github.event_name == 'push' && github.ref_type == 'tag' && !github.event.deleted "
                      "&& needs.build.outputs.version != '' && needs.build.outputs.release != ''\n", PUBLISH)
        self.assertIn("artifact-ids: ${{ needs.build.outputs.release }}", PUBLISH)
        self.assertLess(BUILD.index("windows-pins.ps1 Client"), BUILD.index("repository:"))
        for key, var in (("SERVER_REV", "D2_SERVER_REV"),
                         ("SERVER_TAG", "D2_SERVER_RELEASE_TAG"),
                         ("SERVER_SHA256", "D2_SERVER_RELEASE_SHA256")):
            self.assertIn(" " + key + ": ${{ vars." + var + " }}", BUILD)
            self.assertIn("OVERRIDE_" + key + ": ${{ inputs." + key.lower() + " }}", BUILD)

    def test_all_actions_pinned_by_full_commit_sha(self):
        uses = re.findall(r"^\s+uses:\s+(\S+)", WORKFLOW, re.M)
        self.assertGreaterEqual(len(uses), 10)
        for ref in uses:
            self.assertRegex(
                ref,
                r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*@[0-9a-f]{40}$",
                f"unpinned action: {ref}",
            )

    def test_xwin_and_sccache_configuration(self):
        self.assertIn("CARGO_INCREMENTAL: '0'", BUILD)
        self.assertIn("XWIN_ARCH: 'x86_64'", BUILD)
        self.assertIn("XWIN_CACHE_DIR: '/tmp/xwin-cache'", BUILD)
        self.assertIn("lld llvm", BUILD)
        self.assertIn("cargo-xwin-v0.25.0.x86_64-unknown-linux-musl.tar.gz".replace("v0.25.0", "{version}"), BUILD)
        self.assertIn("expected_size = 3_766_961", BUILD)
        self.assertIn("0f09f9df77889309550cf868f38172b3adc103f6509078c1130c145fc3016a85", BUILD)
        self.assertIn("cargo-xwin cache xwin --xwin-arch x86_64", BUILD)
        self.assertIn("mozilla-actions/sccache-action@", BUILD)
        self.assertIn("0d9adcd5f95857aa5a4e04bd9db0d22e95c9f0c395f34f9a85d40e7e233c0889", BUILD)
        self.assertIn("SCCACHE_GHA_ENABLED=true", BUILD)
        self.assertIn("RUSTC_WRAPPER=sccache", BUILD)
        self.assertGreaterEqual(BUILD.count("if: ${{ !inputs.no_cache }}"), 4)
        self.assertIn("actions/cache@", BUILD)
        self.assertIn("actions/cache/restore@", BUILD)
        self.assertIn("actions/cache/save@", BUILD)
        self.assertIn("path: /tmp/xwin-cache", BUILD)
        self.assertIn("~/.cargo/registry/cache", BUILD)
        build_ps1 = (CI / "windows-build.ps1").read_text(encoding="utf-8")
        self.assertIn("cargo fetch --locked --target $triple --target x86_64-unknown-linux-gnu", build_ps1)
        self.assertIn("'--xwin-arch', 'x86_64'", build_ps1)

    def test_gateway_checkout_and_server_members_handoff(self):
        step, = [s for s in BUILD.split("\n      - name: ") if "repository: 5andr0/d2-gateway" in s]
        self.assertIn("ref: ${{ steps.client.outputs.gateway }}", step)
        self.assertIn("persist-credentials: false", step)
        self.assertNotIn("token:", step)

        _, *steps = BUILD.split("\n      - name: ")
        download, = [s for s in steps if "run: ./d2r-client/tools/ci/windows-server.ps1" in s]
        compile_step, = [s for s in steps if "run: ./d2r-client/tools/ci/windows-build.ps1" in s]
        self.assertLess(steps.index(download), steps.index(compile_step))
        self.assertIn("        id: server", download.splitlines())
        self.assertNotIn("if:", download)
        self.assertIn("          D2_READ_TOKEN: ${{ secrets.D2_READ_TOKEN || github.token }}", download.splitlines())
        self.assertNotIn("D2_READ_TOKEN", compile_step)
        self.assertIn("          SERVER_MEMBERS_SHA256: ${{ steps.server.outputs.server_members_sha256 }}",
                      compile_step.splitlines())

    def test_packaging_precedes_artifact_upload(self):
        before_upload, upload = BUILD.split("uses: actions/upload-artifact@", 1)
        self.assertIn("dist/d2r-client-${{ steps.compile.outputs.package_version }}-windows-x64.zip", upload)
        self.assertIn("dist/d2r-client-${{ steps.compile.outputs.package_version }}-windows-x64.zip.sha256", upload)
        self.assertIn("if-no-files-found: error", upload)
        self.assertIn("if: steps.release.outputs.artifact-id == ''", upload)
        compile_step = before_upload.split("\n      - name: ")[-2]
        self.assertIn("run: ./d2r-client/tools/ci/windows-build.ps1", compile_step)
        self.assertNotIn("if:", compile_step)
        self.assertNotIn("continue-on-error:", before_upload)
        build = (CI / "windows-build.ps1").read_text(encoding="utf-8")
        self.assertNotIn("cargo test", build)
        self.assertNotIn("PSModulePath", build)
        self.assertEqual(build.count('windows-pins.ps1" Verify'), 2)
        self.assertIn('python -I -B "$PSScriptRoot/fetch_dxc.py" --out "$out/runtime"', build)
        self.assertIn("Copy-Item -LiteralPath 'd2r-client/ids.cmd' -Destination \"$out/runtime\"", build)
        self.assertIn("Copy-Item -LiteralPath 'd2r-client/ids.sh' -Destination \"$out/runtime\"", build)
        self.assertIn('cargo run --frozen --release -p d2r-test-saves -- --out "$out/saves"', build)
        self.assertIn('& "$PSScriptRoot/windows-stage.ps1"', build)
        self.assertIn('& python -I -B -X utf8 "$PSScriptRoot/package_release.py"', build)
        self.assertIn("if ($LASTEXITCODE -ne 0) { throw", build)
        wrapper = (CI / "windows-stage.ps1").read_text(encoding="utf-8")
        self.assertIn("& python -I -B -X utf8 (Join-Path $PSScriptRoot 'component_inventory.py')", wrapper)
        self.assertIn("if ($LASTEXITCODE -ne 0) { throw", wrapper)

    def test_gateway_pin_required(self):
        for bad in ("main", "0" * 40, "a" * 39, "a" * 41, "a" * 40 + "\nextra=foo"):
            self.pins(SERVER, gateway=bad, rejected=True)
        self.pins(SERVER, gateway=None, rejected=True)

    def pins(self, values, event="workflow_dispatch", tag="v1.2.3", *, phase="Client", rejected=False,
             head="e" * 40, gateway=fixtures.GATEWAY_REV):
        layout = Mock()
        layout.head.return_value = head
        layout.translator_pin.return_value = "e" * 40
        layout.git.return_value = ""
        layout.repo_pins.return_value = {"d2r-engine": "f" * 40, "d2-proto": "1" * 40}
        with tempfile.TemporaryDirectory() as temp:
            env, outputs = Path(temp) / "env", Path(temp) / "outputs"
            if gateway is not None:
                fixtures.write(Path(temp) / "d2r-client/tools/ci/gateway.rev", (gateway + "\n").encode())
            inputs = dict(GITHUB_EVENT_NAME=event, GITHUB_REF_NAME=tag, GITHUB_SHA="e" * 40,
                          GITHUB_ENV=str(env), GITHUB_OUTPUT=str(outputs), **values)
            with contextlib.chdir(temp), patch.dict(os.environ, inputs, clear=True), patch.dict(sys.modules, d2layout=layout), \
                    patch.object(sys, "argv", ["-", phase]), patch.object(sys, "path", sys.path.copy()), \
                    self.assertRaises(SystemExit) as result:
                exec(embedded("windows-pins.ps1"), {})
            if rejected:
                self.assertNotEqual(result.exception.code, 0)
                self.assertFalse(env.exists() or outputs.exists())
                return
            self.assertEqual(result.exception.code, 0)
            return [dict(line.split("=", 1) for line in path.read_text().splitlines()) if path.exists() else {}
                    for path in (env, outputs)]

    def test_complete_releases(self):
        for tag in "1.2.3", "v1.2.3-rc.1+build.03":
            env, outputs = self.pins(SERVER, "push", tag)
            self.assertEqual(outputs["version"], tag.removeprefix("v"))
            self.assertEqual(env, SERVER)
        for values in SERVER, OVERRIDE, SERVER | OVERRIDE:
            env, outputs = self.pins(values)
            expected = SERVER if values == SERVER else dict(SERVER_REV="c" * 40, SERVER_TAG="v2.0.0-RC.1+build",
                                                             SERVER_SHA256="d" * 64)
            self.assertEqual(env, expected)
            self.assertEqual([outputs[k] for k in ("server", "server_tag", "server_sha256")], list(env.values()))
            self.assertNotIn("version", outputs)

    def test_no_mixed_or_malformed_releases(self):
        for key in SERVER:
            self.pins(SERVER | {key: ""}, "push", rejected=True)
            self.pins(SERVER | OVERRIDE | {"OVERRIDE_" + key: ""}, rejected=True)
            self.pins(SERVER | {"OVERRIDE_" + key: OVERRIDE["OVERRIDE_" + key]}, rejected=True)
        for bad in ({"SERVER_REV": "a" * 39}, {"SERVER_TAG": "v1\nNEXT=1"}, {"SERVER_SHA256": "x" * 64}):
            self.pins(SERVER | bad, rejected=True)
        self.pins({}, rejected=True)
        self.pins(SERVER | OVERRIDE, "push", rejected=True)
        self.pins(SERVER, "push", "v1.02.3", rejected=True)

    @unittest.skipUnless(sys.platform == "win32", "requires Windows PowerShell")
    def test_publish_with_mocked_github(self):
        body = textwrap.dedent(PUBLISH.split("run: |\n")[1])
        harness = r"""
        $ErrorActionPreference = 'Stop'
        $env:VERSION = '1.2.3-rc.1+build.03'
        $env:GITHUB_REF_NAME = 'v' + $env:VERSION
        $env:GITHUB_SHA = 'a' * 40
        $env:GITHUB_API_URL = 'https://example.invalid'
        $env:GH_REPO = 'test/test'
        $env:GH_TOKEN = 'fake'
        New-Item -ItemType Directory dist | Out-Null
        $name = "d2r-client-$env:VERSION-windows-x64.zip"
        Set-Content -LiteralPath "dist/$name" -Value 'fixture' -Encoding Ascii
        $sha = (Get-FileHash -LiteralPath "dist/$name").Hash
        Set-Content -LiteralPath "dist/$name.sha256" -Value "$sha  $name" -Encoding Ascii
        function gh {
            if ($args[1] -ne 'create' -or '--verify-tag' -notin $args -or '--prerelease' -notin $args) {
                throw 'unexpected gh arguments'
            }
            $script:creates++
            $global:LASTEXITCODE = 0
        }
        function Invoke-RestMethod($Uri, $Headers, [switch]$SkipHttpErrorCheck, $StatusCodeVariable) {
            if ($Uri -like '*/git/ref/tags/*') {
                return @{object=@{type='commit'; sha=$env:GITHUB_SHA}}
            }
            if ($Uri -notlike '*/releases/tags/*') { throw 'unexpected API request' }
            if ($SkipHttpErrorCheck) {
                Set-Variable -Scope 1 -Name $StatusCodeVariable -Value $code
                if ($code -eq 404) { return }
            }
            $assets = foreach ($file in Get-ChildItem dist) {
                @{name=$file.Name; state='uploaded'; digest='sha256:' + (Get-FileHash $file.FullName).Hash}
            }
            if ($bad) { $assets[0][$bad] = 'wrong' }
            return @{tag_name=$env:GITHUB_REF_NAME; draft=$false; assets=$assets}
        }
        $publish = {
        """ + body + r"""
        }
        foreach ($code in 200,404) {
            foreach ($bad in '', 'name', 'state', 'digest') {
                $script:creates = 0
                try {
                    & $publish
                    if ($bad) { throw 'accepted invalid asset' }
                } catch {
                    if (-not $bad -or $_.Exception.Message -ne 'Published assets do not match the release') {
                        throw
                    }
                }
                if ($script:creates -ne [int]($code -eq 404)) { throw 'unexpected release creation count' }
            }
        }
        exit 0
        """
        with tempfile.TemporaryDirectory() as temp:
            result = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", harness],
                                    cwd=temp, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class ReleasePackageTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        case = fixtures.InventoryTests("test_runtime_handoff")
        self.addCleanup(case.doCleanups)
        pe = fixtures.pe
        client = pe("d2r-client.exe").ljust(64 + 24 + 72, b"\0")
        client += fixtures.ci.gate.CLIENT_STACK_RESERVE.to_bytes(8, "little") + bytes(8)
        with patch.object(fixtures, "pe", lambda name: client if name == "d2r-client.exe" else pe(name)):
            case.setUp()
        self.case = case
        self.repos = {k: {"head": case.sources[k], "pin": None if k == "d2r-client" else case.sources[k],
                          "pin_matches": True}
                      for k in sorted(fixtures.ci.REPOS)}
        self.src = {"primary": "d2r-client", "repos": self.repos,
                    "forks": {k.removeprefix("fork/"): v for k, v in case.sources.items() if k.startswith("fork/")},
                    "problems": []}
        self.enterContext(patch.object(package_release.layout, "sources", return_value=self.src))
        self.status = {}
        self.tag_commit = ""
        self.enterContext(patch.object(package_release.layout, "git", side_effect=self.git_command))
        self.enterContext(patch.object(package_release.package.TS, "check", return_value=[]))
        fixtures.ci.stage(case.root, case.env)
        self.env = case.env | dict(
            GITHUB_EVENT_NAME="push",
            GITHUB_REF_TYPE="tag",
            GITHUB_REF="refs/tags/v1.2.3-rc.1+build.03",
            GITHUB_REF_NAME="v1.2.3-rc.1+build.03",
            VERSION="1.2.3-rc.1+build.03",
        )

    def git_command(self, repo, command, *args, check=True):
        if command == "status":
            return self.status.get(repo.name, "")
        return self.tag_commit

    def test_tag_release_packages_verified_zip_and_checksum(self):
        version = package_release.release(self.case.root, self.env)
        self.assertEqual(version, "1.2.3-rc.1+build.03")
        dist = self.case.root / "dist"
        name = f"d2r-client-{version}-windows-x64.zip"
        self.assertEqual({p.name for p in dist.iterdir()}, {name, name + ".sha256"})
        digest = hashlib.sha256((dist / name).read_bytes()).hexdigest()
        self.assertEqual((dist / f"{name}.sha256").read_bytes(), f"{digest}  {name}\n".encode("ascii"))
        with zipfile.ZipFile(dist / name) as z:
            self.assertIsNone(z.testzip())
            build = json.loads(z.read("BUILD.json"))
            self.assertEqual(build["zip_number"], version)
            self.assertEqual(build["release_gate"], {"status": "local"})
            self.assertEqual(build["save_sha256"], self.case.save_pins)
            self.assertEqual(
                {member: hashlib.sha256(z.read(member)).hexdigest()
                 for member in z.namelist() if member.lower().endswith(".d2s")},
                self.case.save_pins,
            )
            self.assertEqual(len(build["save_sha256"]), 15)
            self.assertEqual(build["client_tree"], self.case.sources["d2r-client"])
            self.assertEqual(build["gateway_rev"], fixtures.GATEWAY_REV)
            self.assertEqual(build["gateway_sha256"], self.env["GATEWAY_SHA256"])
            self.assertEqual(build["d2_server"]["revision"], fixtures.REV)
            self.assertEqual(build["licences"]["files"], 35)
            manifest = z.read("d2r-realm.manifest").decode("utf-8").splitlines()
            self.assertIn(f"revision {self.case.sources['d2r-client']}", manifest)
            self.assertIn(f"source d2-gateway {fixtures.GATEWAY_REV}", manifest)
            self.assertIn(f"source d2-server {fixtures.REV}", manifest)
            self.assertEqual(z.read("ids.cmd"), package_release.package.launcher_bytes(package_release.package.IDS_CMD))
            self.assertEqual(z.read("ids.sh"), package_release.package.launcher_bytes(package_release.package.IDS_SH))
        with self.assertRaisesRegex(package_release.Refused, "fresh dist"):
            package_release.release(self.case.root, self.env)

    def test_dispatch_packages_without_tag(self):
        env = self.env | dict(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                              GITHUB_REF="refs/heads/main", GITHUB_REF_NAME="main", VERSION="")
        version = package_release.release(self.case.root, env)
        self.assertEqual(version, "0.0.0-dispatch.42")
        dist = self.case.root / "dist"
        self.assertTrue((dist / "d2r-client-0.0.0-dispatch.42-windows-x64.zip").is_file())
        self.assertTrue((dist / "d2r-client-0.0.0-dispatch.42-windows-x64.zip.sha256").is_file())

    def test_refuses_dirty_stack_privacy_or_tampered_inputs(self):
        self.status = {"d2-gateway": " M tracked"}
        with self.assertRaisesRegex(package_release.Refused, "Dirty"):
            package_release.release(self.case.root, self.env)
        self.status = {}

        with patch.object(package_release.package.TS, "check", return_value=["diverged"]), \
                self.assertRaisesRegex(package_release.Refused, "Translator source"):
            package_release.release(self.case.root, self.env)

        with patch.object(package_release.gate, "client_stack_problem", return_value="wrong stack"), \
                self.assertRaisesRegex(package_release.Refused, "stack"):
            package_release.release(self.case.root, self.env)

        bad_env = self.env | {"SERVER_MEMBERS_SHA256": "0" * 64}
        with self.assertRaisesRegex(package_release.Refused, "server members"):
            package_release.release(self.case.root, bad_env)

        bad_tag = self.env | {"VERSION": "1.02.3", "GITHUB_REF_NAME": "v1.02.3", "GITHUB_REF": "refs/tags/v1.02.3"}
        with self.assertRaisesRegex(package_release.Refused, "Invalid version tag"):
            package_release.release(self.case.root, bad_tag)

        self.assertFalse((self.case.root / "dist").exists())


if __name__ == "__main__":
    unittest.main()
