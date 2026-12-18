"""Synthetic, offline checks. Run with python -I scripts/test_release_privacy.py."""
import importlib.util
import io
import contextlib
import subprocess
import tempfile
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent


def _load_sibling(name: str):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


privacy = _load_sibling("release_privacy")
guard = _load_sibling("release_privacy_guard")


class ReleasePrivacyTests(unittest.TestCase):
    def test_home_paths(self):
        for path in ("/home/fictional/.cargo/registry/src/lib.rs", "Q:/UsErS/Imaginary Profile/game",
                     r"Z:\Users\Avery\build.pdb", r"D:\\Users\\Avery\\file", r"/home\Étoile/src",
                     "/Users/空想", r"\\?\X:\Users\Avery"):
            for encoding in ("utf-8", "utf-16le"):
                with self.subTest(path=path, encoding=encoding):
                    # Packed literals need no leading boundary or trailing NUL.
                    with self.assertRaises(privacy.PrivacyError) as error:
                        privacy.check_binary("d2r-realm.exe", b"MZ!" + ("abc" + path).encode(encoding))
                    self.assertEqual(str(error.exception), "d2r-realm.exe: home-path=1, private-endpoint=0")

    def test_private_addresses(self):
        for literal in ("http://10.37.9.26:4812/", "172.16.0.1", "172.31.255.254:4501",
                        "192.168.249.173", "[FD12:3456::1]:4800", "fc17:fc23::a", "::ffff:10.45.12.83"):
            for encoding in ("utf-8", "utf-16le"):
                with self.subTest(literal=literal, encoding=encoding):
                    with self.assertRaises(privacy.PrivacyError) as error:
                        privacy.check_binary("d2-server.exe", b"MZ!" + (literal + "\0").encode(encoding))
                    self.assertEqual(str(error.exception), "d2-server.exe: home-path=0, private-endpoint=1")

    def test_library_fragments_templates_and_shared_profiles(self):
        strings = ("/home/", "X:\\Users\\", "/home/{user}/project", "/home/<profile>/",
                   "C:/Users/%USERNAME%/demo", r"C:\Users\Public\Documents", "C:/Users/Default/AppData",
                   "/home/../target", "/rustc/abc/library/src/lib.rs", "/cargo/registry/src/lib-10.0.3/src",
                   "10.0.22621.0", "1.10.11.12.13", "10.11.12.13.14", "110.11.12.13", "192.168.2.999")
        for encoding in ("utf-8", "utf-16le"):
            self.assertIsNone(privacy.check_binary("dxbc-shader-translator.exe", "\0".join(strings).encode(encoding)))

    def test_loopback_and_other_networks(self):
        strings = ("localhost:4800", "127.0.0.1:4800", "127.42.0.9", "0.0.0.0", "[::1]:4800",
                   "172.15.255.255", "172.32.0.0", "192.169.0.1", "192.0.2.1:80", "2001:db8:fd00::1")
        for encoding in ("utf-8", "utf-16le"):
            self.assertIsNone(privacy.check_binary("d2r-client.exe", "\0".join(strings).encode(encoding)))

    def test_aggregate_and_redact_even_untrusted_name(self):
        path = "/home/makebelieve/work/"
        data = b"MZ!" + ((path + "\0") * 2 + "10.43.65.87:4567\0").encode()
        data += (path + "\0[fd94::9]:4568").encode("utf-16le")
        with self.assertRaises(privacy.PrivacyError) as error:
            privacy.check_binary(path + "d2r-client.exe\nfake", data)
        self.assertEqual(str(error.exception), "binary: home-path=3, private-endpoint=2")


class PersonalPathGuardTests(unittest.TestCase):
    def test_detects_windows_personal_paths(self):
        cases = (
            ("C:/Users/realperson/source/repos/game/file.rs", 1),  # fixture
            (r"let p = r'C:\Users\realperson\Documents\save.d2s';", 1),  # fixture
            ('path = "C:\\\\Users\\\\realperson\\\\Desktop\\\\dump.txt"', 1),  # fixture
            (r"\\?\D:\Users\realperson\build.pdb", 1),  # fixture
            (r"d:/UsErS/realperson\nested/file.toml", 1),  # fixture
            ('USERPROFILE = "C:/Users/realperson"', 1),  # fixture
            ("file:///C:/Users/realperson/project/main.rs", 1),  # fixture
            ("line 1\n// note: C:/Users/realperson/notes.md\nline 3", 2),  # fixture
            ("C:\\Users\\" + "All\\Documents\\file.txt", 1),  # fixture
        )
        for text, expected_line in cases:
            with self.subTest(text=text):
                got = guard.scan_text(text, "src/example.rs")
                self.assertEqual(got, [guard.Violation("src/example.rs", expected_line, "windows-user-path")])
                self.assertNotIn("realperson", guard.format_violation(got[0]))

    def test_detects_linux_and_macos_personal_paths(self):
        linux_cases = (
            ("/home/realperson/.cargo/config.toml", 1),  # fixture
            ('HOME="/home/realperson"', 1),  # fixture
            ("file:///home/realperson/src/lib.rs", 1),  # fixture
            ("ok\n/home/realperson/work\n", 2),  # fixture
            (r"/home\Étoile/src/lib.rs", 1),  # fixture
        )
        for text, expected_line in linux_cases:
            with self.subTest(text=text):
                got = guard.scan_text(text, "src/example.rs")
                self.assertEqual(got, [guard.Violation("src/example.rs", expected_line, "linux-home-path")])

        macos_cases = (
            ("/Users/realperson/Library/Application Support/game", 1),  # fixture
            ('HOME = "/Users/realperson"', 1),  # fixture
            ("/Users/空想/data", 1),  # fixture
        )
        for text, expected_line in macos_cases:
            with self.subTest(text=text):
                got = guard.scan_text(text, "src/example.rs")
                self.assertEqual(got, [guard.Violation("src/example.rs", expected_line, "macos-user-path")])

    def test_allows_system_profiles_templates_and_placeholders(self):
        allowed_lines = (
            r"C:\Users\Public\Documents\save",
            "C:/Users/Default/AppData/Local",
            r"C:\Users\Default User\AppData",
            r"C:\Users\All Users\Application Data",  # fixture
            "/Users/Shared/game",  # fixture
            "/home/",
            r"X:\Users\\",
            "/home/{user}/project",
            "/home/<profile>/repo",
            "C:/Users/%USERNAME%/demo",
            "/home/$USER/work",
            "/home/${USER}/work",
            "/home/../target",
            "/home/./config",  # fixture
            "/home/*",
            r"C:\Users\user\repo",  # fixture
            "C:/Users/alice/work",  # fixture
            r"C:\Users\bob\work",  # fixture
            r"C:\Users\player\saves",  # fixture
            r"C:\Users\tester\AppData\Local",  # fixture
            r"C:\Users\Test Runner",
            "/home/runner/work/d2r-client",
            "/home/alice/.d2r-client",  # fixture
            "/Users/alice/.d2r-client",  # fixture
            "/Users/decoy",  # fixture
            "/home/example/repo",
            "/home/name/repo",  # fixture
            "/home/your/repo",  # fixture
            "https://example.com/users/realperson",  # fixture
            "http://localhost:8080/home/realperson",  # fixture
            "https://home/realperson",  # fixture
            "../users/realperson/file",  # fixture
            "./home/realperson/file",  # fixture
            "assets/home/realperson/file",  # fixture
        )
        for text in allowed_lines:
            with self.subTest(text=text):
                self.assertEqual(guard.scan_text(text, "src/example.rs"), [])

    def test_file_scoped_exemption_stays_strictly_local(self):
        # Negative-test fixture names are allowed only in this test file, never elsewhere.
        fixture_samples = (
            r"Z:\Users\Avery\build.pdb",  # fixture
            "C:/Users/realperson/src",  # fixture
        )
        for sample in fixture_samples:
            with self.subTest(sample=sample):
                self.assertEqual(guard.scan_text(sample, "scripts/test_release_privacy.py"), [])
                self.assertEqual(len(guard.scan_text(sample, "src/lib.rs")), 1)

    def test_scan_repo_uses_git_ls_files_and_skips_binaries(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            (repo / "clean.rs").write_text('let p = r"C:\\Users\\alice\\game";\n', encoding="utf-8")  # fixture
            (repo / "asset.bin").write_bytes(b"BIN\0C:/Users/realperson/ignored.pdb\0")  # fixture
            (repo / "untracked.txt").write_text("C:/Users/realperson/untracked\n", encoding="utf-8")  # fixture
            subprocess.run(["git", "-C", str(repo), "add", "clean.rs", "asset.bin"], check=True)

            self.assertEqual(guard.scan_repo(repo), [])

            leak = repo / "src" / "leak.rs"
            leak.parent.mkdir(parents=True, exist_ok=True)
            leak.write_text(
                'const WIN: &str = "C:/Users/realperson/game";\n'  # fixture
                'const NIX: &str = "/home/realperson/game";\n',  # fixture
                encoding="utf-8",
            )
            subprocess.run(["git", "-C", str(repo), "add", "src/leak.rs"], check=True)

            got = guard.scan_repo(repo)
            self.assertEqual(
                got,
                [
                    guard.Violation("src/leak.rs", 1, "windows-user-path"),
                    guard.Violation("src/leak.rs", 2, "linux-home-path"),
                ],
            )

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = guard.main(["--repo", str(repo)])
            self.assertEqual(rc, 1)
            self.assertIn("src/leak.rs:1: windows-user-path", out.getvalue())
            self.assertIn("src/leak.rs:2: linux-home-path", out.getvalue())
            self.assertNotIn("realperson", out.getvalue())

    def test_tracked_client_repository_has_no_personal_paths(self):
        violations = guard.scan_repo(REPO_ROOT)
        formatted = [guard.format_violation(v) for v in violations]
        self.assertEqual(formatted, [], f"Personal profile paths found in tracked files: {formatted}")

    def test_tracked_wasm_modules_have_no_build_paths(self):
        # The client embeds bundled mods with include_bytes!, so a panic location
        # left in a committed module would fail the release upload check.
        listed = subprocess.run(["git", "-C", str(REPO_ROOT), "ls-files", "-z", "--", "*.wasm"],
                                capture_output=True, check=True).stdout.split(b"\0")
        modules = [name.decode() for name in listed if name]
        self.assertTrue(modules)
        for name in modules:
            with self.subTest(module=name):
                privacy.check_binary(name, (REPO_ROOT / name).read_bytes())


if __name__ == "__main__":
    unittest.main()
