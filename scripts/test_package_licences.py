"""CPU tests for the generated package licences (mit-zip-licences): scripts/package_licences.py on a synthetic
layout (three git repositories, fake crates.io and git crates, hand-written cargo metadata) and the packager's use of
the stage (scripts/package_playtest.py: stage checks, template licences dropped, DXC licence files kept, translator
from the build).

    python -I scripts/test_package_licences.py
"""
import copy
import hashlib
import importlib.util
import io
import json
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
fails = []


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod  # dataclasses look their module up
    spec.loader.exec_module(mod)
    return mod


def check(name, got, want):
    ok = got == want
    print(("ok   " if ok else "FAIL ") + f"{name}: {got!r}"[:200] + ("" if ok else f" (want {want!r})"))
    if not ok:
        fails.append(name)


def refused(name, fn, needle):
    try:
        fn()
        check(name, "accepted", f"refused with {needle!r}")
    except SystemExit as e:
        check(name, needle in str(e), True)


def sha(b):
    return hashlib.sha256(b).hexdigest()


PL = load("package_licences")
PP = load("package_playtest")
REG = PL.REGISTRY
MIT_TEXT = "MIT License\n\nCopyright (c) test\n"


def write(p: Path, data):
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(data.encode() if isinstance(data, str) else data)


def git(d: Path, *args):
    subprocess.run(["git", "-C", str(d), "-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.autocrlf=false",
                    *args], check=True, capture_output=True)


def make_layout(root: Path) -> dict:
    """Three repositories and the crate sources; returns the metadata per program key."""
    c, e, p = root / "d2r-client", root / "d2r-engine", root / "d2-proto"
    write(c / "LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3\n")
    write(c / "NOTICE.md", "# Notices\nD2MOO MIT\nRedivivus MIT\n")
    write(c / "RUSTY_ALLOC-LICENSE", "rusty_alloc MIT\n")
    write(c / "CREDITS.md", "not a notice\n")
    write(c / "Cargo.toml", "[package]\nname = \"d2r-client\"\n")
    write(c / "tools/d2r-realm/Cargo.toml", "[package]\nname = \"d2r-realm\"\n")
    write(c / "deny.toml", "[[licenses.clarify]]\ncrate = \"d2-bnet\"\nexpression = \"AGPL-3.0-or-later AND LGPL-2.1-only\"\n"
                           "license-files = []\n")
    write(c / "Cargo.lock", "version = 4\n\n[[package]]\nname = \"symphonia\"\nversion = \"0.5.5\"\n"
                            f"source = \"{REG}\"\nchecksum = \"{'ab' * 32}\"\n")
    write(e / "LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE\n")
    write(e / "STRUCTURED-ZSTD-NOTICE", "ruzstd MIT notice\n")
    write(e / "rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.1\"\n")
    write(e / ".cargo/config.toml", "[build]\n")
    write(e / "Cargo.toml", "[workspace]\nmembers = [\n    \"crates/d2r-shader\",\n    \"crates/d2r-render\", # viewer\n"
                            "    \"crates/dxbc-shader-translator\",\n]\ndefault-members = [\n    \"crates/d2r-render\",\n]\n")
    write(e / "Cargo.lock", "version = 4\n\n[[package]]\nname = \"gplcrate\"\nversion = \"0.5.2\"\n"
                            f"source = \"{REG}\"\nchecksum = \"{'cd' * 32}\"\n")
    for crate in ("d2r-assets", "d2r-animation", "d2r-particles", "d2r-shader", "d2r-render", "dxbc-shader-translator"):
        write(e / f"crates/{crate}/Cargo.toml", f"[package]\nname = \"{crate}\"\n")
        write(e / f"crates/{crate}/src/lib.rs", f"// {crate}\n")
    write(e / "crates/d2r-assets/codec/PYBG3-LICENSE", "pybg3 MIT\n")
    write(e / "crates/d2r-assets/codec/BCDEC-LICENSE", "bcdec MIT\n")
    write(e / "crates/d2r-animation/LICENSE.lslib", "LSLib MIT\n")
    write(e / "crates/d2r-particles/src/LICENSE.whiteout", "BSD 3-Clause\n")
    write(e / "crates/d2r-particles/src/LICENSE-AI.whiteout.md", "AI-Derived Works Notice\n")
    write(e / ".native-deps/cascette-x/LICENSE-MIT", "cascette MIT\n")
    write(e / ".native-deps/cascette-x/crates/cascette-crypto/Cargo.toml", "[package]\n")
    write(e / ".gitignore", ".native-deps/\n")
    for crate in ("d2-bnet", "d2-mpq"):
        write(p / f"crates/{crate}/Cargo.toml", f"[package]\nname = \"{crate}\"\n")
    write(p / "LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE\n")
    for d in (c, e, p):
        git(d, "init", "-q")
        git(d, "add", "-A")
        git(d, "commit", "-q", "-m", "init")
    reg = root / "registry"
    write(reg / "serde-1.0.0/LICENSE-MIT", MIT_TEXT)
    write(reg / "serde-1.0.0/LICENSE-APACHE", "Apache License 2.0\n")
    write(reg / "serde-1.0.0/license.rs", "// not a licence\n")
    write(reg / "serde-1.0.0/Cargo.toml", "")
    write(reg / "serde_derive-1.0.0/LICENSE", MIT_TEXT)
    write(reg / "serde_derive-1.0.0/Cargo.toml", "")
    for d in ("nofile-0.1.0", "symphonia-0.5.5", "gplcrate-0.5.2", "buildonly-1.0.0", "devonly-1.0.0"):
        write(reg / d / "Cargo.toml", "")
    write(reg / "structured-zstd-0.4.4/LICENSE", "Apache License 2.0 (structured-zstd)\n")
    write(reg / "structured-zstd-0.4.4/Cargo.toml", "")
    co = root / "gitco/iridia-1234/703d49f"
    write(co / ".cargo-ok", "")
    write(co / "LICENSE", "GNU GENERAL PUBLIC LICENSE Version 3 (iridia)\n")
    write(co / "iridia/Cargo.toml", "[package]\nname = \"iridia\"\n")
    write(co / "iridia/src/lib.rs", "// iridia\n")
    write(co / "iridia/tests/big.txt", "x" * 1000)

    def pkg(name, version, licence, manifest, source=None, **kw):
        return {"id": f"{source or 'path'}#{name}@{version}", "name": name, "version": version, "license": licence,
                "license_file": kw.get("license_file"), "manifest_path": str(manifest), "source": source,
                "repository": kw.get("repository", f"https://example.org/{name}"), "authors": kw.get("authors", ["A"]),
                "targets": [{"kind": kw.get("kind", ["lib"])}]}

    iridia_src = "git+https://github.com/5andr0/iridia?rev=703d49f9da1f276868b06e67c7e7ffc4c1ecaabd#703d49f9da1f276868b06e67c7e7ffc4c1ecaabd"
    P = {
        "d2r-client": pkg("d2r-client", "0.1.0", "AGPL-3.0-or-later", c / "Cargo.toml", kind=["bin"]),
        "d2r-realm": pkg("d2r-realm", "0.1.0", "AGPL-3.0-or-later", c / "tools/d2r-realm/Cargo.toml", kind=["bin"]),
        "d2-bnet": pkg("d2-bnet", "0.1.0", "AGPL-3.0-or-later", p / "crates/d2-bnet/Cargo.toml"),
        "d2-mpq": pkg("d2-mpq", "0.1.0", "AGPL-3.0-or-later", p / "crates/d2-mpq/Cargo.toml"),
        "d2r-assets": pkg("d2r-assets", "0.1.0", "AGPL-3.0-or-later", e / "crates/d2r-assets/Cargo.toml"),
        "d2r-animation": pkg("d2r-animation", "0.1.0", "AGPL-3.0-or-later", e / "crates/d2r-animation/Cargo.toml"),
        "d2r-particles": pkg("d2r-particles", "0.1.0", "AGPL-3.0-or-later", e / "crates/d2r-particles/Cargo.toml"),
        "d2r-shader": pkg("d2r-shader", "0.1.0", "AGPL-3.0-or-later", e / "crates/d2r-shader/Cargo.toml"),
        "dxbc-shader-translator": pkg("dxbc-shader-translator", "0.1.0", "AGPL-3.0-or-later",
                                     e / "crates/dxbc-shader-translator/Cargo.toml", kind=["bin"]),
        "cascette-crypto": pkg("cascette-crypto", "0.2.0", "MIT OR Apache-2.0",
                               e / ".native-deps/cascette-x/crates/cascette-crypto/Cargo.toml"),
        "serde": pkg("serde", "1.0.0", "MIT OR Apache-2.0", reg / "serde-1.0.0/Cargo.toml", REG),
        "serde_derive": pkg("serde_derive", "1.0.0", "MIT OR Apache-2.0", reg / "serde_derive-1.0.0/Cargo.toml", REG,
                            kind=["proc-macro"]),
        "structured-zstd": pkg("structured-zstd", "0.4.4", "Apache-2.0", reg / "structured-zstd-0.4.4/Cargo.toml", REG),
        "nofile": pkg("nofile", "0.1.0", "MIT/Apache-2.0", reg / "nofile-0.1.0/Cargo.toml", REG, authors=["N <n@n>"]),
        "symphonia": pkg("symphonia", "0.5.5", "MPL-2.0", reg / "symphonia-0.5.5/Cargo.toml", REG),
        "gplcrate": pkg("gplcrate", "0.5.2", "GPL-3.0-or-later", reg / "gplcrate-0.5.2/Cargo.toml", REG),
        "buildonly": pkg("buildonly", "1.0.0", "GPL-3.0-only", reg / "buildonly-1.0.0/Cargo.toml", REG),
        "devonly": pkg("devonly", "1.0.0", "GPL-3.0-only", reg / "devonly-1.0.0/Cargo.toml", REG),
        "iridia": pkg("iridia", "0.5.0", "GPL-3.0-or-later", co / "iridia/Cargo.toml", iridia_src),
    }

    def meta(members, edges, ws):
        nodes = {}
        for a, b, kind in edges:
            nodes.setdefault(P[a]["id"], []).append({"name": b, "pkg": P[b]["id"], "dep_kinds": [{"kind": kind, "target": None}]})
        names = {x for a, b, _k in edges for x in (a, b)} | set(members)
        return {"packages": [P[n] for n in sorted(names)], "workspace_members": [P[m]["id"] for m in members],
                "workspace_root": str(ws),
                "resolve": {"root": None, "nodes": [{"id": P[n]["id"], "deps": nodes.get(P[n]["id"], [])} for n in sorted(names)]}}

    client_edges = [("d2r-client", x, None) for x in ("d2r-assets", "d2r-animation", "d2r-particles", "structured-zstd",
                                                     "serde", "nofile", "symphonia", "d2-bnet", "d2-mpq", "cascette-crypto")]
    client_edges += [("serde", "serde_derive", None), ("d2r-client", "buildonly", "build"), ("d2r-client", "devonly", "dev"),
                     ("d2r-realm", "d2-bnet", None), ("d2r-realm", "serde", None)]
    engine_edges = [("dxbc-shader-translator", "d2r-shader", None), ("dxbc-shader-translator", "iridia", None),
                    ("dxbc-shader-translator", "gplcrate", None), ("d2r-shader", "serde", None)]
    cm = meta(["d2r-client", "d2r-realm"], client_edges, c)
    em = meta(["d2r-shader", "dxbc-shader-translator"], engine_edges, e)
    return {"d2r-client--d2r-client": cm, "d2r-client--d2r-realm": cm, "d2r-engine--dxbc-shader-translator": em}


def zipnames(b):
    return sorted(zipfile.ZipFile(io.BytesIO(b)).namelist())


def template(entries):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, data in entries.items():
            z.writestr(name, data)
    return zipfile.ZipFile(buf)


# --- SPDX ---
check("spdx slash is OR", PL.standard_texts(PL.spdx_parse("MIT/Apache-2.0")), ["Apache-2.0", "MIT"])
check("spdx OR keeps covered alternatives", PL.standard_texts(PL.spdx_parse("Unlicense OR MIT")), ["MIT"])
check("spdx AND needs all", PL.standard_texts(PL.spdx_parse("(Apache-2.0 OR MIT) AND BSD-3-Clause")), None)
check("spdx -or-later", PL.standard_texts(PL.spdx_parse("GPL-3.0-or-later")), ["GPL-3.0"])
check("spdx ids", PL.spdx_ids(PL.spdx_parse("Apache-2.0 WITH LLVM-exception OR MIT")), ["Apache-2.0", "LLVM-exception", "MIT"])
check("trimmed members", PL.trimmed_workspace_manifest(
    "[workspace]\nmembers = [\n  \"a\",\n  \"b\", # x\n]\ndefault-members = [\"b\"]\n[x]\nmembers = 1\n", {"a"}),
    "[workspace]\nmembers = [\n  \"a\",\n]\ndefault-members = [\"b\"]\n[x]\nmembers = 1\n")
check("licence names", [n for n in ("LICENSE", "LICENSE-MIT", "COPYING", "license.rs", "MIT-LICENSE", "LICENCE.md",
                                    "README.md", "UNLICENSE", "notice.txt") if PL.is_licence_name(n)],
      ["LICENSE", "LICENSE-MIT", "COPYING", "MIT-LICENSE", "LICENCE.md", "UNLICENSE", "notice.txt"])

with tempfile.TemporaryDirectory() as d:
    root = Path(d)
    metas = make_layout(root)
    exes = root / "exes"
    for exe in ("d2r-client.exe", "d2r-realm.exe", "dxbc-shader-translator.exe"):
        write(exes / exe, exe.encode())
    tree = PL.Tree(root)
    vm_repo = PL.OWNER + "bnet-crypt-vm"
    pin = "a" * 40
    vm = dict(name="bnet-crypt-vm", repository=vm_repo, source=f"git+{vm_repo}?rev={pin}#{pin}")
    check("first-party VM", tree.kind(vm), "own")
    check("VM source retains pin", tree.source_label(vm), f"git {vm_repo} {pin}")
    check("unrelated package", tree.kind(dict(vm, name="another-crate")), "third-party")
    check("foreign VM", tree.kind(dict(vm, source=vm["source"].replace(PL.OWNER, "https://example.org/"))),
          "third-party")
    check("VM revision mismatch", tree.kind(dict(vm, source=vm["source"][:-1] + "b")), "third-party")
    manifest, files = PL.generate(tree, metas, exes)
    names = sorted(files)
    check("stage file list", names, sorted([
        "licenses/README.txt", "licenses/LICENSE.txt", "licenses/DXC.txt", "licenses/crate-licences.txt",
        "licenses/MPL-2.0-SOURCE.txt",
        "licenses/crates/d2r-client.exe.txt", "licenses/crates/d2r-realm.exe.txt", "licenses/crates/dxbc-shader-translator.exe.txt",
        "licenses/dxbc-shader-translator/BUILD.txt", "licenses/dxbc-shader-translator/GPL-SOURCE.txt",
        "licenses/dxbc-shader-translator/dxbc-shader-translator-source.zip",
        "licenses/notices/THIRD-PARTY-SOURCES.txt", "licenses/notices/d2r-client/NOTICE.md",
        "licenses/notices/d2r-client/RUSTY_ALLOC-LICENSE", "licenses/notices/d2r-engine/STRUCTURED-ZSTD-NOTICE",
        "licenses/notices/d2r-engine/crates/d2r-animation/LICENSE.lslib",
        "licenses/notices/d2r-engine/crates/d2r-assets/codec/BCDEC-LICENSE",
        "licenses/notices/d2r-engine/crates/d2r-assets/codec/PYBG3-LICENSE",
        "licenses/notices/d2r-engine/crates/d2r-particles/src/LICENSE-AI.whiteout.md",
        "licenses/notices/d2r-engine/crates/d2r-particles/src/LICENSE.whiteout",
        "licenses/standard-licences/Apache-2.0.txt", "licenses/standard-licences/GPL-3.0.txt",
        "licenses/standard-licences/LGPL-2.1.txt", "licenses/standard-licences/MIT.txt", "licenses/standard-licences/MPL-2.0.txt"]))
    t = {k: v.decode("utf-8", "replace") for k, v in files.items() if not k.endswith(".zip")}
    check("project licence is the client LICENSE", t["licenses/LICENSE.txt"], "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3\n")
    check("readme names the project licence", "licensed under AGPL-3.0-or-later" in t["licenses/README.txt"], True)
    check("readme lists revisions", f"d2r-engine {tree.rev('d2r-engine')}" in t["licenses/README.txt"], True)
    dxc_note = t["licenses/DXC.txt"]
    check("DXC release provenance", all(part in dxc_note for part in (
        "1.10.2611.19", "x64", "November 2026", "dxc_2026_11_26.zip", "internal DXIL validation",
        "LICENCE-MIT.txt", "licenses/DXC/LICENSE-MIT.txt",
        "https://github.com/microsoft/DirectXShaderCompiler/releases/tag/v1.10.2611")), True)
    for path in ("licenses/DXC.txt", "licenses/README.txt"):
        check(f"{path} identifies compiler", "dxcompiler.dll" in t[path], True)
        check(f"{path} omits old SDK pair", any(old in t[path] for old in (
            "dxil.dll", "Windows SDK", "WindowsSDK", "1.8.2502.11")), False)
    client_list = t["licenses/crates/d2r-client.exe.txt"]
    check("client list: proc macro marked", "serde_derive 1.0.0 | MIT OR Apache-2.0 | https://example.org/serde_derive | crates.io | proc-macro" in client_list, True)
    check("client list: build/dev deps not listed", ("buildonly" in client_list, "devonly" in client_list), (False, False))
    check("client list: clarified d2-bnet", "d2-bnet 0.1.0 | AGPL-3.0-or-later AND LGPL-2.1-only | https://example.org/d2-bnet | d2-proto crates/d2-bnet | own, clarified" in client_list, True)
    check("client list: vendored crate is third-party", "cascette-crypto 0.2.0 | MIT OR Apache-2.0 | https://example.org/cascette-crypto | d2r-engine .native-deps/cascette-x/crates/cascette-crypto\n" in client_list, True)
    cl = t["licenses/crate-licences.txt"]
    check("crate texts: serde both files, no .rs", ("serde 1.0.0 : LICENSE-APACHE" in cl, "serde 1.0.0 : LICENSE-MIT" in cl, "license.rs" in cl), (True, True, False))
    check("crate texts: vendored crate uses its vendored root licence", "cascette-crypto 0.2.0 : ../../LICENSE-MIT =====\ncascette MIT" in cl, True)
    check("crate texts: own crates have no text", "===== d2r-assets" in cl, False)
    check("crate texts: standard text stanza", "===== nofile 0.1.0 : standard licence text, the crate ships no licence file =====\n"
          "Declared licence (Cargo.toml): MIT/Apache-2.0\nStandard text: standard-licences/Apache-2.0.txt, standard-licences/MIT.txt\n"
          "Authors (Cargo.toml): N <n@n>" in cl, True)
    check("crate texts: git crate falls back to the checkout root", "===== iridia 0.5.0 : ../LICENSE =====" in cl, True)
    mpl = t["licenses/MPL-2.0-SOURCE.txt"]
    check("mpl: source statement with lock checksum", ("https://crates.io/crates/symphonia/0.5.5" in mpl, f"sha256 {'ab' * 32}" in mpl,
                                                       "section 3.2(a)" in mpl, mpl.startswith("d2r-client.exe statically links")), (True,) * 4)
    gpl = t["licenses/dxbc-shader-translator/GPL-SOURCE.txt"]
    check("gpl: GPL crates listed", ("gplcrate 0.5.2 (GPL-3.0-or-later)" in gpl, "iridia 0.5.0 (GPL-3.0-or-later)" in gpl), (True, True))
    check("gpl: registry crate checksum", f"gplcrate 0.5.2 sha256 {'cd' * 32}" in gpl, True)
    check("gpl: exe hash", f"Executable SHA-256 {sha(b'dxbc-shader-translator.exe')}" in gpl, True)
    zb = files["licenses/dxbc-shader-translator/dxbc-shader-translator-source.zip"]
    check("gpl: zip sha in notice", f"(SHA-256 {sha(zb)})" in gpl, True)
    zn = zipnames(zb)
    check("gpl zip: workspace files and git crate, no tests", zn, [
        "d2r-engine/.cargo/config.toml", "d2r-engine/Cargo.lock", "d2r-engine/Cargo.toml", "d2r-engine/LICENSE",
        "d2r-engine/crates/d2r-shader/Cargo.toml", "d2r-engine/crates/d2r-shader/src/lib.rs",
        "d2r-engine/crates/dxbc-shader-translator/Cargo.toml", "d2r-engine/crates/dxbc-shader-translator/src/lib.rs",
        "d2r-engine/rust-toolchain.toml",
        "git/iridia-703d49f9da1f/LICENSE", "git/iridia-703d49f9da1f/iridia/Cargo.toml", "git/iridia-703d49f9da1f/iridia/src/lib.rs"])
    ws_toml = zipfile.ZipFile(io.BytesIO(zb)).read("d2r-engine/Cargo.toml").decode()
    check("gpl zip: workspace members trimmed", ("d2r-render" in ws_toml, "crates/dxbc-shader-translator" in ws_toml), (False, True))
    check("gpl zip: fixed timestamps", {i.date_time for i in zipfile.ZipFile(io.BytesIO(zb)).infolist()}, {PL.ZIP_TIME})
    tp = t["licenses/notices/THIRD-PARTY-SOURCES.txt"]
    check("notices: no BNCSUtil entry (d2-bnet has no BNCSUtil code)", "BNCSUtil" in tp, False)
    check("notices: CREDITS.md is not a notice", any("CREDITS" in n for n in names), False)
    check("manifest programs", {k: (v["crates"], v["sha256"] == sha(k.encode())) for k, v in manifest["programs"].items()},
          {"d2r-client.exe": (12, True), "d2r-realm.exe": (4, True), "dxbc-shader-translator.exe": (5, True)})
    check("manifest forks", manifest["revisions"]["fork/iridia"], "703d49f9da1f276868b06e67c7e7ffc4c1ecaabd")
    check("manifest clean", manifest["dirty"], [])
    manifest2, files2 = PL.generate(PL.Tree(root), copy.deepcopy(metas), exes)
    check("deterministic", (manifest2 == manifest, files2 == files), (True, True))

    # Fail-closed cases.
    pybg3 = root / "d2r-engine/crates/d2r-assets/codec/PYBG3-LICENSE"
    pybg3.rename(pybg3.with_suffix(".bak"))
    refused("missing ported notice", lambda: PL.generate(PL.Tree(root), metas, exes), "notice of pybg3 BitKnit2")
    pybg3.with_suffix(".bak").rename(pybg3)
    bad = copy.deepcopy(metas)
    cm = bad["d2r-client--d2r-client"]
    gp = next(x for x in bad["d2r-engine--dxbc-shader-translator"]["packages"] if x["name"] == "gplcrate")
    cm["packages"].append(gp)
    next(n for n in cm["resolve"]["nodes"] if n["id"].endswith("#d2r-client@0.1.0"))["deps"].append(
        {"name": "gplcrate", "pkg": gp["id"], "dep_kinds": [{"kind": None, "target": None}]})
    cm["resolve"]["nodes"].append({"id": gp["id"], "deps": []})
    bad["d2r-client--d2r-realm"] = cm
    refused("GPL crate in the client", lambda: PL.generate(PL.Tree(root), bad, exes), "d2r-client.exe links gplcrate 0.5.2")
    bad = copy.deepcopy(metas)
    sym = next(x for x in bad["d2r-client--d2r-client"]["packages"] if x["name"] == "symphonia")
    sym["source"] = "git+https://github.com/x/symphonia?rev=1#" + "1" * 40
    refused("MPL from a modified source", lambda: PL.generate(PL.Tree(root), bad, exes), "maintainer review needed")
    bad = copy.deepcopy(metas)
    next(x for x in bad["d2r-client--d2r-client"]["packages"] if x["name"] == "nofile")["license"] = "Zlib"
    refused("no file and no standard text", lambda: PL.generate(PL.Tree(root), bad, exes), "nofile 0.1.0 ships no licence file")
    write(root / "d2r-client/NOTICE.md", "changed\n")
    check("dirty tree recorded", PL.generate(PL.Tree(root), metas, exes)[0]["dirty"], ["d2r-client"])
    git(root / "d2r-client", "checkout", "--", "NOTICE.md")

    # Stage files: round trip, tampering, extra files, stage_problems.
    stage = root / "stage"
    PL.write_stage(stage, manifest, files)
    m3, f3 = PL.load_stage(stage)
    check("stage round trip", (m3 == json.loads(json.dumps(manifest)), f3 == files), (True, True))
    sources = dict(manifest["revisions"])
    bins = {k: v["sha256"] for k, v in manifest["programs"].items()}
    check("stage matches", PL.stage_problems(m3, sources, bins), [])
    check("stage other client revision", PL.stage_problems(m3, sources | {"d2r-client": "f" * 40}, bins),
          [f"stage revision d2r-client {sources['d2r-client'][:12]} != package ffffffffffff"])
    check("stage other translator", len(PL.stage_problems(m3, sources, bins | {"dxbc-shader-translator.exe": "0" * 64})), 1)
    check("stage dirty", PL.stage_problems(m3 | {"dirty": ["d2r-engine"]}, sources, bins), ["stage generated from a dirty tree: ['d2r-engine']"])
    write(stage / "licenses/README.txt", "tampered\n")
    refused("tampered stage file", lambda: PL.load_stage(stage), "stage file licenses/README.txt changed")
    PL.write_stage(stage, manifest, files)
    write(stage / "licenses/extra.txt", "x")
    refused("extra stage file", lambda: PL.load_stage(stage), "licenses/extra.txt")

    # Packager: template licences dropped, DXC files kept (pinned), translator replaced.
    PP.PL.DXC_FILES = {"dxcompiler.dll": sha(b"dxc")}
    texts = {"LICENSE-LLVM.txt": b"llvm", "LICENSE-MIT.txt": b"mit", "LICENSE-MS.txt": b"ms"}
    PP.PL.DXC_NOTICES = {name: sha(data) for name, data in texts.items()}
    pinned = {"dxcompiler.dll": b"dxc"} | {f"licenses/DXC/{name}": data for name, data in texts.items()}
    tz = template(pinned | {
        "gateway-NOTICE.md": b"unreviewed", "d2-gateway.exe": b"stale", "LocalRealm.ps1": b"other",
        "Play-MadWars.cmd": b"stale", "Play-3.4-Gateway.cmd": b"stale",
        "BUILD.json": b"{}", "Play-Other.cmd": b"secret", "Play.cmd": b"old launcher", "Play-TCPIP.cmd": b"stale",
        "subdir/other.txt": b"secret", "unknown.dll": b"old", "d2r-client.exe": b"old", "dxbc-shader-translator.exe": b"oldtr",
        "licenses/d2r-client.txt": b"MIT old name", "licenses/world-shaders/PROVENANCE.txt": b"d2res", "RosterAlpha.d2s": b"r",
        "licenses/DXC.txt": b"old note", "licenses/README.txt": b"old readme",
    })
    new = {"d2r-client.exe": b"c", "d2r-realm.exe": b"r", "dxbc-shader-translator.exe": b"t", "d2r-realm.manifest": b"m", "BUILD.json": b"b"}
    presets = PP.realm_presets()
    check("realm presets", tuple(presets), PP.PRESET_NAMES)
    check("realm presets CRLF", all(b"\r\n" in v and not v.replace(b"\r\n", b"").count(b"\n") for v in presets.values()), True)
    new |= presets | {"Play.cmd": PP.launcher_bytes("Play.cmd"), PP.IDS_CMD: PP.launcher_bytes(PP.IDS_CMD), PP.IDS_SH: PP.launcher_bytes(PP.IDS_SH)}
    notices = f3 | {"licenses/DXC.txt": PP.PL.dxc_note().encode()}
    out = PP.package_entries(tz, new, notices)
    check("only fresh package files and pinned DXC bytes", dict(out) == new | notices | pinned, True)
    check("no duplicate paths", len(out), len(dict(out)))
    check("package translator from the build", dict(out)["dxbc-shader-translator.exe"], b"t")
    with template({k.replace("/DXC/", "/dxc/"): v for k, v in pinned.items()}) as clean:
        check("lowercase dxc directory gives canonical output", PP.package_entries(clean, new, notices) == out, True)
    for name in pinned:
        with template(pinned | {name: b"changed"}) as bad:
            refused(f"DXC pin mismatch {name}", lambda: PP.package_entries(bad, new, {}), f"{name}: sha256")
        # A same-named file elsewhere in the template must never substitute for the missing pin.
        misplaced = pinned.copy()
        misplaced["licenses/other/" + name.split("/")[-1]] = misplaced.pop(name)
        with template(misplaced) as bad:
            refused(f"missing {name}", lambda: PP.package_entries(bad, new, notices), f"missing {name}")
    for name in ("DXIL.dll", "licenses/world-shaders/WindowsSDK-sdk_license.rtf",
                 "licenses/DXC/WindowsSDK-sdk_third_party_notices.rtf"):
        with template(pinned | {name: b"old"}) as bad:
            refused(f"obsolete {name}", lambda: PP.package_entries(bad, new, notices), "obsolete DXC")
    for name in ("DXCOMPILER.DLL", "licenses/dxc/LICENSE-MS.txt"):
        with template(pinned | {name: b"duplicate"}) as bad:
            refused(f"duplicate {name}", lambda: PP.package_entries(bad, new, notices), "duplicate DXC")
    refused("extra script", lambda: PP.package_entries(tz, new | {"Other.cmd": b"x"}, notices), "unexpected package")
    for name in ("Play-MadWars.cmd", "Play-TCPIP.cmd", "Helper.ps1", "d2-gateway.pdb"):
        refused("unreviewed " + name, lambda: PP.package_entries(tz, new | {name: b"x"}, notices), "unexpected package")
    refused("licence PowerShell", lambda: PP.package_entries(tz, new, {"licenses/x.ps1": b"x"}), "unexpected licence")
    refused("extra licence script", lambda: PP.package_entries(tz, new, {"licenses/x.cmd": b"x"}), "unexpected licence")
    refused("licence path escape", lambda: PP.package_entries(tz, new, {"licenses/../x": b"x"}), "unexpected licence")
    refused("duplicate licence", lambda: PP.package_entries(tz, new, {"licenses/dxc/LICENSE-MIT.txt": b"x"}), "duplicate")

# D2r-client pins the public dxbc-shader-translator; the translator's licences and
# corresponding source come from that exact commit.
with tempfile.TemporaryDirectory() as d:
    root = Path(d)
    metas = make_layout(root)
    exes = root / "exes"
    for exe in ("d2r-client.exe", "d2r-realm.exe", "dxbc-shader-translator.exe"):
        write(exes / exe, exe.encode())
    t = root / "dxbc-shader-translator"
    write(t / "Cargo.toml", "[workspace]\nmembers = [\"crates/d2r-shader\", \"crates/dxbc-shader-translator\"]\n")
    write(t / "Cargo.lock", "version = 4\n\n[[package]]\nname = \"gplcrate\"\nversion = \"0.5.2\"\n"
                            f"source = \"{REG}\"\nchecksum = \"{'cd' * 32}\"\n")
    write(t / "LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE Version 3\n")
    write(t / "LICENSE-MIT", "MIT\n")
    write(t / "NOTICES.md", "# Notices\n")
    write(t / "README.md", "readme\r\nwith CRLF\r\n")
    write(t / "rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.1\"\n")
    write(t / "SOURCE.json", "{}\n")
    for crate in ("d2r-shader", "dxbc-shader-translator"):
        write(t / f"crates/{crate}/Cargo.toml", f"[package]\nname = \"{crate}\"\n")
        write(t / f"crates/{crate}/src/lib.rs", f"// {crate}\n")
    git(t, "init", "-q")
    git(t, "add", "-A")
    git(t, "commit", "-q", "-m", "public")
    trev = subprocess.run(["git", "-C", str(t), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    write(t / "untracked.txt", "not in the commit\n")
    em = copy.deepcopy(metas["d2r-engine--dxbc-shader-translator"])
    for x in em["packages"]:
        if x["name"] in ("d2r-shader", "dxbc-shader-translator"):
            x["manifest_path"] = str(t / f"crates/{x['name']}/Cargo.toml")
            x["license"] = "MIT" if x["name"] == "d2r-shader" else "AGPL-3.0-or-later"
    em["workspace_root"] = str(t)
    pmetas = {k: v for k, v in metas.items() if not k.startswith("d2r-engine--")} | {"dxbc-shader-translator--dxbc-shader-translator": em}
    c = root / "d2r-client"
    write(c / "translator-source.toml", f"[translator]\nrepository = \"https://github.com/5andr0/dxbc-shader-translator\"\nrev = \"{trev}\"\n")
    git(c, "add", "-A")
    git(c, "commit", "-q", "-m", "pin")
    ptree = PL.Tree(root)
    check("public: translator program workspace", [p.workspace for p in PL.programs_for(ptree)],
          ["d2r-client", "d2r-client", "dxbc-shader-translator"])
    pm, pf = PL.generate(ptree, pmetas, exes)
    check("public: revision recorded", pm["revisions"].get("dxbc-shader-translator"), trev)
    pzb = pf["licenses/dxbc-shader-translator/dxbc-shader-translator-source.zip"]
    pz = zipfile.ZipFile(io.BytesIO(pzb))
    check("public zip: the whole commit, untracked files left out, git crates", zipnames(pzb), sorted([
        "dxbc-shader-translator/Cargo.toml", "dxbc-shader-translator/Cargo.lock", "dxbc-shader-translator/LICENSE",
        "dxbc-shader-translator/LICENSE-MIT", "dxbc-shader-translator/NOTICES.md", "dxbc-shader-translator/README.md",
        "dxbc-shader-translator/rust-toolchain.toml", "dxbc-shader-translator/SOURCE.json",
        "dxbc-shader-translator/crates/d2r-shader/Cargo.toml", "dxbc-shader-translator/crates/d2r-shader/src/lib.rs",
        "dxbc-shader-translator/crates/dxbc-shader-translator/Cargo.toml",
        "dxbc-shader-translator/crates/dxbc-shader-translator/src/lib.rs",
        "git/iridia-703d49f9da1f/LICENSE", "git/iridia-703d49f9da1f/iridia/Cargo.toml", "git/iridia-703d49f9da1f/iridia/src/lib.rs"]))
    check("public zip: committed bytes (CRLF kept, workspace manifest untrimmed)",
          (pz.read("dxbc-shader-translator/README.md"), pz.read("dxbc-shader-translator/Cargo.toml")),
          (b"readme\r\nwith CRLF\r\n", (t / "Cargo.toml").read_bytes()))
    pg = pf["licenses/dxbc-shader-translator/GPL-SOURCE.txt"].decode()
    check("public gpl: names the repository and commit", f"Source repository: https://github.com/5andr0/dxbc-shader-translator, commit {trev}" in pg, True)
    check("public gpl: own AGPL crate listed",
          ("dxbc-shader-translator 0.1.0 (AGPL-3.0-or-later)" in pg,
           "Section 13 of the GPLv3 and of the AGPLv3 permits this combination." in pg),
          (True, True))
    check("public gpl: MIT crate under its own licence", ("d2r-shader 0.1.0 (MIT)" in pg, "project licence" in pg), (True, False))
    check("public gpl: zip sha", f"(SHA-256 {sha(pzb)})" in pg, True)
    pb = pf["licenses/dxbc-shader-translator/BUILD.txt"].decode()
    check("public build: clone, checkout, locked build", (f"git checkout {trev}" in pb, "cargo build --locked --release" in pb), (True, True))
    check("public: deterministic", PL.generate(PL.Tree(root), copy.deepcopy(pmetas), exes)[1] == pf, True)
    check("public: stage matches its sources", PL.stage_problems(pm, dict(pm["revisions"]), {k: v["sha256"] for k, v in pm["programs"].items()}), [])
    check("public: a stage without the public revision is refused", PL.stage_problems({"revisions": {}}, {"dxbc-shader-translator": trev}, {}),
          [f"stage revision dxbc-shader-translator None != package {trev[:12]}"])
    write(t / "README.md", "changed\n")
    refused("public: dirty public checkout", lambda: PL.generate(PL.Tree(root), pmetas, exes), "dxbc-shader-translator has tracked changes")
    git(t, "checkout", "--", "README.md")
    write(t / "SOURCE.json", "{\"x\": 1}\n")
    git(t, "commit", "-q", "-am", "next")
    try:
        PL.translator_tree(t, trev)
    except ValueError as e:
        check("public: reject archive from another HEAD even with the pinned object available",
              str(e), "Translator checkout differs from pin")
    else:
        check("public: archive from another HEAD", "accepted", "refused")
    refused("public: HEAD is not the pin", lambda: PL.generate(PL.Tree(root), pmetas, exes), f"is not the pinned {trev[:12]}")
    import shutil
    shutil.rmtree(t, ignore_errors=True)
    if t.exists():
        subprocess.run(["cmd", "/c", "rmdir", "/s", "/q", str(t)], capture_output=True)
    refused("public: missing public checkout", lambda: PL.generate(PL.Tree(root), pmetas, exes), "dxbc-shader-translator is missing")

check("packager replaces the translator", "dxbc-shader-translator.exe" in PP.REPLACED, True)
print(f"{'FAILED ' + str(len(fails)) if fails else 'all passed'}")
sys.exit(1 if fails else 0)
