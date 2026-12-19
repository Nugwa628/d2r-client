"""Validate hosted Windows components before upload and again after download, without running binaries."""
from __future__ import annotations

import datetime
import json
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fetch_dxc

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import package_playtest as package

layout, licences, server, gate = package.LAYOUT, package.PL, package.PS, package.GATE
REPOS = {"d2r-client", "d2r-engine", "d2-proto", "casc-reader-rs", "dxbc-shader-translator"}
RELEASE = f"target/{licences.TRIPLE}/release"
LAUNCHERS = (package.PLAY_CMD, package.IDS_CMD, package.IDS_SH, *package.PRESET_NAMES)
GATEWAY_FILES = (package.GATEWAY_EXE, package.GATEWAY_NOTICE)
CLIENT_FILES = package.inventory.CLIENT_FILES
SERVER_FILES = package.inventory.SERVER_FILES
SERVER_MEMBERS = {server.EXE, server.REVISION, server.STAGE_JSON, *SERVER_FILES}
SERVER_REPOS = {server.SERVER_REPO, *server.PINNED}


class Refused(Exception):
    """Only fixed diagnostics, never child output, profile contents or runner settings."""


def require(ok, message):
    if not ok:
        raise Refused(message)


def unique_fields(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "Duplicate release metadata field")
    return obj


def check_timestamp(value):
    require(isinstance(value, str) and re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:Z|\+00:00)", value),
        "Expected a UTC build timestamp")
    try:
        datetime.datetime.fromisoformat(value)
    except ValueError:
        raise Refused("Invalid UTC build timestamp") from None


def inventory(base: Path, expected: set[str], *, downloaded: bool) -> set[str]:
    # A Windows extractor may retain the lower-case DXC directory. Accept only
    # that complete alternative, and keep the actual names for build.json.
    alternate = expected
    if downloaded and sys.platform == "win32":
        alternate = {name.replace("runtime/licenses/DXC/", "runtime/licenses/dxc/") for name in expected}
    try:
        found = package.inventory.scan(base, expected | alternate)
    except package.inventory.InventoryError as e:
        raise Refused(str(e)) from None
    require(found == expected or found == alternate, "Missing component file")
    return found


def read_record(path: Path, fields: set[str], names: frozenset[str]) -> dict:
    record = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    require(isinstance(record, dict) and record.keys() == fields, "Unexpected stage fields")
    require(isinstance(record["files"], dict) and record["files"].keys() == names, "Wrong licence file list")
    return record


def positive(value):
    return type(value) is int and value > 0


def client_record(root: Path, path: Path, sources: dict, binaries: dict):
    record = read_record(path / licences.STAGE_JSON, {"schema", "revisions", "dirty", "programs", "files"},
                         CLIENT_FILES)
    require(record["schema"] == licences.SCHEMA, "Wrong licence stage schema")
    # The collector records only linked forks. The layout also tracks CASC and all lockfile pins.
    required = {*licences.OWN_REPOS, licences.TRANSLATOR_REPO}
    revisions = record["revisions"]
    require(isinstance(revisions, dict) and required <= revisions.keys()
            and revisions.keys() <= required | {k for k in sources if k.startswith("fork/")}
            and record["dirty"] == [], "Unexpected licence revisions or dirty tree")
    programs = record["programs"]
    require(isinstance(programs, dict) and programs.keys() == binaries.keys(), "Unexpected licence programs")
    for prog in licences.programs_for(licences.Tree(root)):
        entry = programs[prog.exe]
        require(isinstance(entry, dict) and positive(entry.get("crates"))
                and entry == {"workspace": prog.workspace, "package": prog.package, "features": list(prog.features),
                              "crates": entry["crates"], "sha256": binaries[prog.exe]}, "Wrong program metadata")
    manifest, files = licences.load_stage(path)
    require(manifest == record and not licences.stage_problems(manifest, sources, binaries), "Wrong licence stage")
    return manifest, files


def server_record(path: Path, rev: str) -> tuple[dict, dict]:
    record = read_record(path / server.STAGE_JSON,
                         {"schema", "revision", "built_utc", "exe", "sources", "crates", "files"}, SERVER_FILES)
    require(record["schema"] == server.SCHEMA, "Wrong server stage schema")
    exe = record["exe"]
    require(isinstance(exe, dict) and exe.keys() == {"name", "bytes", "sha256", "release_copy"}
            and exe["name"] == exe["release_copy"] == server.EXE and positive(exe["bytes"])
            and positive(record["crates"]), "Wrong server executable metadata")
    require(isinstance(record["sources"], dict) and record["sources"].keys() == SERVER_REPOS
            and record["revision"] == rev and re.fullmatch("[0-9a-f]{40}", rev), "Wrong server sources")
    check_timestamp(record["built_utc"])
    require((path / server.REVISION).read_bytes() == f"{rev} {record['built_utc']}\n".encode("ascii"),
            "Noncanonical server revision or timestamp")
    verified, _, files = server.load_stage(path, rev)
    require(verified == record, "Server stage changed")
    return verified, files


def component_hash(path: Path) -> str:
    """Bind the component digest to the exact executable bytes checked for private literals."""
    if path.suffix.lower() != ".exe":
        return gate.sha256(path)
    data = path.read_bytes()
    try:
        package.privacy.check_binary(path.name, data)
    except package.privacy.PrivacyError as e:
        raise Refused(str(e)) from None
    return package.sha(data)


def component_hashes(base: Path, *, downloaded: bool) -> dict:
    """Scan all paths before opening any, including the downloaded build record."""
    dxc = licences.dxc_pins()
    require(dict(fetch_dxc.MEMBERS.values()) == dxc, "DXC download and packaging pins differ")
    expected = {f"{RELEASE}/{p.exe}" for p in licences.PROGRAMS}
    expected.update(f"runtime/{name}" for name in (*dxc, *LAUNCHERS, *GATEWAY_FILES))
    expected.update(f"licence-stage/{name}" for name in (licences.STAGE_JSON, *CLIENT_FILES))
    expected.update(f"d2-server-stage/{name}" for name in SERVER_MEMBERS)
    expected.update(f"saves/{name}" for name in package.roster.archive_hashes())
    if downloaded:
        expected.add("build.json")
    found = inventory(base, expected, downloaded=downloaded)
    return {name: component_hash(base / name) for name in sorted(found) if name != "build.json"}


def verify_gateway(root: Path, hashes: dict, env: dict) -> str:
    """Bind the runtime files to the pinned checkout and the compiler step's independent digest."""
    rev = layout.head(root / "d2-gateway")
    digest = hashes[f"runtime/{package.GATEWAY_EXE}"]
    require(rev and digest == env.get("GATEWAY_SHA256"), "Missing or mismatched gateway build")
    try:
        files = package.gateway.load(root / "components/runtime", rev, digest)
    except ValueError:
        raise Refused("Invalid gateway inputs") from None
    require(all(package.sha(files[name]) == hashes[f"runtime/{name}"] for name in GATEWAY_FILES)
            and files[package.GATEWAY_NOTICE] == (root / "d2-gateway/NOTICE.md").read_bytes(),
            "Gateway files changed or notice differs from source")
    return rev


def verify_stages(root: Path, sources: dict, server_rev: str, hashes: dict) -> tuple[dict, dict]:
    base = root / "components"
    binaries = {p.exe: hashes[f"{RELEASE}/{p.exe}"] for p in licences.PROGRAMS}
    client, files = client_record(root, base / "licence-stage", sources, binaries)
    server_dir = base / "d2-server-stage"
    verified, server_files = server_record(server_dir, server_rev)
    try:
        package.inventory.verify_licences(root, licences, server, client, files, verified, server_files)
    except package.inventory.InventoryError as e:
        raise Refused(str(e)) from None
    for folder, record in (("licence-stage", client), ("d2-server-stage", verified)):
        require(all(hashes[f"{folder}/{name}"] == digest for name, digest in record["files"].items()),
                "Licence files changed during staging")
    require(verified["exe"]["sha256"] == hashes[f"d2-server-stage/{server.EXE}"], "Server executable changed")
    runtime = base / "runtime"
    licences.verify_dxc({name: (runtime / name).read_bytes() for name in licences.dxc_pins()})
    for name in LAUNCHERS:
        require((runtime / name).read_bytes() == package.launcher_bytes(name), "Wrong launcher input")
    saves_dir = base / "saves"
    try:
        save_files = package.save_entries(saves_dir)
        save_hashes = package.roster.verified_hashes(saves_dir, save_files)
    except (OSError, ValueError, SystemExit):
        raise Refused("Invalid or unreviewed release roster") from None
    require(all(hashes[f"saves/{name}"] == digest for name, digest in save_hashes.items()),
            "Release roster changed during staging")
    return client, verified


def server_release(tag: str, digest: str) -> dict:
    require(isinstance(tag, str) and re.fullmatch(r"v[A-Za-z0-9][A-Za-z0-9.+-]*", tag)
            and isinstance(digest, str) and re.fullmatch("[0-9a-fA-F]{64}", digest), "Invalid server release")
    return {"tag": tag, "sha256": digest.lower()}


def verify_server_members(hashes: dict, env: dict):
    """Compare the exact inventory snapshot with windows-server.ps1's independent step output."""
    rows = "".join(f"{hashes['d2-server-stage/' + name]}  {name}\n" for name in sorted(SERVER_MEMBERS))
    require(env.get("SERVER_MEMBERS_SHA256") == package.sha(rows.encode("ascii")),
            "Missing or mismatched reviewed server members digest")


def stage(root: Path, env: dict):
    base = root / "components"
    hashes = component_hashes(base, downloaded=False)
    src = layout.sources(root=root)
    sources = layout.flat(src)
    require(not src["problems"] and src["repos"].keys() == REPOS and src["forks"].keys() <= set(layout.FORKS) | {"bnet-crypt-vm"}
            and all(re.fullmatch("[0-9a-f]{40}", value) for value in sources.values())
            and sources["d2r-client"] == env["GITHUB_SHA"], "Wrong source revisions")
    require(re.fullmatch("[0-9]+", env["GITHUB_RUN_ID"]), "Invalid build inputs")
    release = server_release(env["SERVER_TAG"], env["SERVER_SHA256"])
    _, verified = verify_stages(root, sources, env["SERVER_REV"], hashes)
    verify_server_members(hashes, env)
    server_dir = base / "d2-server-stage"

    build = {"job": env["GITHUB_RUN_ID"], "revisions": sources | {"d2-gateway": verify_gateway(root, hashes, env)},
             "d2_server": server.build_record(server_dir, verified) | {"stage": server_dir.name},
             "server_release": release,
             "sha256": hashes}
    require(build["d2_server"]["stage_json_sha256"] == hashes[f"d2-server-stage/{server.STAGE_JSON}"],
            "Server manifest changed during staging")
    with (base / "build.json").open("x", encoding="utf-8") as file:
        file.write(json.dumps(build, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    try:
        stage(Path.cwd(), os.environ)
    except Refused as e:
        sys.exit(f"Component upload refused: {e}")
    except (Exception, SystemExit):
        # Stage loader exceptions may contain arbitrary manifest values and local paths.
        sys.exit("Component upload refused: invalid or unreadable inputs")
