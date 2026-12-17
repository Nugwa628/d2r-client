"""Offline CPU regression tests for tools/ci/windows-pins.ps1 Verify pin checks.

Run with:
    python -I -B scripts/test_windows_pins.py
"""
from __future__ import annotations

import contextlib
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch


REPO_ROOT = Path(__file__).resolve().parents[1]
PINS_PS1 = REPO_ROOT / "tools/ci/windows-pins.ps1"

sys.path.insert(0, str(REPO_ROOT / "tools"))
import d2layout as real_layout

CLIENT_REV = "a" * 40
ENGINE_REV = "b" * 40
PROTO_REV = "c" * 40
DRIFT_PROTO_REV = "9" * 40
CASC_REV = "d" * 40
TRANSLATOR_REV = "e" * 40
GATEWAY_REV = "f" * 40
WGPU_REV = "1" * 40
BNET_REV = "2a" * 20
OTHER_BNET_REV = "3b" * 20


def embedded_pins_script() -> str:
    return PINS_PS1.read_text(encoding="utf-8").split("@'\n", 1)[1].split("\n'@", 1)[0]


def write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def default_client_toml(*, bnet_line: str | None = None, dev_proto_rev: str = PROTO_REV) -> str:
    if bnet_line is None:
        bnet_line = (
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}" }}'
        )
    dep_block = [
        f'd2-gs = {{ git = "https://github.com/5andr0/d2-proto", rev = "{PROTO_REV}" }}',
        f'd2r-assets = {{ git = "https://github.com/5andr0/d2r-engine", rev = "{ENGINE_REV}" }}',
    ]
    if bnet_line:
        dep_block.append(bnet_line)
    return (
        '[package]\nname = "d2r-client"\nversion = "0.1.0"\n\n'
        "[dependencies]\n"
        + "\n".join(dep_block)
        + "\n\n[dev-dependencies]\n"
        f'd2-gs = {{ git = "https://github.com/5andr0/d2-proto", rev = "{dev_proto_rev}" }}\n'
    )


def default_tool_toml(name: str, crate: str, *, rev: str = PROTO_REV, extra: str = "", dev_rev: str | None = None) -> str:
    body = (
        f'[package]\nname = "{name}"\nversion = "0.1.0"\n\n'
        "[dependencies]\n"
        f'{crate} = {{ git = "https://github.com/5andr0/d2-proto", rev = "{rev}"{extra} }}\n'
    )
    if dev_rev is not None:
        body += (
            "\n[dev-dependencies]\n"
            f'{crate} = {{ git = "https://github.com/5andr0/d2-proto", rev = "{dev_rev}" }}\n'
        )
    return body


def default_client_lock(
    *,
    bnet_source: str | None = f"git+https://github.com/5andr0/bnet-crypt-vm?rev={BNET_REV}#{BNET_REV}",
    client_deps: tuple[str, ...] = ("bnet-crypt-vm", "wgpu"),
    extra_packages: str = "",
) -> str:
    deps_toml = ", ".join(f'"{d}"' for d in client_deps)
    blocks = [
        "version = 4\n",
        f'[[package]]\nname = "d2r-client"\nversion = "0.1.0"\ndependencies = [{deps_toml}]\n',
        (
            '[[package]]\nname = "wgpu"\nversion = "30.0.1"\n'
            f'source = "git+https://github.com/5andr0/wgpu?rev={WGPU_REV}#{WGPU_REV}"\n'
        ),
    ]
    if bnet_source is not None:
        blocks.append(
            f'[[package]]\nname = "bnet-crypt-vm"\nversion = "0.2.0"\nsource = "{bnet_source}"\n'
        )
    if extra_packages:
        blocks.append(extra_packages)
    return "\n".join(blocks)


def default_translator_lock(extra_packages: str = "") -> str:
    return (
        "version = 4\n\n"
        '[[package]]\nname = "wgpu"\nversion = "30.0.1"\n'
        f'source = "git+https://github.com/5andr0/wgpu?rev={WGPU_REV}#{WGPU_REV}"\n'
        + extra_packages
    )


def default_gateway_lock(extra_packages: str = "") -> str:
    return (
        "version = 4\n\n"
        '[[package]]\nname = "d2-bnet"\nversion = "0.1.0"\n'
        f'source = "git+https://github.com/5andr0/d2-proto?rev={PROTO_REV}#{PROTO_REV}"\n'
        + extra_packages
    )


class WindowsPinsVerifyTests(unittest.TestCase):
    SCRIPT = embedded_pins_script()

    def build_fixture(self, root: Path) -> None:
        client = root / "d2r-client"
        write_text(client / "tools/ci/gateway.rev", GATEWAY_REV + "\n")
        write_text(client / "Cargo.toml", default_client_toml())
        write_text(client / "Cargo.lock", default_client_lock())
        write_text(client / "tools/d2r-realm/Cargo.toml", default_tool_toml("d2r-realm", "d2-bnet"))
        write_text(client / "tools/d2r-test-saves/Cargo.toml", default_tool_toml("d2r-test-saves", "d2-save"))
        write_text(
            client / "tools/d2r-stage-server/Cargo.toml",
            default_tool_toml("d2r-stage-server", "d2-gs", dev_rev=PROTO_REV),
        )
        # Generated build output under target/ must be ignored when Verify re-runs after compilation.
        write_text(
            client / "target/generated/Cargo.toml",
            default_tool_toml("generated", "d2-gs", rev=DRIFT_PROTO_REV),
        )
        write_text(root / "dxbc-shader-translator/Cargo.lock", default_translator_lock())
        write_text(root / "d2-gateway/Cargo.lock", default_gateway_lock())

    def make_layout(self, root: Path) -> Mock:
        heads = {
            "d2r-client": CLIENT_REV,
            "d2r-engine": ENGINE_REV,
            "d2-proto": PROTO_REV,
            "casc-reader-rs": CASC_REV,
            "dxbc-shader-translator": TRANSLATOR_REV,
            "d2-gateway": GATEWAY_REV,
        }
        repo_pins_map = {
            "d2r-client": {"d2r-engine": ENGINE_REV, "d2-proto": PROTO_REV},
            "d2r-engine": {"casc-reader-rs": CASC_REV},
            "d2-gateway": {"d2-proto": PROTO_REV},
        }
        mock_layout = Mock()
        mock_layout.GITHUB_HTTPS = real_layout.GITHUB_HTTPS
        mock_layout.GIT_URL_RE = real_layout.GIT_URL_RE
        mock_layout.FORKS = real_layout.FORKS
        mock_layout.TRANSLATOR_REPO = real_layout.TRANSLATOR_REPO
        mock_layout.head.side_effect = lambda repo: heads[repo.name]
        mock_layout.git.return_value = ""
        mock_layout.translator_pin.return_value = TRANSLATOR_REV
        mock_layout.repo_pins.side_effect = lambda repo: repo_pins_map[repo.name]
        mock_layout.sources.return_value = {
            "primary": "d2r-client",
            "repos": {name: {"head": sha} for name, sha in heads.items() if name != "d2-gateway"},
            "forks": {"wgpu": WGPU_REV, "bnet-crypt-vm": BNET_REV},
            "problems": [],
        }
        mock_layout.flat.side_effect = real_layout.flat
        return mock_layout

    def run_verify(self, mutate=None) -> tuple[int, str]:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            self.build_fixture(root)
            if mutate is not None:
                mutate(root)
            mock_layout = self.make_layout(root)
            env = {"GITHUB_SHA": CLIENT_REV}
            stdout = io.StringIO()
            with (
                contextlib.chdir(root),
                contextlib.redirect_stdout(stdout),
                patch.dict(os.environ, env, clear=True),
                patch.dict(sys.modules, d2layout=mock_layout),
                patch.object(sys, "argv", ["-", "Verify"]),
                patch.object(sys, "path", sys.path.copy()),
            ):
                try:
                    exec(self.SCRIPT, {})
                except SystemExit as exc:
                    code = exc.code if isinstance(exc.code, int) else 1
                    msg = "" if isinstance(exc.code, int) else str(exc.code)
                    return code, msg
            return 0, stdout.getvalue()

    def assert_rejected(self, mutate, pattern: str) -> None:
        code, msg = self.run_verify(mutate)
        self.assertNotEqual(code, 0, f"expected rejection matching {pattern!r}, got success")
        self.assertRegex(msg, pattern)

    def test_valid_client_bnet_crypt_vm_and_aligned_tools_pass(self) -> None:
        code, out = self.run_verify()
        self.assertEqual(code, 0, out)
        self.assertIn(f"d2r-client {CLIENT_REV}", out)

    def test_rejects_bnet_crypt_vm_lock_sha_or_url_mismatch(self) -> None:
        bad_sources = (
            f"git+https://github.com/5andr0/bnet-crypt-vm?rev={OTHER_BNET_REV}#{OTHER_BNET_REV}",
            f"git+https://github.com/5andr0/bnet-crypt-vm?rev={BNET_REV}#{OTHER_BNET_REV}",
            f"git+https://github.com/5andr0/bnet-crypt-vm?branch=main#{BNET_REV}",
            f"git+https://github.com/5andr0/bnet-crypt-vm.git?rev={BNET_REV}#{BNET_REV}",
            f"git+https://github.com/other/bnet-crypt-vm?rev={BNET_REV}#{BNET_REV}",
            "registry+https://github.com/rust-lang/crates.io-index",
        )
        for bad in bad_sources:
            with self.subTest(bad=bad):
                self.assert_rejected(
                    lambda r, src=bad: write_text(r / "d2r-client/Cargo.lock", default_client_lock(bnet_source=src)),
                    r"Mismatched bnet-crypt-vm lock source",
                )

    def test_rejects_bnet_crypt_vm_manifest_url_or_sha_errors(self) -> None:
        bad_lines = (
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm.git", rev = "{BNET_REV}" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/other/bnet-crypt-vm", rev = "{BNET_REV}" }}',
            f'bnet-crypt-vm = {{ git = "ssh://git@github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV[:12]}" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV.upper()}" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{"0" * 40}" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}", branch = "main" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}", tag = "v0.2.0" }}',
            f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}", path = "../x" }}',
            f'bnet-crypt-vm = {{ package = "other", git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}" }}',
        )
        for line in bad_lines:
            with self.subTest(line=line):
                self.assert_rejected(
                    lambda r, decl=line: write_text(r / "d2r-client/Cargo.toml", default_client_toml(bnet_line=decl)),
                    r"Root Cargo\.toml \[dependencies\] bnet-crypt-vm must pin",
                )

    def test_rejects_bnet_crypt_vm_missing_from_manifest_or_lock_or_duplicated(self) -> None:
        self.assert_rejected(
            lambda r: write_text(r / "d2r-client/Cargo.toml", default_client_toml(bnet_line="")),
            r"Unexpected git dependency for bnet-crypt-vm in d2r-client",
        )
        self.assert_rejected(
            lambda r: write_text(
                r / "d2r-client/Cargo.lock",
                default_client_lock(bnet_source=None, client_deps=("wgpu",)),
            ),
            r"Expected one bnet-crypt-vm lock entry in d2r-client, found 0",
        )
        duplicate = (
            '\n[[package]]\nname = "bnet-crypt-vm"\nversion = "0.2.1"\n'
            f'source = "git+https://github.com/5andr0/bnet-crypt-vm?rev={BNET_REV}#{BNET_REV}"\n'
        )
        self.assert_rejected(
            lambda r: write_text(r / "d2r-client/Cargo.lock", default_client_lock(extra_packages=duplicate)),
            r"Expected one bnet-crypt-vm lock entry in d2r-client, found 2",
        )

    def test_rejects_extra_crate_or_indirect_or_non_client_bnet_crypt_vm(self) -> None:
        extra_crate = (
            '\n[[package]]\nname = "bnet-crypt-vm-helper"\nversion = "0.2.0"\n'
            f'source = "git+https://github.com/5andr0/bnet-crypt-vm?rev={BNET_REV}#{BNET_REV}"\n'
        )
        self.assert_rejected(
            lambda r: write_text(r / "d2r-client/Cargo.lock", default_client_lock(extra_packages=extra_crate)),
            r"Unexpected git dependency for bnet-crypt-vm-helper in d2r-client",
        )
        indirect_consumer = '\n[[package]]\nname = "helper"\nversion = "0.1.0"\ndependencies = ["bnet-crypt-vm"]\n'
        self.assert_rejected(
            lambda r: write_text(
                r / "d2r-client/Cargo.lock",
                default_client_lock(client_deps=("wgpu",), extra_packages=indirect_consumer),
            ),
            r"direct dependency of d2r-client only",
        )
        self.assert_rejected(
            lambda r: write_text(
                r / "d2r-client/Cargo.lock",
                default_client_lock(extra_packages=indirect_consumer),
            ),
            r"direct dependency of d2r-client only",
        )
        bnet_pkg = (
            '\n[[package]]\nname = "bnet-crypt-vm"\nversion = "0.2.0"\n'
            f'source = "git+https://github.com/5andr0/bnet-crypt-vm?rev={BNET_REV}#{BNET_REV}"\n'
        )
        self.assert_rejected(
            lambda r: write_text(r / "dxbc-shader-translator/Cargo.lock", default_translator_lock(bnet_pkg)),
            r"Unexpected git dependency for bnet-crypt-vm in dxbc-shader-translator",
        )
        self.assert_rejected(
            lambda r: write_text(r / "d2-gateway/Cargo.lock", default_gateway_lock(bnet_pkg)),
            r"Unexpected git dependency for bnet-crypt-vm in d2-gateway",
        )
        self.assert_rejected(
            lambda r: write_text(
                r / "d2r-client/tools/d2r-realm/Cargo.toml",
                default_tool_toml("d2r-realm", "d2-bnet")
                + f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}" }}\n',
            ),
            r"Unexpected bnet-crypt-vm declaration in tools/d2r-realm/Cargo\.toml",
        )
        self.assert_rejected(
            lambda r: write_text(
                r / "d2r-client/Cargo.toml",
                default_client_toml(bnet_line="")
                + f'bnet-crypt-vm = {{ git = "https://github.com/5andr0/bnet-crypt-vm", rev = "{BNET_REV}" }}\n',
            ),
            r"Unexpected bnet-crypt-vm declaration in Cargo\.toml \[dev-dependencies\]",
        )

    def test_rejects_unallowed_other_git_dependency_in_client_lock(self) -> None:
        other_git = (
            '\n[[package]]\nname = "rogue"\nversion = "0.1.0"\n'
            f'source = "git+https://github.com/5andr0/rogue?rev={WGPU_REV}#{WGPU_REV}"\n'
        )
        self.assert_rejected(
            lambda r: write_text(r / "d2r-client/Cargo.lock", default_client_lock(extra_packages=other_git)),
            r"Unexpected git dependency for rogue in d2r-client",
        )

    def test_rejects_tool_and_root_manifest_d2_proto_drift(self) -> None:
        cases = (
            (
                "d2r-realm drifted rev",
                "d2r-client/tools/d2r-realm/Cargo.toml",
                default_tool_toml("d2r-realm", "d2-bnet", rev=DRIFT_PROTO_REV),
                r"tools/d2r-realm/Cargo\.toml \[dependencies\] d2-bnet d2-proto pin does not match root",
            ),
            (
                "d2r-test-saves drifted rev",
                "d2r-client/tools/d2r-test-saves/Cargo.toml",
                default_tool_toml("d2r-test-saves", "d2-save", rev=DRIFT_PROTO_REV),
                r"tools/d2r-test-saves/Cargo\.toml \[dependencies\] d2-save d2-proto pin does not match root",
            ),
            (
                "d2r-stage-server dependencies drifted rev",
                "d2r-client/tools/d2r-stage-server/Cargo.toml",
                default_tool_toml("d2r-stage-server", "d2-gs", rev=DRIFT_PROTO_REV, dev_rev=PROTO_REV),
                r"tools/d2r-stage-server/Cargo\.toml \[dependencies\] d2-gs d2-proto pin does not match root",
            ),
            (
                "d2r-stage-server dev-dependencies drifted rev",
                "d2r-client/tools/d2r-stage-server/Cargo.toml",
                default_tool_toml("d2r-stage-server", "d2-gs", rev=PROTO_REV, dev_rev=DRIFT_PROTO_REV),
                r"tools/d2r-stage-server/Cargo\.toml \[dev-dependencies\] d2-gs d2-proto pin does not match root",
            ),
            (
                "tool manifest branch alongside rev",
                "d2r-client/tools/d2r-realm/Cargo.toml",
                default_tool_toml("d2r-realm", "d2-bnet", extra=', branch = "main"'),
                r"tools/d2r-realm/Cargo\.toml \[dependencies\] d2-bnet d2-proto pin does not match root",
            ),
            (
                "tool manifest non-canonical url",
                "d2r-client/tools/d2r-realm/Cargo.toml",
                default_tool_toml("d2r-realm", "d2-bnet").replace("/d2-proto\"", "/d2-proto.git\""),
                r"tools/d2r-realm/Cargo\.toml \[dependencies\] d2-bnet d2-proto pin does not match root",
            ),
            (
                "root dev-dependencies drifted rev",
                "d2r-client/Cargo.toml",
                default_client_toml(dev_proto_rev=DRIFT_PROTO_REV),
                r"Cargo\.toml \[dev-dependencies\] d2-gs d2-proto pin does not match root",
            ),
            (
                "tool manifest d2-proto patch",
                "d2r-client/tools/d2r-realm/Cargo.toml",
                default_tool_toml("d2r-realm", "d2-bnet")
                + '\n[patch."https://github.com/5andr0/d2-proto"]\nd2-bnet = { path = "../x" }\n',
                r"Unexpected d2-proto patch in tools/d2r-realm/Cargo\.toml",
            ),
        )
        for label, rel, content, pattern in cases:
            with self.subTest(label=label):
                self.assert_rejected(lambda r, p=rel, text=content: write_text(r / p, text), pattern)

    def test_current_checkout_manifests_and_lock_align(self) -> None:
        # Execute only the helper definitions from windows-pins.ps1 against the real checkout (read-only).
        defs = self.SCRIPT.split("\nclient_sha = ", 1)[0]
        ns = {"layout": real_layout}
        exec(defs, ns)
        proto_rev = real_layout.repo_pins(REPO_ROOT)["d2-proto"]
        bnet_source = ns["verify_client_manifests"](REPO_ROOT, proto_rev)
        self.assertIsNotNone(bnet_source)
        self.assertRegex(
            bnet_source,
            r"^git\+https://github\.com/5andr0/bnet-crypt-vm\?rev=[0-9a-f]{40}#[0-9a-f]{40}$",
        )
        import tomllib

        lock = tomllib.loads((REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8"))
        bnet_pkgs = [p for p in lock["package"] if p["name"] == "bnet-crypt-vm"]
        self.assertEqual(len(bnet_pkgs), 1)
        self.assertEqual(bnet_pkgs[0].get("source"), bnet_source)
        dependents = [
            p["name"]
            for p in lock["package"]
            if any(d == "bnet-crypt-vm" or d.startswith("bnet-crypt-vm ") for d in p.get("dependencies", ()))
        ]
        self.assertEqual(dependents, ["d2r-client"])


if __name__ == "__main__":
    unittest.main()
