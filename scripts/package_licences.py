"""Generate the `licenses/` folder of a playtest package from the exact built tree (mit-zip-licences).

    python3 -I scripts/package_licences.py collect --worktree <layout root> --out <stage dir>
            [--exe-dir <dir with the built exes>] [--cargo "cargo +1.99.1"] [--metadata-dir DIR] [--save-metadata DIR]
    python -I scripts/package_licences.py verify <stage dir>

`collect` runs where Cargo and the crate sources are (the build runs it next to its target dir and writes
`licence-stage/`; Actions: tools/ci/windows-build.ps1). For each shipped program it reads `cargo metadata --locked
--offline --filter-platform x86_64-pc-windows-msvc` of its workspace with the program's build features and takes the
crates reachable from the program's package over normal dependency edges (build scripts and dev-dependencies are not
linked; procedural macros are listed and marked). Cargo metadata unifies features across the workspace, so a list can
name a crate that the program does not link; it never misses one. It writes, deterministically (sorted, no times):

    licenses/README.txt                      what each file of the package is and under which licence it ships
    licenses/LICENSE.txt                     this project's licence (d2r-client LICENSE; its SPDX id from Cargo.toml)
    licenses/crates/<exe>.txt                the crates of each program: version, licence, repository, source
    licenses/crate-licences.txt              the licence texts of every third-party crate of the programs
    licenses/standard-licences/<id>.txt      standard texts for crates without a licence file (scripts/licence-texts/)
    licenses/notices/<repo>/<path>           notices of the sources this project ports (PORTED) and root notices
    licenses/notices/THIRD-PARTY-SOURCES.txt the ported sources, their licences and notice files
    licenses/MPL-2.0-SOURCE.txt              where the Source Code Form of each MPL-2.0 crate is (MPL-2.0 section 3.2(a))
    licenses/<gpl exe stem>/                 GPL-SOURCE.txt, BUILD.txt and the corresponding-source ZIP of a program
                                             that links GPL crates (only dxbc-shader-translator.exe may)
    licenses/DXC.txt                         the Microsoft DXC compiler and its accompanying licence files
    stage.json                               revisions, programs (exe sha256 with --exe-dir), every file's sha256

`scripts/package_playtest.py` takes the stage (default `<target-dir>/../licence-stage`), checks it against the layout
revisions and the binaries it packages, and replaces the template's whole `licenses/` folder with it plus the three
DXC release licence files (pinned hashes). Fail-closed: a ported-source notice whose crate is linked
but whose file is missing, a crate without a licence file whose licence has no standard text, a GPL crate in a
program other than the translator, or an MPL-2.0 crate from a modified (non-crates.io) source stops the generation.

Standard library only (Python 3.11+, tomllib). Tests: python -I scripts/test_package_licences.py
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import shlex
import subprocess
import sys
import tarfile
import tomllib
import zipfile
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEXTS = HERE / "licence-texts"
SCHEMA = "d2r-licence-stage/1"
TRIPLE = "x86_64-pc-windows-msvc"
OWNER = "https://github.com/5andr0/"
OWN_REPOS = ("d2r-client", "d2r-engine", "d2-proto")
# The public source of dxbc-shader-translator.exe: d2r-client pins a commit of it in
# translator-source.toml and the builds (tools/ci/windows-build.ps1, release_gate.py) build the translator there. Its
# corresponding source is that exact commit (the whole tree) plus the git crates it links.
TRANSLATOR_REPO = "dxbc-shader-translator"
TRANSLATOR_URL = "https://github.com/5andr0/dxbc-shader-translator"
TRANSLATOR_PIN = "translator-source.toml"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
STAGE_JSON = "stage.json"
ZIP_TIME = (1980, 1, 1, 0, 0, 0)
# Top-level folders of a git crate that are not compiled into the program (left out of a corresponding-source ZIP).
GIT_SKIP = ("tests", "benches", "examples", "fuzz")


@dataclass(frozen=True)
class Program:
    exe: str
    workspace: str
    package: str
    features: tuple[str, ...]
    gpl_ok: bool = False


# The shipped programs and how the release build builds them (keep in step with tools/ci/windows-build.ps1).
PROGRAMS = (
    Program("d2r-client.exe", "d2r-client", "d2r-client", ("world",)),
    Program("d2r-realm.exe", "d2r-client", "d2r-realm", ()),
    Program("dxbc-shader-translator.exe", "d2r-engine", "dxbc-shader-translator", (), gpl_ok=True),
)


def translator_pin(client: Path) -> str | None:
    """The dxbc-shader-translator commit d2r-client pins (translator-source.toml), None for older client revisions."""
    f = client / TRANSLATOR_PIN
    if not f.is_file():
        return None
    rev = tomllib.loads(f.read_text(encoding="utf-8")).get("translator", {}).get("rev", "")
    if not re.fullmatch(r"[0-9a-f]{40}", rev):
        raise SystemExit(f"package_licences: {f}: [translator] rev must be a full commit id, got {rev!r}")
    return rev


def programs_for(tree: "Tree") -> tuple[Program, ...]:
    """PROGRAMS with the translator built in the public repository when d2r-client pins one (older client revisions
    built it in the engine workspace)."""
    if translator_pin(tree.root / "d2r-client") is None:
        return PROGRAMS
    return tuple(Program(p.exe, TRANSLATOR_REPO, p.package, p.features, p.gpl_ok) if p.exe == "dxbc-shader-translator.exe"
                 else p for p in PROGRAMS)


@dataclass(frozen=True)
class Ported:
    project: str
    licence: str
    crate: str          # the notice is required when this crate is linked into a program
    repo: str | None    # the notice file's repository (None: standard text or attribution only)
    path: str | None    # the notice file in that repository
    url: str
    used: str
    attribution: str = ""
    standard: str | None = None  # standard text id when the notice has no file of its own


# Include the required notices for sources this project ports or adapts.
PORTED = (
    Ported("D2MOO", "MIT", "d2r-client", "d2r-client", "NOTICE.md", "https://github.com/ThePhrozenKeep/D2MOO",
           "classic-game routines and tables (d2r-client, d2r-engine map generation and game rules, d2-proto)"),
    Ported("Redivivus", "MIT", "d2r-client", "d2r-client", "NOTICE.md", "https://github.com/jaenster/redivivus",
           "classic client and server behaviour (1.14d)"),
    Ported("pybg3 BitKnit2", "MIT", "d2r-assets", "d2r-engine", "crates/d2r-assets/codec/PYBG3-LICENSE",
           "https://github.com/eiz/pybg3", "BitKnit2 decoder of d2r-assets (Rust port of rans.h)"),
    Ported("bcdec", "MIT", "d2r-assets", "d2r-engine", "crates/d2r-assets/codec/BCDEC-LICENSE",
           "https://github.com/iOrange/bcdec", "BC texture decoding of d2r-assets"),
    Ported("LSLib", "MIT", "d2r-animation", "d2r-engine", "crates/d2r-animation/LICENSE.lslib",
           "https://github.com/Norbyte/lslib", "GR2 model, skeleton and animation readers of d2r-animation"),
    Ported("WhiteoutFlakes / CornFlakes", "BSD-3-Clause", "d2r-particles", "d2r-engine",
           "crates/d2r-particles/src/LICENSE.whiteout", "https://github.com/FernandoS27/WhiteoutFlakes",
           "particle containers, declarations and VM schemas of d2r-particles"),
    Ported("WhiteoutFlakes AI-Derived Works Notice", "BSD-3-Clause (notice)", "d2r-particles", "d2r-engine",
           "crates/d2r-particles/src/LICENSE-AI.whiteout.md", "https://github.com/FernandoS27/WhiteoutFlakes",
           "extends the BSD-3-Clause notice duty to AI-derived code"),
    Ported("ruzstd (in structured-zstd)", "MIT", "structured-zstd", "d2r-engine", "STRUCTURED-ZSTD-NOTICE",
           "https://github.com/KillingSpark/zstd-rs", "Zstandard decoder and encoder of the structured-zstd crate"),
    Ported("blast.c (zlib contrib/blast)", "Zlib", "d2-mpq", None, None,
           "https://github.com/madler/zlib/tree/develop/contrib/blast",
           "PKWARE DCL explode algorithm of d2-mpq (a port of the algorithm description)", attribution="Mark Adler"),
)

# Root files of our repositories that are notices (NOTICE.md, RUSTY_ALLOC-LICENSE, STRUCTURED-ZSTD-NOTICE, ...).
ROOT_NOTICE_RE = re.compile(r"^(?:NOTICE(?:\..*)?|.+-(?:LICENSE|LICENCE|NOTICE)(?:\..*)?)$")
# Licence files of a crate (LICENSE, LICENSE-MIT, LICENCE.md, COPYING, UNLICENSE, MIT-LICENSE, NOTICE, ...).
CODE_SUFFIXES = {".rs", ".toml", ".json", ".yml", ".yaml", ".sh", ".py", ".lock"}
LICENCE_RE = re.compile(r"^(?:licen[cs]e|copying|copyright|notice|unlicense)(?:[-_.].*)?$|^.+[-_.](?:licen[cs]e|notice)(?:\.(?:txt|md))?$", re.I)

# Standard texts by SPDX id without the -only/-or-later suffix.
STANDARD = {"MIT": "MIT.txt", "Apache-2.0": "Apache-2.0.txt", "MPL-2.0": "MPL-2.0.txt", "GPL-3.0": "GPL-3.0.txt",
            "LGPL-2.1": "LGPL-2.1.txt"}

# Microsoft dxc_2026_11_26.zip, bin/x64/dxcompiler.dll and the three archive-root licence files.
DXC_RELEASE = "https://github.com/microsoft/DirectXShaderCompiler/releases/tag/v1.10.2611"
DXC_FILES = {
    "dxcompiler.dll": "518cca724267f5d89e1ab5610b70cdcb29311ed65bb9f20ce956f451e7245238",
}
DXC_NOTICES = {
    "LICENSE-LLVM.txt": "729615317e28dd03907e46f0fc3b5e88f7853cee61d1a1471d2749335516b46f",
    "LICENSE-MIT.txt": "903df5512f7d02609fed0c780a9b704f5a3eeb6e4d84ebe42a29845c81899a3c",
    "LICENSE-MS.txt": "734f72f239fe7b07b4c7203f294c1a7ce27095687278bab7e56d630d7c672963",
}
DXC_DIR = "licenses/DXC"


def sha(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def text(p: Path) -> str:
    return p.read_bytes().decode("utf-8", "replace").replace("\r\n", "\n")


# ---------------------------------------------------------------------------------------------------------------------
# SPDX expressions
# ---------------------------------------------------------------------------------------------------------------------

def spdx_parse(expr: str):
    """('or'|'and', [..]) or ('id', id, exception). `A/B` (old Cargo syntax) is `A OR B`."""
    toks = re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))
    pos = 0

    def peek():
        return toks[pos] if pos < len(toks) else None

    def atom():
        nonlocal pos
        t = peek()
        if t is None:
            raise ValueError(f"bad SPDX expression {expr!r}")
        pos += 1
        if t == "(":
            e = disj()
            if peek() != ")":
                raise ValueError(f"bad SPDX expression {expr!r}")
            pos += 1
            return e
        exc = None
        if (peek() or "").upper() == "WITH":
            pos += 1
            exc = peek()
            pos += 1
        return ("id", t, exc)

    def conj():
        nonlocal pos
        items = [atom()]
        while (peek() or "").upper() == "AND":
            pos += 1
            items.append(atom())
        return items[0] if len(items) == 1 else ("and", items)

    def disj():
        nonlocal pos
        items = [conj()]
        while (peek() or "").upper() == "OR":
            pos += 1
            items.append(conj())
        return items[0] if len(items) == 1 else ("or", items)

    tree = disj()
    if pos != len(toks):
        raise ValueError(f"bad SPDX expression {expr!r}")
    return tree


def spdx_ids(tree) -> list[str]:
    if tree[0] == "id":
        return [tree[1]] + ([tree[2]] if tree[2] else [])
    return [i for t in tree[1] for i in spdx_ids(t)]


def base_id(i: str) -> str:
    return re.sub(r"(-only|-or-later|\+)$", "", i)


def standard_texts(tree, available=STANDARD) -> list[str] | None:
    """Standard text ids that cover the expression: every alternative of an OR that has texts, all terms of an AND;
    None when the expression cannot be covered."""
    if tree[0] == "id":
        if tree[2] and base_id(tree[2]) not in available:
            return None
        b = base_id(tree[1])
        return [b] + ([base_id(tree[2])] if tree[2] else []) if b in available else None
    parts = [standard_texts(t, available) for t in tree[1]]
    if tree[0] == "and":
        return None if any(p is None for p in parts) else sorted({i for p in parts for i in p})
    ok = [p for p in parts if p is not None]
    return sorted({i for p in ok for i in p}) if ok else None


def is_copyleft(i: str, families=("GPL", "AGPL", "LGPL")) -> bool:
    return any(base_id(i) == f or base_id(i).startswith(f + "-") for f in families)


# ---------------------------------------------------------------------------------------------------------------------
# Metadata
# ---------------------------------------------------------------------------------------------------------------------

def run_metadata(cargo: list[str], ws: Path, features: tuple[str, ...]) -> dict:
    cmd = [*cargo, "metadata", "--locked", "--offline", "--format-version", "1", "--filter-platform", TRIPLE]
    if features:
        cmd += ["--features", ",".join(features)]
    r = subprocess.run(cmd, cwd=ws, capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(f"package_licences: {' '.join(cmd)} in {ws} failed ({r.returncode}):\n{r.stderr.strip()}")
    return json.loads(r.stdout)


def metadata_key(prog: Program) -> str:
    return f"{prog.workspace}--{prog.package}"


def closure(meta: dict, package: str, kinds=(None,)) -> list[dict]:
    pk = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [i for i in meta["workspace_members"] if pk[i]["name"] == package]
    if not roots:
        raise SystemExit(f"package_licences: {package} is not a member of {meta.get('workspace_root')}")
    seen, todo = set(), list(roots)
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            if any(k.get("kind") in kinds for k in d.get("dep_kinds") or [{"kind": None}]):
                todo.append(d["pkg"])
    return sorted((pk[i] for i in seen), key=lambda p: (p["name"], p["version"], p["id"]))


def git_rev(source: str | None) -> str | None:
    m = re.search(r"#([0-9a-f]{40})$", source or "")
    return m.group(1) if m else None


def git_repo_url(source: str) -> str:
    return re.sub(r"[?#].*$", "", source.removeprefix("git+")).removesuffix(".git")


class Tree:
    """The layout being described: our repositories under `root`, their revisions, clarify rules and lock files."""

    def __init__(self, root: Path):
        self.root = root.resolve()
        self.repos = {r: self.root / r for r in OWN_REPOS + (TRANSLATOR_REPO,) if (self.root / r).is_dir()}

    def repo_of(self, p: Path) -> tuple[str, Path] | None:
        p = p.resolve()
        for name, d in self.repos.items():
            if p == d.resolve() or d.resolve() in p.parents:
                return name, d
        return None

    def kind(self, pkg: dict) -> str:
        """own | third-party (registry, git, vendored path)."""
        src = pkg.get("source")
        if src is None:
            hit = self.repo_of(Path(pkg["manifest_path"]))
            rel = Path(pkg["manifest_path"]).resolve().relative_to(hit[1].resolve()).parts if hit else ()
            return "own" if hit and not (rel and rel[0] in (".native-deps", ".patched")) else "third-party"
        if src.startswith("git+") and any(git_repo_url(src) == OWNER + r for r in OWN_REPOS):
            return "own"
        # The project's standalone VM is fetched by Cargo. Keep the exact source
        # and its declared licence status in the inventory, even without a sibling checkout.
        vm = OWNER + "bnet-crypt-vm"
        rev = git_rev(src)
        if (pkg["name"] == "bnet-crypt-vm" and pkg.get("repository") == vm and rev
                and src == f"git+{vm}?rev={rev}#{rev}"):
            return "own"
        return "third-party"

    def source_label(self, pkg: dict) -> str:
        src = pkg.get("source")
        if src == REGISTRY:
            return "crates.io"
        if src and src.startswith("git+"):
            return f"git {git_repo_url(src)} {git_rev(src) or '?'}"
        hit = self.repo_of(Path(pkg["manifest_path"]))
        if hit:
            rel = Path(pkg["manifest_path"]).resolve().parent.relative_to(hit[1].resolve()).as_posix()
            return f"{hit[0]} {rel}"
        return "path " + Path(pkg["manifest_path"]).parent.name

    def rev(self, repo: str) -> str:
        return git(self.repos[repo], "rev-parse", "HEAD")

    def dirty(self, repo: str) -> bool:
        return bool(git(self.repos[repo], "status", "--porcelain", "--untracked-files=no"))


def git(d: Path, *args: str) -> str:
    r = subprocess.run(["git", "-C", str(d), *args], capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(f"package_licences: git {' '.join(args)} in {d} failed: {r.stderr.strip()}")
    return r.stdout.strip()


def clarify_rules(ws: Path) -> dict[str, str]:
    """`[[licenses.clarify]]` of the workspace's deny.toml: crate name -> SPDX expression."""
    p = ws / "deny.toml"
    if not p.is_file():
        return {}
    doc = tomllib.loads(text(p))
    return {c["crate"].split("@")[0]: c["expression"] for c in doc.get("licenses", {}).get("clarify", [])
            if c.get("crate") and c.get("expression")}


def lock_checksums(ws: Path) -> dict[tuple[str, str], str]:
    p = ws / "Cargo.lock"
    if not p.is_file():
        return {}
    return {(e["name"], e["version"]): e["checksum"] for e in tomllib.loads(text(p)).get("package", []) if e.get("checksum")}


def licence_of(pkg: dict, clarify: dict[str, str]) -> tuple[str, bool]:
    if pkg["name"] in clarify:
        return clarify[pkg["name"]], True
    return (pkg.get("license") or "").strip(), False


def is_proc_macro(pkg: dict) -> bool:
    return any("proc-macro" in t.get("kind", []) for t in pkg.get("targets", []))


def is_licence_name(name: str) -> bool:
    return bool(LICENCE_RE.match(name)) and Path(name).suffix.lower() not in CODE_SUFFIXES


def licence_files(pkg: dict, tree: Tree) -> list[Path]:
    """The crate's own licence files: `license-file`, licence-named files of the package dir and its LICENSES/;
    else, for a git or vendored crate, those of the nearest parent up to the checkout or vendored root."""
    pdir = Path(pkg["manifest_path"]).parent
    found: dict[str, Path] = {}
    if pkg.get("license_file"):
        f = (pdir / pkg["license_file"]).resolve()
        if f.is_file():
            found[f.as_posix()] = f

    def scan(d: Path):
        for f in sorted(d.iterdir()) if d.is_dir() else []:
            if f.is_file() and is_licence_name(f.name):
                found.setdefault(f.resolve().as_posix(), f.resolve())
        lic = d / "LICENSES"
        for f in sorted(lic.iterdir()) if lic.is_dir() else []:
            if f.is_file():
                found.setdefault(f.resolve().as_posix(), f.resolve())

    scan(pdir)
    if not found and pkg.get("source") != REGISTRY:
        stop = vendored_root(pkg, tree)
        d = pdir
        while not found and stop is not None and d != stop and stop in d.parents:
            d = d.parent
            scan(d)
    return sorted(found.values(), key=lambda f: (f.parent.as_posix(), f.name.lower()))


def vendored_root(pkg: dict, tree: Tree) -> Path | None:
    pdir = Path(pkg["manifest_path"]).parent.resolve()
    if (pkg.get("source") or "").startswith("git+"):
        for d in [pdir, *pdir.parents]:
            if (d / ".cargo-ok").exists() or (d / ".git").exists():
                return d
        return None
    hit = tree.repo_of(pdir)
    if hit:
        rel = pdir.relative_to(hit[1].resolve()).parts
        if len(rel) >= 2 and rel[0] in (".native-deps", ".patched"):
            return hit[1].resolve() / rel[0] / rel[1]
    return None


def checkout_root(pkg: dict) -> Path:
    pdir = Path(pkg["manifest_path"]).parent.resolve()
    for d in [pdir, *pdir.parents]:
        if (d / ".cargo-ok").exists() or (d / ".git").exists():
            return d
    return pdir


# ---------------------------------------------------------------------------------------------------------------------
# Generation
# ---------------------------------------------------------------------------------------------------------------------

class Stage:
    def __init__(self):
        self.files: dict[str, bytes] = {}

    def add(self, path: str, data: bytes | str):
        if isinstance(data, str):
            data = data.encode("utf-8")
        if path in self.files and self.files[path] != data:
            raise SystemExit(f"package_licences: two different files for {path}")
        self.files[path] = data


def deterministic_zip(entries: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name, ZIP_TIME)
            info.external_attr = 0o644 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, entries[name], compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    return buf.getvalue()


def walk_files(d: Path, skip_top: tuple[str, ...] = ()) -> list[Path]:
    out = []
    for dirpath, dirnames, filenames in os.walk(d):
        top = Path(dirpath) == d
        dirnames[:] = sorted(n for n in dirnames if n not in (".git", "target") and not (top and n in skip_top))
        out += [Path(dirpath) / f for f in sorted(filenames) if f not in (".cargo-ok", ".cargo_vcs_info.json")]
    return out


def trimmed_workspace_manifest(manifest: str, present: set[str]) -> str:
    """The workspace Cargo.toml with the `members` / `default-members` entries that are not in the archive removed."""
    out, in_list = [], False
    for line in manifest.splitlines(keepends=True):
        s = line.strip()
        if re.match(r"^(default-)?members\s*=\s*\[", s):
            in_list = "]" not in s
            out.append(line)
            continue
        if in_list:
            m = re.match(r'^\s*"([^"]+)"', line)
            if m and m.group(1).rstrip("/") not in present:
                continue
            if s.startswith("]"):
                in_list = False
        out.append(line)
    return "".join(out)


def translator_tree(ws: Path, rev: str) -> dict[str, bytes]:
    """Read the pinned checkout's committed files without filters from the work tree or a network fetch."""
    result = subprocess.run(["git", "--no-replace-objects", "-C", str(ws), "-c", "core.autocrlf=false",
                             "-c", "core.eol=lf", "archive", "--format=tar", "HEAD"],
                            env=dict(os.environ, GIT_NO_LAZY_FETCH="1", GIT_ALLOW_PROTOCOL=""), capture_output=True)
    if result.returncode:
        raise ValueError("Cannot archive translator checkout")
    # Git records the commit ID in the global pax header. Check the same snapshot we read.
    with tarfile.open(fileobj=io.BytesIO(result.stdout), mode="r:") as tf:
        if tf.pax_headers.get("comment") != rev:
            raise ValueError("Translator checkout differs from pin")
        entries = {}
        for member in tf:
            if member.isdir():
                continue
            if not member.isfile():
                raise ValueError("Unexpected translator tree entry")
            entries[f"{TRANSLATOR_REPO}/{member.name}"] = tf.extractfile(member).read()
        return entries


def gpl_source(prog: Program, meta: dict, tree: Tree, checks: dict) -> tuple[bytes, list[str], list[str], list[str]]:
    """The corresponding source ZIP of a GPL program: its workspace's path crates (all dependency kinds, so the trimmed
    workspace loads), the workspace root files and the source of every git crate it links. Returns the ZIP bytes and
    the description lines of its parts (workspace, git crates, crates.io crates)."""
    ws = tree.repos[prog.workspace]
    entries: dict[str, bytes] = {}
    present: set[str] = set()
    path_pkgs = [p for p in closure(meta, prog.package, (None, "build", "dev")) if p.get("source") is None]
    public = prog.workspace == TRANSLATOR_REPO
    for p in path_pkgs if public else ():
        pdir = Path(p["manifest_path"]).parent.resolve()
        hit = tree.repo_of(pdir)
        if not hit or hit[0] != prog.workspace:
            raise SystemExit(f"package_licences: {p['name']} ({pdir}) is outside {prog.workspace}")
        present.add(pdir.relative_to(ws.resolve()).as_posix())
    if public:
        try:
            entries = translator_tree(ws, tree.rev(prog.workspace))
        except (ValueError, tarfile.TarError) as e:
            raise SystemExit(f"package_licences: {e}") from None
    for p in () if public else path_pkgs:
        pdir = Path(p["manifest_path"]).parent.resolve()
        hit = tree.repo_of(pdir)
        if not hit or hit[0] != prog.workspace:
            raise SystemExit(f"package_licences: {p['name']} ({pdir}) is outside {prog.workspace}")
        rel = pdir.relative_to(ws.resolve()).as_posix()
        present.add(rel)
        tracked = git(ws, "ls-files", "-z", "--", rel).split("\0")
        files = [ws / f for f in tracked if f] if tracked != [""] else walk_files(pdir)
        for f in files:
            if f.is_file():
                entries[f"{prog.workspace}/{f.relative_to(ws).as_posix()}"] = f.read_bytes()
    root_files = [] if public else [f for f in git(ws, "ls-files", "-z", "--", "Cargo.toml", "Cargo.lock",
                                                   "rust-toolchain.toml", "rust-toolchain", "LICENSE",
                                                   ".cargo/config.toml").split("\0") if f]
    for f in root_files:
        data = (ws / f).read_bytes()
        if f == "Cargo.toml":
            data = trimmed_workspace_manifest(data.decode("utf-8"), present).encode("utf-8")
        entries[f"{prog.workspace}/{f}"] = data
    git_parts, reg_parts = [], []
    for p in closure(meta, prog.package):
        src = p.get("source") or ""
        if src.startswith("git+"):
            root, rev = checkout_root(p), git_rev(src) or "unknown"
            base = f"git/{git_repo_url(src).rsplit('/', 1)[-1]}-{rev[:12]}"
            pdir = Path(p["manifest_path"]).parent.resolve()
            for f in walk_files(pdir, GIT_SKIP):
                entries[f"{base}/{f.relative_to(root).as_posix()}"] = f.read_bytes()
            for f in sorted(root.iterdir()):
                if f.is_file() and is_licence_name(f.name):
                    entries[f"{base}/{f.name}"] = f.read_bytes()
            rel = pdir.relative_to(root).as_posix()
            git_parts.append(f"{p['name']} {p['version']}: {git_repo_url(src)} commit {rev} ({base}"
                             f"{'' if rel == '.' else '/' + rel})")
        elif src == REGISTRY:
            ck = checks.get((p["name"], p["version"]), "checksum not in Cargo.lock")
            reg_parts.append(f"{p['name']} {p['version']} sha256 {ck}")
    if public:
        ws_part = [f"{prog.workspace} {tree.rev(prog.workspace)}: the complete tree of {TRANSLATOR_URL} at commit "
                   f"{tree.rev(prog.workspace)} (crates {', '.join(sorted(present))})"]
    else:
        ws_part = [f"{prog.workspace} {tree.rev(prog.workspace)}: " + ", ".join(sorted(present))]
    return deterministic_zip(entries), ws_part, git_parts, reg_parts


def ported_index(linked: set[str]) -> str:
    rows = []
    for n in PORTED:
        if n.crate not in linked:
            continue
        if n.path:
            where = f"notices/{n.repo}/{n.path}"
        elif n.standard:
            where = f"standard-licences/{STANDARD[n.standard]}"
        else:
            where = "(attribution only; the licence asks for no notice in binary distributions)"
        rows.append(f"{n.project}\n  licence: {n.licence}{'; ' + n.attribution if n.attribution else ''}\n"
                    f"  source: {n.url}\n  used for: {n.used}\n  notice: {where}\n")
    return ("Sources this project ports or adapts (source comments cite them), their licences and notices.\n"
            "The notices/<repository>/ files are copied from this project's repositories at the revisions in\n"
            "README.txt.\n\n" + "\n".join(rows))


def gpl_declaration(exe: str) -> str:
    return (f"{exe} is distributed under the GNU Affero General Public License, version 3 or (at your option)\n"
            "any later version (../LICENSE.txt), combined under Section 13 of both licences with these\n"
            "third-party GPL-3.0-or-later crates (../standard-licences/GPL-3.0.txt):\n")


def source_statement(rev: str, zname: str, digest: str, public: bool) -> str:
    repository = (f"Source repository: {TRANSLATOR_URL}, commit {rev} (public; {zname} holds\n"
                  "that commit's complete tree).\n" if public else "")
    return repository + f"Corresponding Source: {zname} (SHA-256 {digest}), with\n"


def public_build(prog: Program, rev: str, zname: str) -> str:
    return (f"Build {prog.exe} on Windows x64 with the MSVC build tools, Git and the Rust toolchain named in\n"
            f"rust-toolchain.toml, from the public repository or from {zname} (the same tree):\n\n"
            f"    git clone {TRANSLATOR_URL}\n    cd {TRANSLATOR_REPO}\n    git checkout {rev}\n"
            f"or  (unpack {zname})\n    cd {TRANSLATOR_REPO}\n\n"
            f"    cargo build --locked --release --target {TRIPLE} -p {prog.package} --bin {prog.package}\n\n"
            "Cargo fetches the git crates from the URLs and commits pinned in Cargo.lock (their sources are also\n"
            "under git/ in the archive) and the crates.io crates at the locked versions and checksums. The git\n"
            "crates' tests, benches, examples and fuzz targets are not part of the program and are left out of\n"
            "git/.\n")


def generate(tree: Tree, metas: dict[str, dict], exe_dir: Path | None = None) -> tuple[dict, dict[str, bytes]]:
    st = Stage()
    progs = programs_for(tree)
    problems = []
    tpin = translator_pin(tree.root / "d2r-client")
    if tpin is not None:
        # The shipped translator must be the public commit the client pins, from a clean checkout of it.
        if TRANSLATOR_REPO not in tree.repos:
            raise SystemExit(f"package_licences: d2r-client pins {TRANSLATOR_REPO} {tpin[:12]} ({TRANSLATOR_PIN}) but "
                             f"{tree.root / TRANSLATOR_REPO} is missing")
        if tree.rev(TRANSLATOR_REPO) != tpin:
            problems.append(f"{TRANSLATOR_REPO} HEAD {tree.rev(TRANSLATOR_REPO)[:12]} is not the pinned {tpin[:12]} "
                            f"({TRANSLATOR_PIN})")
        if tree.dirty(TRANSLATOR_REPO):
            problems.append(f"{TRANSLATOR_REPO} has tracked changes: the corresponding source would not be the commit")
    revisions = {r: tree.rev(r) for r in tree.repos if r != TRANSLATOR_REPO or tpin is not None}
    dirty = sorted(r for r in revisions if tree.dirty(r))
    clarify = {ws: clarify_rules(tree.repos[ws]) for ws in {p.workspace for p in progs}}
    checks = {ws: lock_checksums(tree.repos[ws]) for ws in {p.workspace for p in progs}}
    programs, crates_all = {}, {}
    per_prog: dict[str, list[dict]] = {}
    forks: dict[str, str] = {}
    for prog in progs:
        meta = metas[metadata_key(prog)]
        pkgs = closure(meta, prog.package)
        per_prog[prog.exe] = pkgs
        rows = []
        for p in pkgs:
            lic, clarified = licence_of(p, clarify[prog.workspace])
            kind = tree.kind(p)
            src = p.get("source") or ""
            if src.startswith("git+") and kind == "third-party" and git_repo_url(src).startswith(OWNER):
                forks["fork/" + git_repo_url(src).rsplit("/", 1)[-1]] = git_rev(src) or "?"
            try:
                tree_ = spdx_parse(lic) if lic else None
            except ValueError as e:
                problems.append(str(e))
                tree_ = None
            ids = spdx_ids(tree_) if tree_ else []
            gpl = any(is_copyleft(i, ("GPL", "AGPL") if kind == "third-party" else ("GPL",)) for i in ids)
            if gpl and not prog.gpl_ok:
                problems.append(f"{prog.exe} links {p['name']} {p['version']} ({lic}); only the GPL programs may")
            rows.append({"name": p["name"], "version": p["version"], "licence": lic or "(none declared)",
                         "clarified": clarified, "kind": kind, "source": tree.source_label(p),
                         "repository": p.get("repository") or "-", "proc_macro": is_proc_macro(p)})
            crates_all.setdefault((p["name"], p["version"], p["id"]), (p, lic, kind, prog.workspace))
        programs[prog.exe] = {"workspace": prog.workspace, "package": prog.package, "features": list(prog.features),
                              "crates": len(rows)}
        if exe_dir is not None and (exe_dir / prog.exe).is_file():
            programs[prog.exe]["sha256"] = sha((exe_dir / prog.exe).read_bytes())
        st.add(f"licenses/crates/{prog.exe}.txt", crate_list(prog, rows, metas[metadata_key(prog)]))

    # Licence texts of every third-party crate; standard texts of any non-AGPL licence an own crate declares.
    standard_used: set[str] = set()
    blocks = []
    for (name, version, _id), (p, lic, kind, ws) in sorted(crates_all.items()):
        if kind == "own":
            foreign = [i for i in (spdx_ids(spdx_parse(lic)) if lic else []) if base_id(i) not in ("AGPL-3.0",)]
            for i in foreign:
                if base_id(i) not in STANDARD:
                    problems.append(f"own crate {name} names {i} without a standard text in {TEXTS}")
                else:
                    standard_used.add(base_id(i))
            continue
        files = licence_files(p, tree)
        head = f"===== {name} {version}"
        if files:
            pdir = Path(p["manifest_path"]).parent.resolve()
            for f in files:
                try:
                    shown = f.relative_to(pdir).as_posix()
                except ValueError:
                    shown = "../" * len(pdir.relative_to(f.parent).parts) + f.name
                blocks.append(f"{head} : {shown} =====\n{text(f).rstrip()}\n")
            continue
        need = standard_texts(spdx_parse(lic)) if lic else None
        if need is None:
            problems.append(f"{name} {version} ships no licence file and its licence {lic or '(none)'} has no standard "
                            f"text in {TEXTS}")
            continue
        standard_used.update(need)
        authors = ", ".join(p.get("authors") or []) or "-"
        blocks.append(f"{head} : standard licence text, the crate ships no licence file =====\n"
                      f"Declared licence (Cargo.toml): {lic}\n"
                      f"Standard text: {', '.join('standard-licences/' + STANDARD[i] for i in need)}\n"
                      f"Authors (Cargo.toml): {authors}\nRepository: {p.get('repository') or '-'}\n")
    st.add("licenses/crate-licences.txt",
           "Licence texts of the third-party Rust crates linked into the programs of this package (crates/<exe>.txt\n"
           "lists them per program). Each crate is used under its own licence; for a crate under a choice of\n"
           "licences (\"MIT OR Apache-2.0\") every text it ships is reproduced.\n\n" + "\n".join(blocks))

    # Ported-source notices and root notices of our repositories.
    linked = {p["name"] for pkgs in per_prog.values() for p in pkgs}
    for n in PORTED:
        if n.crate not in linked:
            continue
        if n.path:
            src = tree.repos.get(n.repo, Path("/nonexistent")) / n.path
            if not src.is_file():
                problems.append(f"notice of {n.project} ({n.repo}/{n.path}) is missing although {n.crate} is linked")
                continue
            dest = f"licenses/notices/{n.repo}/{n.path}"
            st.add(dest, text(src))
        elif n.standard:
            standard_used.add(n.standard)
    for repo, d in sorted(tree.repos.items()):
        if not any(tree.repo_of(Path(p["manifest_path"])) and tree.repo_of(Path(p["manifest_path"]))[0] == repo
                   for pkgs in per_prog.values() for p in pkgs):
            continue
        for f in sorted(d.iterdir()):
            if f.is_file() and ROOT_NOTICE_RE.match(f.name) and git(d, "ls-files", "--", f.name):
                st.add(f"licenses/notices/{repo}/{f.name}", text(f))
    st.add("licenses/notices/THIRD-PARTY-SOURCES.txt", ported_index(linked))

    # MPL-2.0 crates: unmodified crates.io sources and where their Source Code Form is.
    mpl = [(p, lic) for (_n, _v, _i), (p, lic, kind, ws) in sorted(crates_all.items())
           if kind == "third-party" and lic and any(base_id(i) == "MPL-2.0" for i in spdx_ids(spdx_parse(lic)))]
    if mpl:
        standard_used.add("MPL-2.0")
        lines = []
        for p, lic in mpl:
            if p.get("source") != REGISTRY:
                problems.append(f"MPL-2.0 crate {p['name']} {p['version']} is not the unmodified crates.io source "
                                f"({p.get('source') or 'path'}); maintainer review needed")
                continue
            ws = next(w for pr in progs if p in per_prog[pr.exe] for w in [pr.workspace])
            ck = checks[ws].get((p["name"], p["version"]), "?")
            lines.append(f"{p['name']} {p['version']} ({lic})\n"
                         f"  https://crates.io/crates/{p['name']}/{p['version']}\n"
                         f"  archive https://crates.io/api/v1/crates/{p['name']}/{p['version']}/download sha256 {ck}\n"
                         f"  repository {p.get('repository') or '-'}\n")
        users = sorted({pr.exe for pr in progs for p, _l in mpl if p in per_prog[pr.exe]})
        st.add("licenses/MPL-2.0-SOURCE.txt",
               f"{', '.join(users)} statically link{'s' if len(users) == 1 else ''} the crates below, which are Covered\n"
               "Software under the Mozilla Public License, version 2.0 (standard-licences/MPL-2.0.txt). They are\n"
               "used unmodified, exactly as published on crates.io (the archive checksums are those of the\n"
               "build's Cargo.lock). As MPL-2.0 section 3.2(a) requires, their Source Code Form is available from\n"
               "these locations at no charge. The rest of each program is a Larger Work (MPL-2.0 section 3.3) under\n"
               "its own licence (README.txt); the MPL-2.0 applies only to the files of these crates.\n\n"
               + "\n".join(lines))

    # GPL programs: notice, build instructions and corresponding source.
    gpl_notes = []
    for prog in progs:
        pkgs = per_prog[prog.exe]
        gpl = [p for p in pkgs if tree.kind(p) == "third-party" and p.get("license")
               and any(is_copyleft(i, ("GPL",)) and not is_copyleft(i, ("LGPL",)) for i in spdx_ids(spdx_parse(p["license"])))]
        own_gpl = [p for p in pkgs if tree.kind(p) == "own" and "GPL-3.0" in (p.get("license") or "")
                   and "AGPL" not in (p.get("license") or "")]
        if not gpl or not prog.gpl_ok:
            continue
        standard_used.add("GPL-3.0")
        stem = prog.exe.removesuffix(".exe")
        zbytes, ws_part, git_part, reg_part = gpl_source(prog, metas[metadata_key(prog)], tree, checks[prog.workspace])
        zname = f"{stem}-source.zip"
        st.add(f"licenses/{stem}/{zname}", zbytes)
        exe_sha = programs[prog.exe].get("sha256", "not recorded (generated without --exe-dir)")
        own = [p for p in pkgs if tree.kind(p) == "own"]
        public = prog.workspace == TRANSLATOR_REPO
        rev = tree.rev(prog.workspace)
        own_text = (f"Its own crates are published in {TRANSLATOR_URL} under the licences their Cargo.toml names\n"
                    "(the repository's LICENSE files and NOTICES.md):\n" if public else
                    "This project's own crates in it are licensed under the project licence (../LICENSE.txt):\n")
        st.add(f"licenses/{stem}/GPL-SOURCE.txt",
               gpl_declaration(prog.exe)
               + "".join(f"  {p['name']} {p['version']} ({p['license']}), {p.get('repository') or '-'}, "
                         f"{tree.source_label(p)}\n" for p in gpl + own_gpl)
               + own_text
               + "".join(f"  {p['name']} {p['version']} ({p.get('license') or '-'})\n" for p in own if p not in own_gpl)
               + "Section 13 of the GPLv3 and of the AGPLv3 permits this combination. "
               + "The program's other crates keep\n"
               f"their own licences (../crates/{prog.exe}.txt, ../crate-licences.txt).\n\n"
               + source_statement(rev, zname, sha(zbytes), public)
               + "".join(f"  workspace {w}\n" for w in ws_part)
               + "".join(f"  git crate {g}\n" for g in git_part)
               + f"  and the unmodified crates.io crates at the versions and checksums of {prog.workspace}/Cargo.lock:\n"
               + "".join(f"    {r}\n" for r in reg_part)
               + f"\nExecutable SHA-256 {exe_sha}\nBuild instructions: BUILD.txt\n")
        if public:
            st.add(f"licenses/{stem}/BUILD.txt", public_build(prog, rev, zname))
            gpl_notes.append(prog.exe)
            continue
        st.add(f"licenses/{stem}/BUILD.txt",
               f"Build {prog.exe} from {zname} on Windows x64 with the MSVC build tools, Git and the Rust toolchain named\n"
               f"in {prog.workspace}/rust-toolchain.toml:\n\n"
               f"    (unpack {zname})\n    cd {prog.workspace}\n"
               f"    cargo build --release --target {TRIPLE} -p {prog.package} --bin {prog.package}"
               + "".join(f" --features {f}" for f in prog.features) + "\n\n"
               f"{prog.workspace}/Cargo.toml lists only the workspace members contained in the archive (the other members are\n"
               "other programs of the workspace). Build without --locked: Cargo then drops the Cargo.lock entries of\n"
               "the removed members and keeps every other pinned version. Cargo fetches the git crates from the URLs\n"
               "and commits pinned in Cargo.lock (their sources are also under git/) and the crates.io crates at the\n"
               "locked versions and checksums. The git crates' tests, benches, examples and fuzz targets are not part of\n"
               "the program and are left out of git/.\n")
        gpl_notes.append(prog.exe)

    # Standard texts, project licence, DXC note, README.
    for i in sorted(standard_used):
        st.add(f"licenses/standard-licences/{STANDARD[i]}", text(TEXTS / STANDARD[i]))
    client_ws = tree.repos["d2r-client"]
    project_spdx = next((p.get("license") for p in per_prog["d2r-client.exe"] if p["name"] == "d2r-client"), "?")
    st.add("licenses/LICENSE.txt", text(client_ws / "LICENSE"))
    st.add("licenses/DXC.txt", dxc_note())
    st.add("licenses/README.txt", readme(revisions, forks, project_spdx, gpl_notes, bool(mpl)))
    if problems:
        raise SystemExit("package_licences: refused:\n  " + "\n  ".join(problems))
    manifest = {
        "schema": SCHEMA,
        "revisions": revisions | dict(sorted(forks.items())),
        "dirty": dirty,
        "programs": programs,
        "files": {k: sha(v) for k, v in sorted(st.files.items())},
    }
    return manifest, st.files


def crate_list(prog: Program, rows: list[dict], meta: dict) -> str:
    feats = f" --features {','.join(prog.features)}" if prog.features else ""
    head = (f"Rust crates of {prog.exe}: the crates reachable from package {prog.package} over normal dependency edges in\n"
            f"`cargo metadata --locked --filter-platform {TRIPLE}{feats}` of the {prog.workspace} workspace (Cargo unifies\n"
            "features across the workspace, so the list can name a crate the program does not link; it misses none).\n"
            "Columns: name version | licence (Cargo.toml; \"clarified\" = deny.toml [[licenses.clarify]]) | repository |\n"
            "where the source of this build comes from. \"own\" crates are this project's code (../LICENSE.txt and\n"
            "README.txt); every other crate is used under its own licence (texts in ../crate-licences.txt and\n"
            "../standard-licences/). Procedural macros run at build time only.\n\n")
    lines = []
    for r in rows:
        notes = [n for n in ("own" if r["kind"] == "own" else "", "proc-macro" if r["proc_macro"] else "",
                             "clarified" if r["clarified"] else "") if n]
        lines.append(f"{r['name']} {r['version']} | {r['licence']} | {r['repository']} | {r['source']}"
                     + (f" | {', '.join(notes)}" if notes else ""))
    return head + "\n".join(lines) + "\n"


def dxc_pins() -> dict[str, str]:
    return DXC_FILES | {f"{DXC_DIR}/{name}": digest for name, digest in DXC_NOTICES.items()}


def verify_dxc(dxc: dict[str, bytes]):
    pins = dxc_pins()
    for name, want in pins.items():
        if name not in dxc:
            raise SystemExit(f"package_licences: missing {name}")
        got = sha(dxc[name])
        if got != want:
            raise SystemExit(f"package_licences: {name}: sha256 {got} != {want}")
    extra = dxc.keys() - pins.keys()
    if extra:
        raise SystemExit(f"package_licences: unexpected DXC files: {sorted(extra)}")


def dxc_package_note(dxc: dict[str, bytes]) -> bytes:
    """Render licenses/DXC.txt from the verified package files, leaving the stage intact."""
    verify_dxc(dxc)
    return dxc_note().encode("utf-8")


def dxc_note() -> str:
    return ("Microsoft DirectX Shader Compiler 1.10.2611.19 (x64), November 2026\n"
            f"{DXC_RELEASE}\n"
            "The client uses dxcompiler.dll for shader compilation and internal DXIL validation.\n"
            "The compiler comes from bin/x64/ in dxc_2026_11_26.zip. The accompanying licence files\n"
            "come from the root of that archive. LICENCE-MIT.txt is packaged as LICENSE-MIT.txt.\n"
            "Package paths and SHA-256 hashes follow.\n"
            + "".join(f"  {name} sha256 {digest}\n" for name, digest in dxc_pins().items()))


def readme(revisions: dict, forks: dict, project_spdx: str, gpl: list[str], mpl: bool) -> str:
    rev_lines = "".join(f"  {k} {v}\n    {OWNER}{k}/tree/{v}\n" for k, v in sorted(revisions.items()))
    fork_lines = "".join(f"  {k} {v}\n" for k, v in sorted(forks.items()))
    gpl_lines = "".join(f"  {e}: distributed under AGPL-3.0-or-later combined with third-party GPL-3.0-or-later crates\n"
                        f"    (Section 13 of both licences); Corresponding Source and build instructions in {e.removesuffix('.exe')}/ (GPL-SOURCE.txt, BUILD.txt).\n" for e in gpl)
    return (
        "Licences and notices of this package\n\n"
        "Programs\n"
        f"  d2r-client.exe, d2r-realm.exe, the launch scripts and roster saves: this project, licensed under {project_spdx}\n"
        "    (LICENSE.txt). The programs statically link the Rust crates listed in crates/<exe>.txt; each crate is\n"
        "    used under its own licence (crate-licences.txt, standard-licences/). The sources this project ports or\n"
        "    adapts and their notices: notices/THIRD-PARTY-SOURCES.txt.\n"
        + gpl_lines
        + ("  MPL-2.0 crates (unmodified) and where their source is: MPL-2.0-SOURCE.txt.\n" if mpl else "")
        + "  dxcompiler.dll: Microsoft DirectX Shader Compiler (x64). See DXC.txt and the licence files in DXC/.\n"
        "  d2-server.exe: the local game server of the TCP/IP game, built from its own repositories; its licence,\n"
        "    revisions, crates and notices are in d2-server/ (README.txt).\n"
        f"  d2-gateway.exe uses {project_spdx} (LICENSE.txt). See gateway-NOTICE.md next to the executable\n"
        "    and gateway_source in BUILD.json for the source at the packaged revision.\n\n"
        "Relative links in NOTICE.md refer to the original repository. In the full ZIP, open BUILD.json\n"
        "and find the notice path under notice_links for the online notice and its linked files.\n"
        "Client and server notices can refer to different revisions of the same repository.\n\n"
        "Source revisions of this build (also in BUILD.json and d2r-realm.manifest)\n" + rev_lines
        + ("Forks of third-party crates used by this build (their own licences)\n" + fork_lines if forks else "")
        + "\nGame data: none of Blizzard's files are part of this package. The programs read them at run time from your\n"
        "own Diablo II: Resurrected installation. Not included: FFmpeg; recording uses an ffmpeg.exe you install\n"
        "yourself. Diablo and Blizzard Entertainment are trademarks of Blizzard Entertainment, Inc. This project is\n"
        "not affiliated with or endorsed by Blizzard Entertainment.\n")


def write_stage(out: Path, manifest: dict, files: dict[str, bytes]):
    out.mkdir(parents=True, exist_ok=True)
    old = out / "licenses"
    if old.exists():
        for f in sorted(old.rglob("*"), reverse=True):
            f.unlink() if f.is_file() else f.rmdir()
    for k, v in files.items():
        p = out / k
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(v)
    (out / STAGE_JSON).write_text(json.dumps(manifest, indent=1, sort_keys=True) + "\n", encoding="utf-8")


def load_stage(stage: Path) -> tuple[dict, dict[str, bytes]]:
    """The stage's manifest and files; refuses a missing, changed or extra file."""
    mf = stage / STAGE_JSON
    if not mf.is_file():
        raise SystemExit(f"package_licences: no {STAGE_JSON} in {stage} (the licence stage of the build; "
                         "`package_licences.py collect`)")
    manifest = json.loads(mf.read_text(encoding="utf-8"))
    if manifest.get("schema") != SCHEMA:
        raise SystemExit(f"package_licences: {mf} has schema {manifest.get('schema')!r}, want {SCHEMA!r}")
    files = {}
    for k, want in manifest["files"].items():
        p = stage / k
        if not k.startswith("licenses/") or ".." in Path(k).parts or not p.is_file():
            raise SystemExit(f"package_licences: stage file {k} is missing or outside licenses/")
        data = p.read_bytes()
        if sha(data) != want:
            raise SystemExit(f"package_licences: stage file {k} changed (sha256 {sha(data)} != {want})")
        files[k] = data
    extra = sorted(f.relative_to(stage).as_posix() for f in (stage / "licenses").rglob("*")
                   if f.is_file() and f.relative_to(stage).as_posix() not in files)
    if extra:
        raise SystemExit(f"package_licences: files in {stage} that {STAGE_JSON} does not list: {extra}")
    return manifest, files


def stage_problems(manifest: dict, sources: dict[str, str], binaries: dict[str, str]) -> list[str]:
    """Why a stage does not describe this package: other revisions, a dirty tree, or other binaries."""
    out = []
    revs = manifest.get("revisions", {})
    for k in sorted(set(revs) & set(sources) | (set(OWN_REPOS + (TRANSLATOR_REPO,)) & set(sources))):
        if revs.get(k) != sources[k]:
            out.append(f"stage revision {k} {str(revs.get(k))[:12]} != package {sources[k][:12]}")
    if manifest.get("dirty"):
        out.append(f"stage generated from a dirty tree: {manifest['dirty']}")
    progs = manifest.get("programs", {})
    for exe, digest in binaries.items():
        got = progs.get(exe, {}).get("sha256")
        if got != digest:
            out.append(f"stage {exe} sha256 {got} != packaged {digest}")
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect")
    c.add_argument("--worktree", type=Path, required=True, help="layout root with d2r-client, d2r-engine, d2-proto")
    c.add_argument("--out", type=Path, required=True, help="stage dir (stage.json + licenses/)")
    c.add_argument("--exe-dir", type=Path, help="dir with the built exes (their sha256 goes into stage.json)")
    c.add_argument("--cargo", default="cargo", help="cargo command, e.g. 'cargo +1.99.1'")
    c.add_argument("--metadata-dir", type=Path, help="read <workspace>--<package>.json instead of running cargo")
    c.add_argument("--save-metadata", type=Path, help="also write the metadata JSON files here")
    v = sub.add_parser("verify")
    v.add_argument("stage", type=Path)
    a = ap.parse_args(argv)
    if a.cmd == "verify":
        manifest, files = load_stage(a.stage)
        print(f"package_licences: {len(files)} files ok; revisions {json.dumps(manifest['revisions'])}")
        for exe, p in manifest["programs"].items():
            print(f"  {exe}: {p['crates']} crates, sha256 {p.get('sha256', '-')}")
        return 0
    tree = Tree(a.worktree)
    for r in OWN_REPOS:
        if r not in tree.repos:
            raise SystemExit(f"package_licences: {a.worktree / r} missing")
    metas = {}
    for prog in programs_for(tree):
        key = metadata_key(prog)
        if a.metadata_dir:
            metas[key] = json.loads((a.metadata_dir / f"{key}.json").read_text(encoding="utf-8"))
        else:
            metas[key] = run_metadata(shlex.split(a.cargo), tree.repos[prog.workspace], prog.features)
        if a.save_metadata:
            a.save_metadata.mkdir(parents=True, exist_ok=True)
            (a.save_metadata / f"{key}.json").write_text(json.dumps(metas[key]), encoding="utf-8")
    manifest, files = generate(tree, metas, a.exe_dir)
    write_stage(a.out, manifest, files)
    print(f"package_licences: {len(files)} files in {a.out}; revisions {json.dumps(manifest['revisions'])}")
    for exe, p in manifest["programs"].items():
        print(f"  {exe}: {p['crates']} crates, sha256 {p.get('sha256', '-')}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
