"""Package verified Windows x64 components into a release ZIP and SHA-256 on CI."""
from __future__ import annotations

import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from component_inventory import (GATEWAY_FILES, LAUNCHERS, RELEASE, REPOS, Refused, component_hashes, gate, layout,
                                 licences, package, require, server, server_release, unique_fields, verify_gateway,
                                 verify_server_members, verify_stages)
from gate_release import x64

FORBIDDEN_SUFFIXES = (".casc", ".mpq", ".pack", ".d12", ".png", ".dds", ".model", ".texture")


def resolve_version(root: Path, env: dict, client_sha: str) -> str:
    event = env.get("GITHUB_EVENT_NAME", "")
    if event == "push":
        version = env.get("VERSION", "")
        tag = env.get("GITHUB_REF_NAME", "")
        number = r"(?:0|[1-9][0-9]*)"
        pre = rf"(?:{number}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
        require(re.fullmatch(rf"{number}\.{number}\.{number}(?:-{pre}(?:\.{pre})*)?"
                             r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", version)
                and tag.removeprefix("v") == version
                and env.get("GITHUB_REF_TYPE", "tag") == "tag"
                and env.get("GITHUB_REF", f"refs/tags/{tag}") == f"refs/tags/{tag}", "Invalid version tag")
        ref = f"refs/tags/{tag}"
        if layout.git(root / "d2r-client", "show-ref", "--verify", "--hash", ref, check=False):
            require(layout.git(root / "d2r-client", "rev-parse", "--verify", ref + "^{commit}") == client_sha,
                    "Local tag points to another commit")
        return version
    if event == "workflow_dispatch":
        run_id = env.get("GITHUB_RUN_ID", "")
        require(re.fullmatch("[0-9]+", run_id), "Invalid dispatch run ID")
        return f"0.0.0-dispatch.{run_id}"
    raise Refused("Unsupported release event")


def check_sources(root: Path, env: dict) -> tuple[dict, dict]:
    for key in ("SERVER_REV", "GITHUB_SHA"):
        require(re.fullmatch("[0-9a-fA-F]{40}", env.get(key, "")), f"Invalid {key}")
    src = layout.sources("d2r-client", root)
    sources = layout.flat(src)
    require(not src["problems"] and set(src["repos"]) == REPOS
            and all(entry["pin_matches"] for name, entry in src["repos"].items() if name != "d2r-client")
            and sources["d2r-client"] == env["GITHUB_SHA"].lower(), "Dirty or mismatched release checkouts")
    for name in sorted(REPOS | {"d2-gateway"}):
        try:
            status = layout.git(root / name, "status", "--porcelain", "--untracked-files=all", check=True)
        except (RuntimeError, OSError):
            raise Refused("Cannot verify release checkout status") from None
        require(not status, "Dirty release checkout")
    return src, sources


def release(root: Path, env: dict) -> str:
    dist = root / "dist"
    require(not dist.exists(), "Expected a fresh dist directory")
    src, sources = check_sources(root, env)
    rev = sources["d2r-client"]
    version = resolve_version(root, env, rev)
    server_rev = env["SERVER_REV"].lower()

    base = root / "components"
    hashes = component_hashes(base, downloaded=True)
    build_record = json.loads((base / "build.json").read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    require(isinstance(build_record, dict)
            and build_record.keys() == {"job", "revisions", "d2_server", "server_release", "sha256"}
            and isinstance(build_record["job"], str) and re.fullmatch("[0-9]+", build_record["job"])
            and build_record["job"] == env.get("GITHUB_RUN_ID", build_record["job"]), "Wrong build record")
    gateway_rev = verify_gateway(root, hashes, env)
    require(build_record["revisions"] == sources | {"d2-gateway": gateway_rev}, "Build source revisions differ")
    expected_release = server_release(env.get("SERVER_TAG"), env.get("SERVER_SHA256"))
    require(build_record["server_release"] == expected_release, "Wrong server release")
    require(hashes == build_record["sha256"], "Component inventory or SHA-256 mismatch")

    for prog in licences.PROGRAMS:
        x64(base / RELEASE / prog.exe)
    client_bytes = (base / RELEASE / "d2r-client.exe").read_bytes()
    require(not gate.client_stack_problem(client_bytes), "Wrong client stack reserve")
    realm_bytes = (base / RELEASE / "d2r-realm.exe").read_bytes()
    translator_bytes = (base / RELEASE / "dxbc-shader-translator.exe").read_bytes()

    translator_check = package.translator_source_check(root, sources)
    require(bool(translator_check) and not translator_check["diverged"], "Translator source diverges from engine")

    client_stage, server_record = verify_stages(root, sources, server_rev, hashes)
    verify_server_members(hashes, env)
    server_dir = base / "d2-server-stage"
    public_server = package.public_server_record(server_dir, server_record)
    expected_server = server.build_record(server_dir, server_record) | {"stage": server_dir.name}
    require(json.dumps(build_record["d2_server"], sort_keys=True) == json.dumps(expected_server, sort_keys=True)
            and expected_server["stage_json_sha256"] == hashes[f"d2-server-stage/{server.STAGE_JSON}"],
            "Wrong server build record")
    server_exe_path = server_dir / server.EXE
    x64(server_exe_path)
    server_bytes = server_exe_path.read_bytes()

    runtime = base / "runtime"
    dxc_pins = licences.dxc_pins()
    for name in licences.DXC_FILES:
        x64(runtime / name)
    dxc_files = {name: (runtime / name).read_bytes() for name in dxc_pins}
    licences.verify_dxc(dxc_files)

    gateway_exe_path = runtime / package.GATEWAY_EXE
    x64(gateway_exe_path)
    try:
        gateway_files = package.gateway.load(runtime, gateway_rev, hashes[f"runtime/{package.GATEWAY_EXE}"],
                                             client=root / "d2r-client")
        gateway_meta = package.gateway_metadata(gateway_rev, hashes[f"runtime/{package.GATEWAY_EXE}"])
    except ValueError:
        raise Refused("Invalid gateway inputs") from None

    try:
        play_bytes = package.launcher_bytes(package.PLAY_CMD)
        ids_bytes = package.launcher_bytes(package.IDS_CMD)
        ids_sh_bytes = package.launcher_bytes(package.IDS_SH)
        presets = package.realm_presets()
        for name, data in ({package.PLAY_CMD: play_bytes, package.IDS_CMD: ids_bytes, package.IDS_SH: ids_sh_bytes} | presets).items():
            require(package.gateway.regular(package.launcher_path(name, root / "d2r-client")) == data
                    and (runtime / name).read_bytes() == data, "Wrong launcher input")
            package.privacy.check_binary(name, data)
    except (OSError, ValueError, SystemExit, package.privacy.PrivacyError):
        raise Refused("Invalid launcher input") from None

    _, client_licences = licences.load_stage(base / "licence-stage")
    _, _, server_licences = server.load_stage(server_dir, server_rev)
    all_licences = client_licences | server_licences
    all_licences["licenses/DXC.txt"] = licences.dxc_package_note(dxc_files)
    require(all_licences.keys() == package.inventory.CLIENT_FILES | package.inventory.SERVER_FILES,
            "Incomplete licence inventory")

    saves_dir = base / "saves"
    try:
        save_files = package.save_entries(saves_dir)
        save_hashes = package.roster.verified_hashes(saves_dir, save_files)
    except (OSError, ValueError, SystemExit):
        raise Refused("Invalid or unreviewed release roster") from None
    require(all(hashes[f"saves/{name}"] == digest for name, digest in save_hashes.items()),
            "Release roster changed during staging")
    for name, data in save_files.items():
        try:
            package.privacy.check_binary(name, data)
        except package.privacy.PrivacyError as exc:
            raise Refused(str(exc)) from None

    server_lines = server.manifest_lines(server_record)
    gateway_line = f"source d2-gateway {gateway_rev}"
    manifest_bytes = "".join(
        f"{line}\n" for line in [
            f"revision {rev}",
            f"client-sha256 {package.sha(client_bytes)}",
            *layout.manifest_lines(src),
            *server_lines,
            gateway_line,
        ]
    ).encode("utf-8")

    build_meta = {
        "client_tree": rev,
        "client_sha256": package.sha(client_bytes),
        "launcher_revision": rev[:9],
        "launcher_sha256": package.sha(realm_bytes),
        "play_cmd_sha256": package.sha(play_bytes),
        "save_sha256": save_hashes,
        "checked_window": True,
        "built_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "translator_sha256": package.sha(translator_bytes),
        "translator_source_check": translator_check,
        "zip_number": version,
        "release_gate": {"status": "local"},
        "sources": sources,
        "source_pins": {k: e["pin"] for k, e in src["repos"].items() if e.get("pin")},
        "realm_presets": {k: package.sha(v) for k, v in presets.items()},
        "d2_server": public_server,
        **gateway_meta,
        "notice_links": package.notice_links(sources, public_server["sources"], all_licences.__getitem__),
        "licences": {
            "stage_json_sha256": hashes[f"licence-stage/{licences.STAGE_JSON}"],
            "files": len(all_licences),
        },
    }
    build_json_bytes = (json.dumps(build_meta, indent=2) + "\n").encode("utf-8")

    entries = {
        "d2r-client.exe": client_bytes,
        "d2r-realm.exe": realm_bytes,
        "dxbc-shader-translator.exe": translator_bytes,
        server.EXE: server_bytes,
        "d2r-realm.manifest": manifest_bytes,
        "BUILD.json": build_json_bytes,
        package.PLAY_CMD: play_bytes,
        package.IDS_CMD: ids_bytes,
        package.IDS_SH: ids_sh_bytes,
        **gateway_files,
        **presets,
        **dict(sorted(save_files.items())),
        **dxc_files,
        **dict(sorted(all_licences.items())),
    }
    expected_entries = (
        package.REPLACED | {package.PLAY_CMD, package.IDS_CMD, package.IDS_SH, *package.PRESET_NAMES, *package.roster.archive_hashes()}
        | dxc_pins.keys() | package.inventory.CLIENT_FILES | package.inventory.SERVER_FILES
    )
    require(entries.keys() == expected_entries
            and len({name.lower() for name in entries}) == len(entries), "Unexpected package entries")
    for name in entries:
        low = name.lower()
        require(not low.endswith(FORBIDDEN_SUFFIXES) and low.rsplit("/", 1)[-1] != "dxil.dll",
                "Forbidden package entry")

    for exe in ("d2r-client.exe", "d2r-realm.exe", "dxbc-shader-translator.exe", server.EXE, package.GATEWAY_EXE):
        try:
            package.privacy.check_binary(exe, entries[exe])
        except package.privacy.PrivacyError as exc:
            raise Refused(str(exc)) from None

    archive_name = f"d2r-client-{version}-windows-x64.zip"
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        work = Path(tmp)
        ready = work / "ready"
        ready.mkdir()
        archive = ready / archive_name
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for member, data in entries.items():
                z.writestr(member, data)
        with zipfile.ZipFile(archive) as z:
            require(z.namelist() == list(entries) and not z.comment
                    and not any(info.extra or info.comment for info in z.infolist()),
                    "Unexpected ZIP structure")
            require(z.testzip() is None, "ZIP CRC failure")
            try:
                package.roster.verify_archive(z)
            except ValueError:
                raise Refused("Unreviewed packaged roster") from None
            for member, data in entries.items():
                with z.open(member) as stream:
                    require(hashlib.file_digest(stream, "sha256").hexdigest() == package.sha(data),
                            "Packaged member differs")
        digest = gate.sha256(archive)
        (ready / f"{archive_name}.sha256").write_bytes(f"{digest}  {archive_name}\n".encode("ascii"))
        ready.rename(dist)

    print(f"{archive_name}  sha256 {digest}")
    return version


def main() -> int:
    try:
        version = release(Path.cwd(), os.environ)
    except Refused as exc:
        print(f"Release packaging refused: {exc}", file=sys.stderr)
        return 1
    except (Exception, SystemExit):
        print("Release packaging refused: invalid or unreadable inputs", file=sys.stderr)
        return 1
    output = os.environ.get("GITHUB_OUTPUT")
    if output:
        with open(output, "a", encoding="utf-8") as file:
            print(f"package_version={version}", file=file)
    return 0


if __name__ == "__main__":
    sys.exit(main())
