"""Tracked-tree personal-path privacy guard.

Scan tracked text files (`git ls-files -z`) for hardcoded OS user profile paths
such as `C:/Users/<name>/...`, `C:\\Users\\<name>\\...`, `/home/<name>/...`, or
`/Users/<name>/...`, while allowing OS system profiles, template placeholders,
and documented synthetic test names.

Usage:
    python -I scripts/release_privacy_guard.py [--repo DIR] [--json OUT]

Exit codes:
    0  clean (no violations)
    1  personal-path violation(s) found
    2  usage or git error
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple


class Violation(NamedTuple):
    """Redacted violation record. Never stores or prints the matched profile name."""

    path: str
    line: int
    kind: str


PERSONAL_PATH_RE = re.compile(
    r"""
    (?P<windows>
        (?<![A-Za-z0-9_])
        [A-Za-z]:[/\\]+users[/\\]+
        (?P<win_profile>[^/\\\s"'<>`(),;:|{}\[\]\x00-\x1f]+)
    )
    |
    (?P<unix>
        (?<![A-Za-z0-9_.-])(?<!:/)
        /(?P<unix_root>home|users)[/\\]+
        (?P<unix_profile>[^/\\\s"'<>`(),;:|{}\[\]\x00-\x1f]+)
    )
    """,
    re.IGNORECASE | re.VERBOSE,
)

TWO_WORD_NEXT_RE = re.compile(r"[ \t]+([A-Za-z][A-Za-z0-9_-]*)(?=$|[/\\\s\"'<>`(),;:|{}\[\]\x00-\x1f])")

ALLOWED_WINDOWS_PROFILES = frozenset({
    "public",
    "default",
    "default user",
    "all users",
})

ALLOWED_MACOS_PROFILES = frozenset({
    "shared",
})

ALLOWED_PLACEHOLDER_PROFILES = frozenset({
    "account",
    "alice",
    "bob",
    "decoy",
    "example",
    "example-account",
    "example-profile",
    "example-user",
    "fictional",
    "fixture",
    "imaginary",
    "imaginary profile",
    "makebelieve",
    "name",
    "owner",
    "placeholder",
    "player",
    "private-sentinel",
    "profile",
    "runner",
    "sample",
    "sentinel",
    "test",
    "test runner",
    "tester",
    "user",
    "username",
    "you",
    "your",
    "your-name",
    "your_name",
    "yourname",
})

TWO_WORD_WINDOWS_PROFILES = frozenset({
    "all users",
    "default user",
})

TWO_WORD_PLACEHOLDER_PROFILES = frozenset({
    "imaginary profile",
    "test runner",
})

# Negative-test fixtures that intentionally contain realistic profile names to
# verify binary and source privacy scanners. Scoped strictly to their test file.
FILE_ALLOWED_PROFILES: dict[str, frozenset[str]] = {
    "scripts/test_release_privacy.py": frozenset({
        "avery",
        "étoile",
        "空想",
        "realperson",
    }),
}

_TEMPLATE_CHARS = frozenset("%$*?~<>")


def is_binary(data: bytes) -> bool:
    """Return True when the file looks binary (contains a NUL byte in its prefix)."""
    return b"\0" in data[:8192]


def _is_template_token(token: str) -> bool:
    if token in ("", ".", ".."):
        return True
    if token[0] in "%$*?~":
        return True
    return any(ch in _TEMPLATE_CHARS for ch in token)


def _normalize_profile(raw: str) -> str:
    if raw in (".", ".."):
        return raw
    return raw.rstrip(".,;!?").casefold()


def _two_word_candidate(text: str, end: int, first: str) -> str | None:
    tail = TWO_WORD_NEXT_RE.match(text, end)
    if not tail:
        return None
    second = _normalize_profile(tail.group(1))
    return f"{first} {second}" if second else None


def _is_allowed_profile(kind: str, raw: str, text: str, end: int, rel_path: str) -> bool:
    if _is_template_token(raw):
        return True
    token = _normalize_profile(raw)
    if _is_template_token(token):
        return True

    pair = _two_word_candidate(text, end, token)
    if kind == "windows-user-path":
        if pair in TWO_WORD_WINDOWS_PROFILES or token in ALLOWED_WINDOWS_PROFILES:
            return True
    elif kind == "macos-user-path":
        if token in ALLOWED_MACOS_PROFILES:
            return True

    if pair in TWO_WORD_PLACEHOLDER_PROFILES or token in ALLOWED_PLACEHOLDER_PROFILES:
        return True

    normalized_path = rel_path.replace("\\", "/")
    file_allowed = FILE_ALLOWED_PROFILES.get(normalized_path)
    if file_allowed and token in file_allowed:
        return True

    return False


def scan_text(text: str, rel_path: str = "<input>") -> list[Violation]:
    """Scan UTF-8 text for personal OS user profile paths."""
    violations: list[Violation] = []
    for match in PERSONAL_PATH_RE.finditer(text):
        if match.group("windows") is not None:
            kind = "windows-user-path"
            raw_profile = match.group("win_profile")
        else:
            root = match.group("unix_root").casefold()
            kind = "linux-home-path" if root == "home" else "macos-user-path"
            raw_profile = match.group("unix_profile")

        if _is_allowed_profile(kind, raw_profile, text, match.end(), rel_path):
            continue

        line = text.count("\n", 0, match.start()) + 1
        violations.append(Violation(rel_path.replace("\\", "/"), line, kind))
    return violations


def scan_bytes(data: bytes, rel_path: str = "<input>") -> list[Violation]:
    """Scan raw file bytes, skipping binary files."""
    if is_binary(data):
        return []
    return scan_text(data.decode("utf-8", "replace"), rel_path)


def tracked_files(repo: Path) -> list[str]:
    """List tracked paths in a Git repository via `git ls-files -z`."""
    proc = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z"],
        capture_output=True,
        check=True,
    )
    paths: list[str] = []
    for raw in proc.stdout.split(b"\0"):
        if raw:
            paths.append(raw.decode("utf-8", "surrogateescape").replace("\\", "/"))
    return paths


def scan_repo(repo: Path) -> list[Violation]:
    """Scan all tracked text files in a Git repository for personal profile paths."""
    repo = Path(repo)
    violations: list[Violation] = []
    for rel_path in tracked_files(repo):
        full_path = repo / rel_path
        if not full_path.is_file():
            continue
        try:
            data = full_path.read_bytes()
        except OSError:
            continue
        violations.extend(scan_bytes(data, rel_path))
    return violations


def format_violation(v: Violation) -> str:
    """Format a violation without echoing the matched personal profile name."""
    return f"{v.path}:{v.line}: {v.kind}"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", default=str(Path(__file__).resolve().parents[1]),
                    help="Git repository root to scan (default: this checkout)")
    ap.add_argument("--json", help="optional path to write violations as JSON")
    args = ap.parse_args(argv)

    repo = Path(args.repo)
    if not repo.is_dir():
        print(f"release_privacy_guard: not a directory: {repo}", file=sys.stderr)
        return 2

    try:
        violations = scan_repo(repo)
    except (OSError, subprocess.CalledProcessError) as exc:
        print(f"release_privacy_guard: git ls-files failed: {exc}", file=sys.stderr)
        return 2

    print(f"release_privacy_guard: {len(violations)} violation(s)")
    for v in violations:
        print(f"  {format_violation(v)}")

    if args.json:
        payload = [v._asdict() for v in violations]
        Path(args.json).write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())
