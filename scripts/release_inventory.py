"""Reviewed Windows licence paths shared by hosted staging and local packaging."""
from __future__ import annotations

import io
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import tarfile
import tomllib
import zipfile
import zlib


# Keep independent of the stage producers and their manifests. Review new
# dependency notices here before they can enter a release.
CLIENT_FILES = frozenset({
    "licenses/DXC.txt",
    "licenses/LICENSE.txt",
    "licenses/MPL-2.0-SOURCE.txt",
    "licenses/README.txt",
    "licenses/crate-licences.txt",
    "licenses/crates/d2r-client.exe.txt",
    "licenses/crates/d2r-realm.exe.txt",
    "licenses/crates/dxbc-shader-translator.exe.txt",
    "licenses/dxbc-shader-translator/BUILD.txt",
    "licenses/dxbc-shader-translator/GPL-SOURCE.txt",
    "licenses/dxbc-shader-translator/dxbc-shader-translator-source.zip",
    "licenses/notices/THIRD-PARTY-SOURCES.txt",
    "licenses/notices/d2-proto/NOTICE.md",
    "licenses/notices/d2r-client/NOTICE.md",
    "licenses/notices/d2r-client/RUSTY_ALLOC-LICENSE",
    "licenses/notices/d2r-engine/NOTICE.md",
    "licenses/notices/d2r-engine/STRUCTURED-ZSTD-NOTICE",
    "licenses/notices/d2r-engine/crates/d2r-animation/LICENSE.lslib",
    "licenses/notices/d2r-engine/crates/d2r-assets/codec/BCDEC-LICENSE",
    "licenses/notices/d2r-engine/crates/d2r-assets/codec/PYBG3-LICENSE",
    "licenses/notices/d2r-engine/crates/d2r-particles/src/LICENSE-AI.whiteout.md",
    "licenses/notices/d2r-engine/crates/d2r-particles/src/LICENSE.whiteout",
    "licenses/notices/dxbc-shader-translator/STRUCTURED-ZSTD-NOTICE",
    "licenses/standard-licences/Apache-2.0.txt",
    "licenses/standard-licences/GPL-3.0.txt",
    "licenses/standard-licences/MIT.txt",
    "licenses/standard-licences/MPL-2.0.txt",
})
SERVER_FILES = frozenset({
    "licenses/d2-server/LICENSE.txt",
    "licenses/d2-server/README.txt",
    "licenses/d2-server/crate-licences.txt",
    "licenses/d2-server/crates.txt",
    "licenses/d2-server/notices/casc-reader-rs/NOTICE.md",
    "licenses/d2-server/notices/d2-proto/NOTICE.md",
    "licenses/d2-server/notices/d2-server/NOTICE.md",
    "licenses/d2-server/standard-licences/MIT.txt",
})


class InventoryError(ValueError):
    """Fixed diagnostics safe to relay to the hosted build log."""


def _require(ok, message):
    if not ok:
        raise InventoryError(message)


PROJECT = "AGPL-3.0-or-later"
TRANSLATOR = "dxbc-shader-translator"
READER = "casc-reader-rs"

# Reviewed Windows dependency closure. The offline gate has no Cargo metadata
# or registry texts. When dependencies change, review each program's rows
# against its lock and the combined licence blocks against their union.
CLIENT_DEPENDENCIES = {
    "crates/d2r-client.exe.txt": "ad69d4459db1b43d1e1370966a74718e1b78d9ab8c1361ef86ac5241e130b0ef",
    "crates/d2r-realm.exe.txt": "8c6140960bcece4bc58dc89c111c17382cedef83589c0fc2500170c649bb17b8",
    "crates/dxbc-shader-translator.exe.txt": "c067402d84cb7fc9d24baf455324e90f433c50fedb8c0ac65ee130adcf9b3894",
    "crate-licences.txt": "a3644fe6e1bad26e5ea8b2a4410aeedb72385ae58e2d0db4090eaf0aff12ceff",
}
# The fixed first paragraph identifies d2r-client.exe as the sole MPL user.
MPL_PREAMBLE_SHA256 = "8585828681d6a8bffd3bef22899c5083ab6c036d362203ae7de82b24c490304a"

# The hosted gate has neither Cargo's checkout cache nor the server repositories.
# Review these independently of the stage. For each fork, apply gpl_source's
# crate selection and GIT_SKIP to the pinned Git blobs, include root licences,
# then hash sorted "sha256  relative/path\n" lines (see _source_archive).
FORK_SOURCES = {
    ("iridia", "703d49f9da1f276868b06e67c7e7ffc4c1ecaabd"):
        "e0613ac73996ecf93c1b692fd738990ec1cdb3a6be6542c357407bde12a27fca",
    ("primase-naga", "daf648d48c185bffee2b619637166009022630a2"):
        "0fef75c25095eb5d27bba2ae64e0f473fbb0755398b4ae415c6231626cc4ac08",
    ("wgpu", "3860a3c309e1bf0d5e2750df2e00018d006470e8"):
        "b3382f99853050b0712d338534038adee04c315a2ccdcaea25d611a14efb559b",
}
# Reviewed d2-server Windows notices. Revisions and build information
# vary independently in the two supported README formats.
SERVER_NOTICES = {
    "notices/d2-server/NOTICE.md": "3e91f97b4ab299aef142240d8eabcdafad727b42daf22e08dfac09d18e5ea9e4",
    "notices/d2-proto/NOTICE.md": "6cd79cd289b2347b374aebae55046228133ab519cf40cb4d25cd9cd7ac69cd3b",
    "notices/casc-reader-rs/NOTICE.md": "1d71464e2db2f82225aca92cbc32824a596e195564d3c816894d046b56527409",
    "crates.txt": "bf4d17d9e2b0ed9783f8fb1f734719ed3d4e05e4ed6c74b80eb14fe9b060095b",
    "crate-licences.txt": "80c88825af6ac321e361a6c0cd25ac40c91ff91634cb6f8caa6d2d226121da32",
}


def _crate_rows(inventory, count):
    rows = [line.split(" | ") for line in inventory.partition("\n\n")[2].splitlines()]
    _require(rows and all(len(row) in (4, 5) for row in rows), "Invalid crate list")
    _require(type(count) is int and count == len(rows), "Wrong crate count")
    return rows


def _linked_forks(pl, inventories):
    # Match package_licences.generate's third-party source column. Keep pairs
    # so conflicting commits cannot overwrite one another across programs.
    forks = set()
    prefix = "git " + pl.OWNER
    for rows in inventories.values():
        for _, _, _, source, *flags in rows:
            if (flags and "own" in flags[0].split(", ")) or not source.startswith(prefix):
                continue
            match = re.fullmatch(r"([A-Za-z0-9_.-]+) ([0-9a-f]{40})", source[len(prefix):])
            _require(match, "Invalid fork source")
            forks.add(("fork/" + match[1], match[2]))
    return forks


def _crate(inventory: str, name: str) -> list[str]:
    rows = [line.split(" | ") for line in inventory.splitlines() if line.startswith(name + " ")]
    _require(len(rows) == 1 and len(rows[0]) in (4, 5), "Missing or ambiguous crate declaration")
    return rows[0]


def _reader(root, pl, files, crates):
    # The reader is a patched sibling, not a port. Its files are embedded in
    # crate-licences.txt, with no separate client notices/ directory for it.
    repo = root / READER
    pkg = tomllib.loads(pl.text(repo / "Cargo.toml"))["package"]
    crate = f"casc-reader {pkg['version']}"
    _require(_crate(crates, "casc-reader") == [crate, "MIT", pl.OWNER + READER, f"path {READER}"],
             "Wrong client reader licence or source")
    blocks = re.split(r"^===== (.+?) =====\n", files["licenses/crate-licences.txt"].decode(), flags=re.M)
    actual = [(header, body.rstrip()) for header, body in zip(blocks[1::2], blocks[2::2])
              if header.startswith("casc-reader ")]
    expected = [(f"{crate} : {name}", pl.text(repo / name).rstrip()) for name in ("LICENSE", "NOTICE.md")]
    _require(sorted(actual) == expected, "Wrong client reader licence text or notice")


def _checksum(pl, lock, crate):
    matches = [p for p in lock["package"] if f"{p['name']} {p['version']}" == crate]
    _require(len(matches) == 1 and matches[0].get("source") == pl.REGISTRY
             and re.fullmatch("[0-9a-f]{64}", matches[0].get("checksum", "")),
             "Missing or ambiguous locked registry crate")
    return matches[0]["checksum"]


def _mpl(root, pl, files, inventories):
    # Only use rows authenticated against CLIENT_DEPENDENCIES. The lock also
    # contains packages outside the shipped normal dependency closures.
    lock = tomllib.loads(pl.text(root / "d2r-client/Cargo.lock"))
    blocks = []
    for exe, rows in inventories.items():
        for crate, licence, repo, source, *flags in rows:
            if "MPL-2.0" not in licence:
                continue
            _require(exe == "d2r-client.exe" and licence == "MPL-2.0" and source == "crates.io" and not flags,
                     "Unexpected MPL crate or program")
            path = crate.replace(" ", "/")
            blocks.append(f"{crate} ({licence})\n  https://crates.io/crates/{path}\n"
                          f"  archive https://crates.io/api/v1/crates/{path}/download sha256 {_checksum(pl, lock, crate)}\n"
                          f"  repository {repo}\n")
    header, _, body = files["licenses/MPL-2.0-SOURCE.txt"].partition(b"\n\n")
    _require(blocks and pl.sha(header) == MPL_PREAMBLE_SHA256 and body == "\n".join(blocks).encode(),
             "Wrong MPL source notice")


def _source_members(pl, data):
    """Read only deterministic_zip's flat sequence of regular DEFLATE entries, entirely in memory."""
    error = "Invalid translator source ZIP"
    # Bound even the directory before ZipFile allocates a ZipInfo per entry.
    limit = 32 * 1024 * 1024
    _require(22 <= len(data) <= limit, error)
    signature, disk, origin, count, total, size, offset, comment = struct.unpack("<4s4H2LH", data[-22:])
    _require(signature == b"PK\x05\x06" and disk == origin == comment == 0 and 0 < count == total <= 4096
             and offset + size + 22 == len(data) and size <= 1024 * 1024, error)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        infos = archive.infolist()
        _require(len(infos) == count and sum(i.file_size for i in infos) <= limit, error)
        pos, previous = 0, ""
        for info in infos:
            name = info.orig_filename
            _require(name == info.filename and name > previous and name.isascii() and name.isprintable()
                     and "\\" not in name and ":" not in name and not {"", ".", ".."}.intersection(name.split("/"))
                     and info.header_offset == pos and info.external_attr == 0o644 << 16
                     and info.date_time == pl.ZIP_TIME and info.compress_type == zipfile.ZIP_DEFLATED
                     and info.create_system in (0, 3) and info.create_version == info.extract_version == 20
                     and not (info.extra or info.comment or info.flag_bits or info.internal_attr
                              or info.reserved or info.volume), error)
            # ZipFile.read alone can truncate to the declared size and ignore bytes
            # after the DEFLATE stream. Require an exact local header and stream.
            header = info.FileHeader()
            _require(data.startswith(header, pos), error)
            pos += len(header)
            end = pos + info.compress_size
            _require(end <= offset, error)
            decoder = zlib.decompressobj(-15)
            body = decoder.decompress(data[pos:end], info.file_size + 1)
            _require(decoder.eof and not decoder.unused_data and len(body) == info.file_size
                     and zlib.crc32(body) == info.CRC, error)
            yield name, body
            pos, previous = end, name
        _require(pos == offset, error)


def _source_archive(root, pl, stage, rev, data, note):
    pin = tomllib.loads(pl.text(root / "d2r-client" / pl.TRANSLATOR_PIN))["translator"]
    _require(pin["rev"] == rev and pin["repository"] == pl.TRANSLATOR_URL, "Wrong translator source pin")
    workspace = pl.translator_tree(root / pl.TRANSLATOR_REPO, rev)
    lock = tomllib.loads(workspace[f"{pl.TRANSLATOR_REPO}/Cargo.lock"].decode())
    reviewed, parts = {}, []
    for package in lock["package"]:
        src = package.get("source", "")
        if not src.startswith("git+"):
            continue
        url, commit = pl.git_repo_url(src), pl.git_rev(src)
        repo = url.rsplit("/", 1)[-1]
        _require(url == pl.OWNER + repo and (repo, commit) in FORK_SOURCES
                 and stage["revisions"].get("fork/" + repo) == commit, "Unreviewed translator dependency")
        base = f"git/{repo}-{commit[:12]}"
        reviewed[base] = FORK_SOURCES[repo, commit]
        crate = package["name"]
        # primase-naga is the only reviewed single-crate repository.
        path = base if repo == "primase-naga" else f"{base}/{crate}"
        parts.append(f"  git crate {crate} {package['version']}: {url} commit {commit} ({path})")
    _require([line for line in note.splitlines() if line.startswith("  git crate ")] == sorted(parts),
             "Wrong translator dependency sources")
    hashes = {base: [] for base in reviewed}
    for name, body in _source_members(pl, data):
        if name.startswith(pl.TRANSLATOR_REPO + "/"):
            _require(workspace.pop(name, None) == body, "Wrong translator source file")
        else:
            folder, repo, path = name.split("/", 2)
            hashes[f"{folder}/{repo}"].append(f"{pl.sha(body)}  {path}\n")
    _require(not workspace and all(pl.sha("".join(hashes[k]).encode()) == v for k, v in reviewed.items()),
             "Missing or incorrect translator sources")
    return lock, sorted(parts)


def _translator(root, pl, stage, files, rev, rows):
    prog = next(p for p in pl.PROGRAMS if p.package == TRANSLATOR)
    stem = f"licenses/{TRANSLATOR}/"
    zname = f"{TRANSLATOR}-source.zip"
    digest = stage["programs"][prog.exe]["sha256"]
    note = files[stem + "GPL-SOURCE.txt"].decode()
    statement = pl.source_statement(rev, zname, pl.sha(files[stem + zname]), True)
    workspace = f"  workspace {pl.TRANSLATOR_REPO} {rev}: the complete tree of {pl.TRANSLATOR_URL} at commit {rev} "
    _require(note.startswith(pl.gpl_declaration(prog.exe))
             and f"\nIts own crates are published in {pl.TRANSLATOR_URL} under the licences their Cargo.toml names\n" in note
             and note.count("Source repository:") == note.count("Corresponding Source:") == 1
             and note.count("  workspace ") == note.count("Executable SHA-256 ") == 1
             and (f"\ntheir own licences (../crates/{prog.exe}.txt, ../crate-licences.txt).\n\n"
                  f"{statement}{workspace}(crates ") in note
             and note.endswith(f"\nExecutable SHA-256 {digest}\nBuild instructions: BUILD.txt\n")
             and files[stem + "BUILD.txt"] == pl.public_build(prog, rev, zname).encode(),
             "Wrong translator licence, corresponding source or build instructions")
    lock, git = _source_archive(root, pl, stage, rev, files[stem + zname], note)
    # Match the entire variable notice, including the registry checksums,
    # crate credits and workspace paths between the checked statements.
    third, own, other, paths, registry = [], [], [], [], []
    for crate, licence, repo, source, *flags in rows:
        local = flags == ["own"]
        if local:
            paths.append(source.removeprefix(pl.TRANSLATOR_REPO + " "))
        if licence == "GPL-3.0-or-later":
            (own if local else third).append(f"  {crate} ({licence}), {repo}, {source}\n")
        elif local:
            other.append(f"  {crate} ({licence})\n")
        if source == "crates.io":
            registry.append(f"    {crate} sha256 {_checksum(pl, lock, crate)}\n")
    expected = (pl.gpl_declaration(prog.exe) + "".join(third + own)
                + f"Its own crates are published in {pl.TRANSLATOR_URL} under the licences their Cargo.toml names\n"
                + "(the repository's LICENSE files and NOTICES.md):\n" + "".join(other)
                + "Section 13 of the GPLv3 and of the AGPLv3 permits this combination. "
                + "The program's other crates keep\n"
                + f"their own licences (../crates/{prog.exe}.txt, ../crate-licences.txt).\n\n"
                + statement + workspace + f"(crates {', '.join(sorted(paths))})\n"
                + "".join(line + "\n" for line in git)
                + f"  and the unmodified crates.io crates at the versions and checksums of {pl.TRANSLATOR_REPO}/Cargo.lock:\n"
                + "".join(registry) + f"\nExecutable SHA-256 {digest}\nBuild instructions: BUILD.txt\n")
    _require(note == expected, "Wrong translator crate or source notice")


def _server(pl, ps, server, files):
    # The server's Windows release and package_server.collect use different
    # README formats. Bind the independent server revisions in either format.
    readme = files[f"{ps.LICENCE_DIR}/README.txt"].decode()
    revisions = "".join(f"  {name} {server['sources'][name]}  ({ps.SOURCE_URL}{name})\n"
                        for name in (ps.SERVER_REPO, *ps.PINNED))
    release = (f"{ps.EXE}\n\nThis Diablo II 1.14d game server is licensed under {PROJECT} (LICENSE.txt).\n"
               f"The Windows build uses these source revisions.\n{revisions}\n"
               "See crates.txt for Rust dependencies and crate-licences.txt for their licence texts.\n"
               "The notices for source code used by each repository are in notices/<repository>/.\n\n"
               "This package includes no game data. The server reads files from your licensed installation\n"
               "of Diablo II 1.14d or Diablo II: Resurrected. Diablo and Blizzard Entertainment are trademarks\n"
               "of Blizzard Entertainment, Inc. This project is not affiliated with or endorsed by Blizzard Entertainment.\n")
    _require(readme in (ps.readme(server, PROJECT, False), release),
             "Wrong server licence or source revisions")
    _require(files[f"{ps.LICENCE_DIR}/standard-licences/MIT.txt"] == pl.text(pl.TEXTS / "MIT.txt").encode(),
             "Wrong server standard licence")
    _require(all(pl.sha(files[f"{ps.LICENCE_DIR}/{name}"]) == digest for name, digest in SERVER_NOTICES.items()),
             "Wrong server notices or dependency licences")
    _crate_rows(files[f"{ps.LICENCE_DIR}/crates.txt"].decode(), server["crates"])


def verify_licences(root: Path, pl, ps, stage: dict, files: dict, server: dict, server_files: dict):
    """Verify the actual notices after both stage loaders and before packaging or hosted upload.

    Stage hashes cover transport, not whether the generated documents agree with
    the pinned checkouts, package credits and one another. DXC runtime files are
    separate inputs, verified by verify_dxc in both callers.
    """
    _require(files.keys() == CLIENT_FILES and server_files.keys() == SERVER_FILES
             and all(data.strip() for data in files.values()) and all(data.strip() for data in server_files.values()),
             "Incomplete or unexpected licence inventory")
    try:
        revisions = stage["revisions"]
        repos = {name: revisions[name] for name in (*pl.OWN_REPOS, pl.TRANSLATOR_REPO)}
        forks = {k: v for k, v in revisions.items() if k.startswith("fork/")}
        _require(repos | forks == revisions and all(re.fullmatch("[0-9a-f]{40}", v) for v in revisions.values())
                 and files["licenses/README.txt"] == pl.readme(repos, forks, PROJECT, [TRANSLATOR + ".exe"], True).encode(),
                 "Wrong package licence README or source revisions")
        licence = pl.text(root / "d2r-client/LICENSE").encode()
        _require(files["licenses/LICENSE.txt"] == licence == server_files[f"{ps.LICENCE_DIR}/LICENSE.txt"],
                 "Wrong project licence text")
        for key in CLIENT_FILES:
            if key.startswith("licenses/standard-licences/"):
                _require(files[key] == pl.text(pl.TEXTS / PurePosixPath(key).name).encode(), "Wrong standard licence")
            elif key.startswith("licenses/notices/") and key != "licenses/notices/THIRD-PARTY-SOURCES.txt":
                _require(files[key] == pl.text(root / key.removeprefix("licenses/notices/")).encode(),
                         "Wrong third-party notice")
        _require(files["licenses/notices/THIRD-PARTY-SOURCES.txt"] == pl.ported_index({n.crate for n in pl.PORTED}).encode(),
                 "Wrong third-party source index")
        _require(all(pl.sha(files[f"licenses/{name}"]) == digest for name, digest in CLIENT_DEPENDENCIES.items()),
                 "Wrong program crate list or dependency licences")
        inventories = {}
        for prog in pl.PROGRAMS:
            crates = files[f"licenses/crates/{prog.exe}.txt"].decode()
            inventories[prog.exe] = _crate_rows(crates, stage["programs"][prog.exe]["crates"])
            row = _crate(crates, prog.package)
            _require(row[1] == PROJECT and row[-1] == "own",
                     "Wrong program licence")
            if prog.package == "d2r-client":
                _reader(root, pl, files, crates)
        _require(forks.items() == _linked_forks(pl, inventories), "README forks differ from reviewed dependencies")
        _mpl(root, pl, files, inventories)
        _server(pl, ps, server, server_files)
        _translator(root, pl, stage, files, repos[pl.TRANSLATOR_REPO], inventories[TRANSLATOR + ".exe"])
        _require(files["licenses/DXC.txt"] == pl.dxc_note().encode(), "Wrong DXC notice")
    except InventoryError:
        raise
    except (OSError, KeyError, TypeError, ValueError, AttributeError, zipfile.BadZipFile,
            tarfile.TarError, struct.error, zlib.error, NotImplementedError):
        raise InventoryError("Invalid or unreadable licence inputs") from None


def scan(base: Path, allowed: set[str]) -> set[str]:
    """Return exact on-disk names. Refuse unknown paths and links before descending or reading any file."""
    dirs = {str(parent) for name in allowed for parent in PurePosixPath(name).parents}
    found = set()

    def visit(path: Path):
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise InventoryError("Unexpected link in components")
        name = path.relative_to(base).as_posix()
        if stat.S_ISDIR(info.st_mode):
            if name not in dirs:
                raise InventoryError("Unexpected component directory")
            for entry in path.iterdir():
                visit(entry)
        else:
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or name not in allowed:
                raise InventoryError("Unexpected component file")
            found.add(name)

    if not any(entry.name == base.name for entry in base.parent.iterdir()):
        raise InventoryError("Missing component directory")
    visit(base)
    return found
