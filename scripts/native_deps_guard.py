"""Native dependency guard (deps 1209): keep the product workspaces free of native C/C++ builds.

    python -I scripts/native_deps_guard.py [--worktree DIR] [--json OUT]

Checks the product workspaces d2r-engine, d2r-client, d2r-server, d2r-es and dxbc-shader-translator (the
public source of the shipped shader translator) of a tree (a worktree's files,
so a pick or release is checked as it stands):

  lock-crate     A Cargo.lock lists `zstd`, `zstd-sys`, `zstd-safe` or `zstandard` (from any source; Zstandard is
                 structured-zstd, called directly), or `mimalloc` / `libmimalloc-sys` (the allocator is the pure-Rust
                 rusty_alloc), or `lblake3` (BLAKE3 is unused). Cooked block deduplication and mesh IDs use XXH3-64
                 from `twox-hash`.
  manifest-crate A Cargo.toml of ours declares one of those crates (any dependency table, also target-specific
                 and [workspace.dependencies]; a `package = "..."` rename counts by the real crate name).
  zstd-standin   Call `structured_zstd::...` directly. This rule flags a stand-in for `zstd` if a Cargo.toml of ours
                 has a dependency key `zstd` (any `package =`, also `zstd.workspace = true`) or a key or
                 `package = "d2r-zstd"`, or a package named `zstd` / `d2r-zstd`. It also flags a Cargo.lock listing
                 `d2r-zstd` or an authored patch (`*.edits.json`) that inserts such a Cargo.toml entry.
  zstd-path      A Rust source of ours, or Rust text an authored patch inserts, uses a `zstd::` path or `use zstd` /
                 `extern crate zstd` (word boundary: `structured_zstd::` and `libzstd::` are fine; `//` comment
                 lines are ignored).
  cc-build-dep   A Cargo.toml of ours has `cc` or `cmake` as a build-dependency or as a workspace dependency.
  build-script-c A build script of ours drives a C/C++/asm compiler (`cc::Build`, `cmake::`, a `cl`/`clang`/`gcc`/
                 `nasm`/`ml64` command).
  bitknit-cpp    `bitknit.cpp` exists, or a Rust/C/C++ source defines or declares `d2r_bitknit_decode`.
  blake3-registry A Cargo.lock lists the crates.io `blake3` package, or a Cargo.toml of ours declares or patches
                 `blake3` at all (BLAKE3 not used at all; registry blake3 still rejected; `workspace = true` is
                 checked at the workspace). `rotaryengine` (lblake3's former `gatling` thread pool) stays a
                 lock-crate / manifest-crate.

No path of ours is allowlisted (ALLOW is empty). Generated or third-party trees are skipped (`.patched`,
`.native-deps`, `target`, `.git`, `node_modules`).
Exit codes: 0 clean, 1 violations, 2 usage error.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tomllib
from pathlib import Path

# d2r-server is the monorepo name of d2-server (kept for old trees).
WORKSPACES = ("d2r-engine", "d2r-client", "d2r-server", "d2-server", "d2-proto", "d2r-es", "dxbc-shader-translator")
SKIP_DIRS = {"target", ".patched", ".native-deps", ".git", "node_modules"}
ALLOW: tuple[str, ...] = ()  # path prefixes exempt from every rule; none since the 2026-12-09 oracle removal
DENY_CRATES = {"zstd", "zstd-sys", "zstd-safe", "zstandard", "mimalloc", "libmimalloc-sys", "rotaryengine", "lblake3"}
BUILD_TOOLS = {"cc", "cmake"}
DEP_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
ZSTD_KEYS = {"zstd", "d2r-zstd"}  # dependency keys / package names a Zstandard stand-in would use
ZSTD_PATH_RE = re.compile(r"(?<![A-Za-z0-9_])zstd::|(?<![A-Za-z0-9_])(?:use|extern\s+crate)\s+(?:::)?zstd\b")
EDIT_TOML_ZSTD_RE = re.compile(
    r"^\s*\[(?:[^\]]*\.)?dependencies\.(?:zstd|d2r-zstd)\]|^\s*(?:zstd|d2r-zstd)(?:\.workspace)?\s*=|"
    r"\bpackage\s*=\s*\"(?:zstd|d2r-zstd)\"", re.M)
C_COMPILE_RE = re.compile(
    r"\bcc::(?:Build|Tool|windows_registry)\b|\bcmake::|"
    r"Command::new\(\s*\"(?:cl|clang|clang\+\+|clang-cl|gcc|g\+\+|cc|c\+\+|nasm|yasm|ml64|ml|armasm64)(?:\.exe)?\"")
BITKNIT_RS_RE = re.compile(r"\bfn\s+d2r_bitknit_decode\b")
BITKNIT_C_RE = re.compile(r"\bd2r_bitknit_decode\s*\(")
SOURCE_EXT = {".rs", ".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp"}


def rel(root: Path, p: Path) -> str:
    return p.relative_to(root).as_posix()


def allowed(path: str) -> bool:
    return any(path.startswith(a) for a in ALLOW)


def walk(root: Path, top: str):
    base = root / top
    if not base.is_dir():
        return
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        for f in sorted(filenames):
            p = Path(dirpath) / f
            if not allowed(rel(root, p)):
                yield p


def load_toml(p: Path) -> tuple[dict | None, str | None]:
    try:
        return tomllib.loads(p.read_text(encoding="utf-8", errors="replace")), None
    except (OSError, tomllib.TOMLDecodeError) as e:
        return None, str(e)


def dep_entries(doc: dict):
    """(table label, dependency key, spec) of every dependency declaration in a manifest."""
    for t in DEP_TABLES:
        for k, v in (doc.get(t) or {}).items():
            yield t, k, v
    for target, tdoc in (doc.get("target") or {}).items():
        for t in DEP_TABLES:
            for k, v in ((tdoc or {}).get(t) or {}).items():
                yield f"target.{target}.{t}", k, v
    for k, v in ((doc.get("workspace") or {}).get("dependencies") or {}).items():
        yield "workspace.dependencies", k, v


def crate_name(key: str, spec) -> str:
    return spec.get("package", key) if isinstance(spec, dict) else key


def inherits(spec) -> bool:
    return isinstance(spec, dict) and spec.get("workspace") is True


def rust_zstd_paths(text: str):
    """(line, match) of each `zstd::` path / `use zstd` in Rust text, skipping `//` comment lines."""
    for m in ZSTD_PATH_RE.finditer(text):
        start = text.rfind("\n", 0, m.start()) + 1
        if text[start:m.start()].lstrip().startswith("//"):
            continue
        yield text.count("\n", 0, m.start()) + 1, m.group(0)


def tops(root: Path) -> list[str]:
    """The workspaces of a tree: the WORKSPACES folders under a layout root, or the tree itself when it is one
    repository checkout (`""`), so a lone clone is never checked as an empty tree."""
    found = [top for top in WORKSPACES if (Path(root) / top).is_dir()]
    if not found and (Path(root) / "Cargo.toml").is_file():
        return [""]
    return found


def check(root: Path) -> list[dict]:
    root = Path(root)
    deny = DENY_CRATES
    out: list[dict] = []

    def v(rule: str, path: str, detail: str) -> None:
        out.append({"rule": rule, "path": path, "detail": detail})

    for top in tops(root):
        for p in walk(root, top):
            r = rel(root, p)
            name = p.name
            if name == "Cargo.lock":
                doc, err = load_toml(p)
                if doc is None:
                    v("lock-crate", r, f"unreadable lockfile: {err}")
                    continue
                pkgs = doc.get("package", [])
                for pkg in pkgs:
                    n, src = pkg.get("name", ""), pkg.get("source", "")
                    if n in deny:
                        v("lock-crate", r, f"{n} {pkg.get('version', '')} ({src or 'path'})")
                    if n == "d2r-zstd":
                        v("zstd-standin", r, f"d2r-zstd {pkg.get('version', '')} (call structured_zstd directly)")
                    if n == "blake3" and src:
                        v("blake3-registry", r, f"blake3 {pkg.get('version', '')} ({src})")
            elif name == "Cargo.toml":
                doc, err = load_toml(p)
                if doc is None:
                    v("manifest-crate", r, f"unreadable manifest: {err}")
                    continue
                for table, key, spec in dep_entries(doc):
                    if key in ZSTD_KEYS or crate_name(key, spec) == "d2r-zstd":
                        if crate_name(key, spec) not in deny or inherits(spec):
                            v("zstd-standin", r, f"[{table}] {key} -> {crate_name(key, spec)} (write structured-zstd and call structured_zstd::... directly)")
                    if inherits(spec):
                        continue  # the workspace declaration is checked where it is written
                    crate = crate_name(key, spec)
                    if crate in deny:
                        v("manifest-crate", r, f"[{table}] {key} -> {crate}")
                    if crate in BUILD_TOOLS and (table.endswith("build-dependencies") or table == "workspace.dependencies"):
                        v("cc-build-dep", r, f"[{table}] {key} -> {crate}")
                    if crate == "blake3":
                        v("blake3-registry", r, f"[{table}] {key} -> {spec!r} (BLAKE3 is not used: hash with twox_hash::XxHash3_64)")
                for src_name, patches in (doc.get("patch") or {}).items():
                    for key, spec in (patches or {}).items():
                        if crate_name(key, spec) == "blake3":
                            v("blake3-registry", r, f"[patch.{src_name}] {key} -> {spec!r} (BLAKE3 is not used: hash with twox_hash::XxHash3_64)")
                for table, key, spec in dep_entries(doc):
                    if inherits(spec) and crate_name(key, spec) in BUILD_TOOLS and table.endswith("build-dependencies"):
                        v("cc-build-dep", r, f"[{table}] {key}.workspace = true")
                pkg = doc.get("package")
                if isinstance(pkg, dict) and pkg.get("name") in ZSTD_KEYS:
                    v("zstd-standin", r, f"package {pkg.get('name')} poses as the zstd crate")
                if isinstance(pkg, dict):
                    build = pkg.get("build")
                    script = p.parent / build if isinstance(build, str) else (p.parent / "build.rs" if build is not False else None)
                    if script and script.is_file() and not allowed(rel(root, script)):
                        text = script.read_text(encoding="utf-8", errors="replace")
                        for m in C_COMPILE_RE.finditer(text):
                            line = text.count("\n", 0, m.start()) + 1
                            v("build-script-c", f"{rel(root, script)}:{line}", m.group(0))
            elif name.endswith(".edits.json"):
                try:
                    edits = json.loads(p.read_text(encoding="utf-8")).get("edits", [])
                except (OSError, ValueError, AttributeError):
                    edits = []
                for e in edits if isinstance(edits, list) else []:
                    target = str(e.get("path", ""))
                    for i, span in enumerate(e.get("spans", []) or []):
                        ins = span.get("insert_utf8", "") if isinstance(span, dict) else ""
                        if not isinstance(ins, str) or not ins:
                            continue
                        if target.endswith(".rs"):
                            for line, m in rust_zstd_paths(ins):
                                v("zstd-path", f"{r}:{target}#span{i}:{line}", m)
                        elif target.endswith("Cargo.toml"):
                            for m in EDIT_TOML_ZSTD_RE.finditer(ins):
                                v("zstd-standin", f"{r}:{target}#span{i}", m.group(0).strip())
            if name.lower() == "bitknit.cpp":
                v("bitknit-cpp", r, "C++ BitKnit wrapper file")
            if p.suffix.lower() in SOURCE_EXT:
                try:
                    text = p.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    continue
                if p.suffix == ".rs" and "zstd" in text:
                    for line, m in rust_zstd_paths(text):
                        v("zstd-path", f"{r}:{line}", f"{m} (write structured_zstd::... directly)")
                if "d2r_bitknit_decode" in text:
                    rx = BITKNIT_RS_RE if p.suffix == ".rs" else BITKNIT_C_RE
                    for m in rx.finditer(text):
                        line = text.count("\n", 0, m.start()) + 1
                        v("bitknit-cpp", f"{r}:{line}", m.group(0))
    return out


def report(violations: list[dict], header: str = "== native deps") -> None:
    print(f"{header}: {len(violations)} violation(s)")
    for x in violations:
        print(f" !! {x['rule']}: {x['path']}: {x['detail']}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    # Default: the layout root holding this repository and its siblings.
    ap.add_argument("--worktree", default=str(Path(__file__).resolve().parents[2]))
    ap.add_argument("--json", help="also write the violations as JSON")
    a = ap.parse_args()
    root = Path(a.worktree)
    if not root.is_dir():
        print(f"native_deps_guard: {root} is not a directory")
        return 2
    vs = check(root)
    print(f"{Path(__file__).stem}: checked {root} workspaces {tops(root) or 'NONE'}")
    report(vs)
    if a.json:
        Path(a.json).write_text(json.dumps(vs, indent=2) + "\n", encoding="utf-8")
    return 1 if vs else 0


if __name__ == "__main__":
    sys.exit(main())
