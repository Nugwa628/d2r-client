"""Verify a hosted build, run the real gate and hand off only its checked Windows x64 release."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import struct
import subprocess
import sys
import tempfile
from typing import NamedTuple
import zipfile

CLIENT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from component_inventory import (GATEWAY_FILES, LAUNCHERS, RELEASE, REPOS, Refused, check_timestamp, component_hashes, gate,
                                 layout, licences, package, require, server, server_release, unique_fields,
                                 verify_gateway, verify_server_members, verify_stages)

roster = package.roster
LEGS = "sfab"


def release_sources(root: Path, env: dict) -> dict:
    version, tag = env["VERSION"], env["GITHUB_REF_NAME"]
    number = r"(?:0|[1-9][0-9]*)"
    pre = rf"(?:{number}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
    require(re.fullmatch(rf"{number}\.{number}\.{number}(?:-{pre}(?:\.{pre})*)?"
                         r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", version)
            and tag.removeprefix("v") == version
            and env.get("GITHUB_REF_TYPE", "tag") == "tag"
            and env.get("GITHUB_REF", f"refs/tags/{tag}") == f"refs/tags/{tag}", "Invalid version tag")
    for key in ("SERVER_REV", "GITHUB_SHA"):
        require(re.fullmatch("[0-9a-fA-F]{40}", env[key]), f"Invalid {key}")
    src = layout.sources("d2r-client", root)
    revisions = layout.flat(src)
    require(not src["problems"] and set(src["repos"]) == REPOS
            and all(entry["pin_matches"] for name, entry in src["repos"].items() if name != "d2r-client")
            and revisions["d2r-client"] == env["GITHUB_SHA"].lower(), "Dirty or mismatched release checkouts")
    # The development layout's tracked-only status is best effort. CI needs a clean, readable checkout.
    for name in sorted(REPOS | {"d2-gateway"}):
        try:
            status = layout.git(root / name, "status", "--porcelain", "--untracked-files=all", check=True)
        except (RuntimeError, OSError):
            raise Refused("Cannot verify release checkout status") from None
        require(not status, "Dirty release checkout")
    # checkout by SHA can omit tags. Peel a local annotated tag when present.
    ref = f"refs/tags/{tag}"
    if layout.git(root / "d2r-client", "show-ref", "--verify", "--hash", ref, check=False):
        require(layout.git(root / "d2r-client", "rev-parse", "--verify", ref + "^{commit}") == revisions["d2r-client"],
                "Local tag points to another commit")
    return src


def x64(path: Path):
    with path.open("rb") as f:
        header = f.read(64)
        require(len(header) == 64 and header[:2] == b"MZ", "Missing DOS header")
        f.seek(int.from_bytes(header[60:], "little"))
        pe = f.read(26)
        # IMAGE_FILE_MACHINE_AMD64 and PE32+ (also reject ARM64 and PE32).
        require(pe[:6] == b"PE\0\0\x64\x86" and pe[24:] == b"\x0b\x02", "Expected an x64 PE32+ binary")


class Components(NamedTuple):
    shipped: dict
    server_lines: list[str]
    public_server: dict
    licence_record: dict
    gateway_rev: str
    # public_server normalizes UTC offsets. Leg s reports the original REVISION spelling.
    server_built_utc: str = ""


def verify_components(root: Path, revisions: dict, server_rev: str) -> Components:
    """Capture verified digests and public metadata before running either child."""
    base = root / "components"
    hashes = component_hashes(base, downloaded=True)
    build = json.loads((base / "build.json").read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    require(isinstance(build, dict) and build.keys() == {"job", "revisions", "d2_server", "server_release", "sha256"}
            and isinstance(build["job"], str) and re.fullmatch("[0-9]+", build["job"])
            and build["job"] == os.environ.get("GITHUB_RUN_ID", build["job"]), "Wrong build record")
    gateway_rev = verify_gateway(root, hashes, os.environ)
    require(build["revisions"] == revisions | {"d2-gateway": gateway_rev}, "Build source revisions differ")
    release = build["server_release"]
    require(isinstance(release, dict), "Wrong server release")
    expected_release = server_release(os.environ.get("SERVER_TAG"), os.environ.get("SERVER_SHA256"))
    require(release == expected_release, "Wrong server release")
    require(hashes == build["sha256"], "Component inventory or SHA-256 mismatch")

    binaries = {p.exe: hashes[f"{RELEASE}/{p.exe}"] for p in licences.PROGRAMS}
    for name in binaries:
        x64(base / RELEASE / name)
    stage, record = verify_stages(root, revisions, server_rev, hashes)
    verify_server_members(hashes, os.environ)
    server_dir = base / "d2-server-stage"
    public_server = package.public_server_record(server_dir, record)
    expected = server.build_record(server_dir, record) | {"stage": server_dir.name}
    require(json.dumps(build["d2_server"], sort_keys=True) == json.dumps(expected, sort_keys=True)
            and expected["stage_json_sha256"] == hashes[f"d2-server-stage/{server.STAGE_JSON}"],
            "Wrong server build record")
    x64(server_dir / server.EXE)

    runtime = base / "runtime"
    dxc = licences.dxc_pins()
    for name in licences.DXC_FILES:
        x64(runtime / name)
    launchers = {name: gate.sha256(package.launcher_path(name, root / "d2r-client")) for name in LAUNCHERS}
    gateway = {name: hashes[f"runtime/{name}"] for name in GATEWAY_FILES}
    # Windows may retain a lower-case dxc directory on extraction. Canonicalize ZIP names.
    actual = {name.removeprefix("runtime/").lower(): h for name, h in hashes.items() if name.startswith("runtime/")}
    require(len(actual) == sum(name.startswith("runtime/") for name in hashes)
            and actual == {name.lower(): h for name, h in (dxc | launchers | gateway).items()},
            "Runtime differs from pinned inputs")
    shipped = binaries | {server.EXE: expected["sha256"]} | gateway | launchers | dxc | stage["files"] | record["files"]
    licence_record = {"stage_json_sha256": hashes[f"licence-stage/{licences.STAGE_JSON}"],
                      "files": len(stage["files"]) + len(record["files"])}
    return Components(shipped, server.manifest_lines(record), public_server, licence_record, gateway_rev, record["built_utc"])


def runner_path(root: Path, env: dict, key: str, directory=False) -> Path:
    path = Path(env.get(key, ""))
    require(path.is_absolute() and not path.resolve().is_relative_to(root)
            and (path.is_dir() if directory else path.is_file()), f"Missing or invalid runner-local {key}")
    return path


def run_script(work: Path, script: str, *args, capture_stdout=False):
    # Never relay the gate's diagnostics or the launcher's smoke output to Actions.
    with (work / f"{script}.log").open("wb") as log:
        result = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", CLIENT / "scripts" / script, *args],
                                stdout=subprocess.PIPE if capture_stdout else log,
                                stderr=log if capture_stdout else subprocess.STDOUT, stdin=subprocess.DEVNULL)
    require(result.returncode == 0, f"{script} failed (exit {result.returncode})")
    return result.stdout


def run_packager(work: Path, *args) -> str:
    # Keep the checked digest in memory, independent of both mutable package files and the log.
    output = run_script(work, "package_playtest.py", *args, "--ci-checked-sha256", capture_stdout=True)
    match = re.fullmatch(rb"([0-9a-f]{64})\r?\n", output) if isinstance(output, bytes) else None
    if not match:
        raise Refused("Missing or invalid checked package digest")
    return match[1].decode("ascii")


def verify_verdict(out: Path, sources: dict, components: Components, server_dir: Path):
    rev = sources["d2r-client"]
    shipped, expected = components.shipped, components.public_server
    ok, _ = gate.check(rev, shipped["d2r-client.exe"], out, shipped[server.EXE], expected["revision"],
                       dxcompiler_sha=shipped["dxcompiler.dll"], gateway_rev=components.gateway_rev,
                       gateway_sha=shipped[package.GATEWAY_EXE])
    require(ok, "Missing or failed gate verdict for this client, server, gateway and compiler")
    verdict = json.loads((out / rev / "verdict.json").read_bytes(), object_pairs_hook=unique_fields)
    leg = verdict.get("server")
    revision_line = f"{expected['revision']} {components.server_built_utc}\n".encode("ascii")
    require(isinstance(leg, dict) and leg.get("result") == "pass"
            and leg.get("built_utc") == components.server_built_utc
            and (server_dir / server.REVISION).read_bytes() == revision_line
            and gate.sha256(server_dir / server.STAGE_JSON) == expected["stage_json_sha256"]
            and all(leg.get(key) == expected[key] for key in ("stage_json_sha256", "revision", "sha256", "sources", "bytes")),
            "Different gated server stage")
    require(verdict.get("schema") == gate.SCHEMA and verdict.get("commit") == rev and verdict.get("result") == "pass"
            and not verdict.get("dirty_tree") and verdict.get("legs") == LEGS and verdict.get("sources") == sources
            and verdict.get("client_sha256") == shipped["d2r-client.exe"]
            and verdict.get("realm_sha256") == shipped["d2r-realm.exe"]
            and verdict.get("dxcompiler_sha256") == shipped["dxcompiler.dll"]
            and verdict.get("gateway_rev") == components.gateway_rev
            and verdict.get("gateway_sha256") == shipped[package.GATEWAY_EXE]
            and verdict.get("translator_sha256") == shipped["dxbc-shader-translator.exe"],
            "Incomplete gate or different gated build")


def verify_metadata(z: zipfile.ZipFile, version: str, src: dict, components: Components):
    shipped = components.shipped
    sources = layout.flat(src)
    rev = sources["d2r-client"]
    lines = [f"revision {rev}", f"client-sha256 {shipped['d2r-client.exe']}",
             *layout.manifest_lines(src), *components.server_lines, f"source d2-gateway {components.gateway_rev}"]
    require(z.read("d2r-realm.manifest") == ("\n".join(lines) + "\n").encode(), "Wrong launcher manifest")

    build = json.loads(z.read("BUILD.json").decode("utf-8"), object_pairs_hook=unique_fields)
    require(isinstance(build, dict), "Wrong release metadata")
    # The packager chooses only its own creation time. Everything else is fixed by preflight.
    check_timestamp(build.pop("built_utc", None))
    expected = {
        "client_tree": rev,
        **package.gateway_metadata(components.gateway_rev, shipped[package.GATEWAY_EXE]),
        "client_sha256": shipped["d2r-client.exe"],
        "launcher_revision": rev[:9],
        "launcher_sha256": shipped["d2r-realm.exe"],
        "play_cmd_sha256": shipped[package.PLAY_CMD],
        "save_sha256": {k: v for k, v in shipped.items() if k.endswith(".d2s")},
        "checked_window": True,
        "translator_sha256": shipped["dxbc-shader-translator.exe"],
        "translator_source_check": {"public": sources[licences.TRANSLATOR_REPO],
                                    "engine": sources["d2r-engine"], "diverged": []},
        "zip_number": version,
        "release_gate": {"status": "pass"},
        "sources": sources,
        "source_pins": {k: e["pin"] for k, e in src["repos"].items() if e.get("pin")},
        "realm_presets": {k: shipped[k] for k in package.PRESET_NAMES},
        "d2_server": components.public_server,
        "notice_links": package.notice_links(sources, components.public_server["sources"], z.read),
        "licences": components.licence_record,
    }
    # Compare JSON types too (in Python, True == 1).
    require(json.dumps(build, sort_keys=True) == json.dumps(expected, sort_keys=True), "Wrong release metadata")


def package_receipt(archive: Path, version: str, sources: dict, count: int) -> tuple[int, str]:
    """Read the packager's pre-smoke digest from the matching private sidecar."""
    sidecar = archive.with_suffix(".json")
    try:
        for path in (archive, sidecar):
            info = path.lstat()
            require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                    and not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                    "Invalid package output file")
        meta = json.loads(sidecar.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    except (OSError, ValueError):
        raise Refused("Missing or unreadable package sidecar") from None
    require(isinstance(meta, dict) and meta.get("archive") == archive.name
            and meta.get("revision") == sources["d2r-client"] and meta.get("zip_number") == version
            and meta.get("sources") == sources and meta.get("release_gate") == {"status": "pass"}
            and meta.get("save_sha256") == roster.archive_hashes()
            and type(meta.get("file_count")) is int and meta["file_count"] == count
            and type(meta.get("launcher_check_exit")) is int and meta["launcher_check_exit"] == 0
            and meta.get("launcher_unreported_sources") == []
            and type(meta.get("bytes")) is int and meta["bytes"] > 0
            and isinstance(meta.get("sha256"), str) and re.fullmatch("[0-9a-f]{64}", meta["sha256"]),
            "Invalid package sidecar")
    return meta["bytes"], meta["sha256"]


def publish(work: Path, dist: Path, version: str, src: dict, components: Components, checked_digest: str):
    shipped = components.shipped
    name = f"d2r-client-{version}-windows-x64.zip"
    archives = list((work / "package").glob("*.zip"))
    require(len(archives) == 1 and archives[0].name == name, "Unexpected package archive")
    archive = archives[0]
    entries = set(shipped) | {"d2r-realm.manifest", "BUILD.json"}
    size, digest = package_receipt(archive, version, layout.flat(src), len(entries))
    require(digest == checked_digest, "Package sidecar differs from checked package digest")
    with zipfile.ZipFile(archive) as z:
        require(len(z.infolist()) == len(entries) and set(z.namelist()) == entries, "Unexpected ZIP contents")
        try:
            roster.verify_archive(z)
        except ValueError:
            raise Refused("Unreviewed packaged roster") from None
        for member, member_digest in shipped.items():
            with z.open(member) as f:
                require(hashlib.file_digest(f, "sha256").hexdigest() == member_digest, "Packaged component differs")
        verify_metadata(z, version, src, components)
    # Both files become visible together. Never merge with stale output.
    ready = work / "ready"
    ready.mkdir()
    candidate = archive.rename(ready / name)
    # ZIP readers tolerate changed headers, comments and suffixes. Check the
    # actual bytes being handed off before making the directory visible.
    require(candidate.stat().st_size == size and gate.sha256(candidate) == checked_digest,
            "ZIP differs from checked package or sidecar")
    (ready / (name + ".sha256")).write_bytes(f"{checked_digest}  {name}\n".encode("ascii"))
    ready.rename(dist)


def release(root: Path):
    env = os.environ
    require(not (root / "dist").exists(), "Expected a fresh job directory")
    print("Checking tag, checkouts, runner inputs and component hashes", flush=True)
    src = release_sources(root, env)
    sources = layout.flat(src)
    profile = runner_path(root, env, "D2R_GATE_PROFILE")
    require(runner_path(root, env, "D2R_GPU_RUN_PY") == layout.path("gpu_run"), "Unexpected GPU runner")
    saves = runner_path(root, env, "D2R_RELEASE_SAVES", directory=True)
    host = env.get("D2R_GATE_HOST", "")
    require(host.strip(), "Missing D2R_GATE_HOST")
    server_rev = env["SERVER_REV"].lower()
    components = verify_components(root, sources, server_rev)
    shipped = components.shipped
    try:
        shipped.update(roster.verified_hashes(saves, package.save_entries(saves)))
    except (OSError, SystemExit, ValueError):
        raise Refused("Invalid or unreviewed release roster") from None
    base = root / "components"
    runtime = base / "runtime"
    common = ["--worktree", root, "--target-dir", base / "target",
              "--server-stage", base / "d2-server-stage", "--server-rev", server_rev,
              "--companions", runtime, "--gateway-rev", components.gateway_rev,
              "--gateway-sha256", shipped[package.GATEWAY_EXE]]
    with tempfile.TemporaryDirectory(dir=root, ignore_cleanup_errors=True) as tmp:
        work = Path(tmp)
        out = work / "gate"
        template = work / "template.zip"
        with zipfile.ZipFile(template, "w") as z:
            for name in licences.dxc_pins():
                z.write(runtime / name, name)
        print("Running server, front end and both all-act gate legs", flush=True)
        run_script(work, "release_gate.py", "run", *common, "--skip-build", "--legs", LEGS,
                   "--realm-host", host, "--profile", profile, "--out-root", out)
        verify_verdict(out, sources, components, base / "d2-server-stage")
        print("Packaging and checking the gated release", flush=True)
        digest = run_packager(work, env["VERSION"], template, env["GITHUB_REF_NAME"], *common,
                              "--saves", saves, "--licences", base / "licence-stage", "--gate-root", out,
                              "--out", work / "package")
        publish(work, root / "dist", env["VERSION"], src, components, digest)


def main():
    try:
        root = Path(sys.argv[1]).resolve()
        require(sys.platform == "win32" and struct.calcsize("P") == 8 and platform.machine().lower() in ("amd64", "x86_64"),
                "Requires Windows x64 and 64-bit Python")
        require(root == Path.cwd().resolve() and root / "d2r-client" == CLIENT, "Run from the fresh release layout")
        release(root)
        return 0
    except Refused as e:
        print(f"Release refused: {e}", file=sys.stderr)
    except (Exception, SystemExit):
        print("Release refused: invalid or missing inputs, failed validation or I/O error", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
