"""Only the reviewed synthetic offline characters may ship in a release."""
from __future__ import annotations

import hashlib
from pathlib import Path
import zipfile


CLASSIC_DIR = "1.14d-saves"
D2R_DIR = "d2r-saves"

# tools/d2r-test-saves outputs (7 classic v96 saves + 8 D2R 3.4 v105 saves).
# Review generator recipe and byte changes together. Never source pins from a runner manifest.
CLASSIC_SAVE_SHA256 = {
    "TestAmazon.d2s": "caaed04acefd05ef5af899c995f7dfe4e868a2d21161dee9fbee11e8d446f61a",
    "TestSorc.d2s": "b6297f269605c8401eeafaa844901de110c264b12cde672b7696a4c0491d9b4d",
    "TestNecro.d2s": "38b2a223aa3facd899ece70f06e23e7f526b01c71a528f020314c1845240d7b9",
    "TestPaladin.d2s": "2b2e5dfbb696fae61bc56e8cd4783e339ccb897bea92a1e5a2ab450024a145bc",
    "TestBarb.d2s": "03f421af45f8272043bcd281988d1bbddfec764166f186f8825571bd8a310f91",
    "TestDruid.d2s": "381ef7909beaf8b8fbdee91dc76f5ab30c6fe356edeed26231cca00aab12f53f",
    "TestAssassin.d2s": "787f57c504fcfe7b57b5ff9b7454b4fe469f4282454ef4206993799c9eefd4f3",
}

D2R_SAVE_SHA256 = {
    "TestAmazon.d2s": "60fe3c1f02791e8ffdcbe241278fd64b10a27b7f28093061d1077ce401fa8805",
    "TestSorc.d2s": "d3a6070db9068c80fedfebc2c64f975b9479e03f3f7b85bb04b549724cb96a4c",
    "TestNecro.d2s": "a8af63f541797b8c41c9d2974f2dacf3f0a624e8bacb50ff150309f2f09d2c9d",
    "TestPaladin.d2s": "2c6ab7a0cbc4c2e966c5b10149df6cc417ed6a91747ac16e6f29159c853c2891",
    "TestBarb.d2s": "a44a4794667852affb5cdc78a6469f71c268ad648a382bb7d075bbe0cec606e1",
    "TestDruid.d2s": "b4bf08672b12d5953bbe02a159ac13305ec5520992d076ec062b621ae398908c",
    "MosaicSin.d2s": "8ebc2af65afc0efe24d10ddf03f2739607ef75dbb683b82da9c9c2cd8ff509f1",
    "TestWarlock.d2s": "e0513f5f461b902ddb4e563f656868160a80fab967cc74522f14ebad5e0b0c16",
}


def archive_path(name: str, folder: str = CLASSIC_DIR) -> str:
    return f"{folder}/{name}"


def archive_hashes() -> dict[str, str]:
    out = {archive_path(name, CLASSIC_DIR): digest for name, digest in CLASSIC_SAVE_SHA256.items()}
    out.update({archive_path(name, D2R_DIR): digest for name, digest in D2R_SAVE_SHA256.items()})
    return out


def _check_folder(directory: Path, expected_names: set[str]) -> None:
    if not directory.is_dir() or directory.is_symlink():
        raise ValueError("Missing or invalid release roster folder")
    entries = list(directory.iterdir())
    if any(p.is_symlink() or not p.is_file() for p in entries):
        raise ValueError("Unexpected release roster entry")
    if {p.name for p in entries} != expected_names:
        raise ValueError("Unexpected release roster inventory")


def verified_hashes(directory: Path, saves: dict[str, bytes], d2r_directory: Path | None = None) -> dict[str, str]:
    """Verify exact roster filenames and bytes for both 1.14d-saves and d2r-saves."""
    if d2r_directory is None:
        if not directory.is_dir() or directory.is_symlink():
            raise ValueError("Missing or invalid release roster root")
        top = list(directory.iterdir())
        if {p.name for p in top} != {CLASSIC_DIR, D2R_DIR} or any(p.is_symlink() or not p.is_dir() for p in top):
            raise ValueError("Unexpected release roster root inventory")
        classic_dir = directory / CLASSIC_DIR
        d2r_dir = directory / D2R_DIR
    else:
        classic_dir = directory
        d2r_dir = d2r_directory
    _check_folder(classic_dir, set(CLASSIC_SAVE_SHA256))
    _check_folder(d2r_dir, set(D2R_SAVE_SHA256))
    expected = archive_hashes()
    if {path: hashlib.sha256(data).hexdigest() for path, data in saves.items()} != expected:
        raise ValueError("Release roster differs from reviewed saves")
    return expected


def verify_archive(archive: zipfile.ZipFile) -> None:
    """Check the final ZIP independently of BUILD.json and the input directory."""
    entries = [info for info in archive.infolist() if info.filename.lower().endswith(".d2s")]
    expected = archive_hashes()
    if len(entries) != len(expected) or {info.orig_filename for info in entries} != expected.keys():
        raise ValueError("Unexpected packaged roster inventory")
    for info in entries:
        with archive.open(info) as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != expected[info.filename]:
                raise ValueError("Packaged roster differs from reviewed saves")
