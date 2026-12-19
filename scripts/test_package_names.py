"""Offline package, launcher and synthetic save checks. Run with python -I scripts/test_package_names.py."""
import argparse
import importlib.util
import json
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
fails = []


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def check(name, got, want):
    ok = got == want
    print(("ok   " if ok else "FAIL ") + f"{name}: {got!r}" + ("" if ok else f" (want {want!r})"))
    if not ok:
        fails.append(name)


pp = load("package_playtest")
rg = load("release_gate")

check("zip name", pp.zip_name("52a", "abcdef123"), "d2r-client-playtest-z52a-abcdef123-win64.zip")
for label in ("57", "57a"):
    check("legacy label", pp.zip_label(label), label)
    check("legacy filename", pp.zip_name(label, "abcdef123"), f"d2r-client-playtest-z{label}-abcdef123-win64.zip")

for version in ("0.0.0", "12.34.56", "1.2.3-rc.0", "1.2.3+001", "1.2.3-01a.A-Z.123+build.007", "1.2.3--+-"):
    check("version verbatim", pp.zip_label(version), version)
    check("distribution filename", pp.zip_name(version, "abcdef123"), f"d2r-client-{version}-windows-x64.zip")

accepted_invalid = []
for invalid in (
    "", "v1.2.3", "z57a", "57A", "57aa", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.03",
    "1.2.3-", "1.2.3+", "1.2.3-+meta", "1.2.3-.rc", "1.2.3-rc.", "1.2.3-rc..1", "1.2.3-rc.01",
    "1.2.3-00", "1.2.3+.build", "1.2.3+build.", "1.2.3+build..1", "1.2.3+a+b", "1.2.3-rc_1",
    "../57a", r"..\1.2.3", "1.2.3-foo/bar", r"1.2.3+foo\bar", "1.2.3+file:stream", "1.2.3+%2f",
    " 1.2.3", "1.2.3 ", "57a\n", "1.2.3-rc\n", "1.2.3+a\tb", "1.2.3+a\0b",
    "\u0661.2.3", "1.2.3-r\u00e9", "1.2.3+\uff11",
):
    try:
        pp.zip_label(invalid)
        accepted_invalid.append(ascii(invalid))
    except argparse.ArgumentTypeError:
        pass
check("invalid labels accepted", accepted_invalid, [])

missing_saves = subprocess.run([sys.executable, "-I", str(HERE / "package_playtest.py"), "1.2.3", "template.zip", "test"],
                               capture_output=True, text=True)
check("versioned package requires --saves", (missing_saves.returncode, "--saves" in missing_saves.stderr.strip().split("\n")[-1]),
      (2, True))

check("November 2026 x64 compiler only", pp.PL.DXC_FILES,
      {"dxcompiler.dll": "518cca724267f5d89e1ab5610b70cdcb29311ed65bb9f20ce956f451e7245238"})
check("release licence files", sorted(pp.PL.DXC_NOTICES), ["LICENSE-LLVM.txt", "LICENSE-MIT.txt", "LICENSE-MS.txt"])
compiler = {"dxcompiler.dll": b"compiler"}
texts = {name: name.encode() for name in pp.PL.DXC_NOTICES}
dxc = compiler | {f"licenses/DXC/{name}": data for name, data in texts.items()}
licences = {"licenses/DXC.txt": b"stale", "licenses/README.txt": b"unchanged"}
with (patch.object(pp.PL, "DXC_FILES", {name: pp.sha(data) for name, data in compiler.items()}),
      patch.object(pp.PL, "DXC_NOTICES", {name: pp.sha(data) for name, data in texts.items()}),
      patch.object(pp, "dxc_entries", return_value=dxc) as read_dxc):
    entries = dict(pp.package_entries(None, {}, licences))
    note = entries["licenses/DXC.txt"].decode()
    check("DXC note identifies all packaged files", all(f"{name} sha256 {pp.sha(data)}" in note for name, data in dxc.items()), True)
    check("verified stage left intact", licences["licenses/DXC.txt"], b"stale")
    check("other licences unchanged", entries["licenses/README.txt"], b"unchanged")
    check("no note added if absent", dict(pp.package_entries(None, {}, {})), dxc)
    for path in ("TestAmazon.d2s", "1.14d-saves/../TestAmazon.d2s",
                 "1.14d-saves/Unreviewed.d2s", "d2r-saves/Unreviewed.d2s"):
        try:
            pp.package_entries(None, {path: b"unexpected"}, {})
            check(f"reject save entry {path}", False, True)
        except SystemExit as exc:
            check(f"reject save entry {path}", "unexpected package entry" in str(exc), True)
    for name in [*dxc, "dxil.dll"]:
        read_dxc.return_value = dxc | {name: b"wrong"}
        try:
            pp.package_entries(None, {}, licences)
            check(f"DXC note rejects {name}", False, True)
        except SystemExit as exc:
            check(f"DXC note rejects {name}", name in str(exc), True)

play = pp.launcher_bytes(pp.PLAY_CMD)
check("checked window", b'set "D2R_CLIENT_CHECKED_WINDOW=1"\r\n' in play, True)
check("neutral launcher", play.count(b'"%~dp0d2r-realm.exe" launch '), 2)
ids = pp.launcher_bytes(pp.IDS_CMD)
check("ids.cmd queries 64-bit registry view", b"/v MachineGuid /reg:64" in ids, True)
check("ids.cmd prints device flags", b"echo --machine-guid %guid% --volume-serial %serial:-=%\r\n" in ids, True)
check("ids.cmd at repo root", pp.launcher_path(pp.IDS_CMD), pp.HERE.parent / "ids.cmd")
ids_sh = pp.launcher_bytes(pp.IDS_SH)
check("ids.sh prints device flags", b"--machine-guid %s --volume-serial %s" in ids_sh, True)
check("ids.sh at repo root", pp.launcher_path(pp.IDS_SH), pp.HERE.parent / "ids.sh")
presets = pp.realm_presets()
check("preset allowlist", sorted(presets), [
    "LocalRealm.ps1", "Play-1.14d-Gateway.cmd", "Play-1.14d-MadWars-online.cmd", "Play-1.14d-TCPIP.cmd",
    "Play-3.4-Gateway.cmd", "Play-3.4-TCPIP.cmd"])
package_files = sorted(p.name for p in pp.PRESET_DIR.iterdir() if p.is_file())
check("no Asgard launcher in tools/package", any("asgard" in name.lower() for name in package_files), False)
check("tracked tools/package launchers", package_files, [
    "LocalRealm.ps1", "Play-1.14d-Gateway.cmd", "Play-1.14d-MadWars-online.cmd", "Play-1.14d-TCPIP.cmd",
    "Play-3.4-Gateway.cmd", "Play-3.4-TCPIP.cmd", "Play-MadWars.cmd", "Play-TCPIP.cmd", "Play.cmd"])
for profile in ("1.14d", "3.4"):
    wrapper = presets[f"Play-{profile}-Gateway.cmd"]
    check(f"{profile} private gateway", b'%~dp0LocalRealm.ps1" -RealmProfile ' + profile.encode() in wrapper, True)
    check(f"{profile} offline check", b" -Check" in wrapper, True)
check("MadWars classic", b'call "%~dp0Play.cmd" --server %MADWARS_IP% --in-window --require-email --registration-url https://madwars.ru/register' in presets["Play-1.14d-MadWars-online.cmd"], True)
check("MadWars stays cleartext", b"--realm-proof-ca" in presets["Play-1.14d-MadWars-online.cmd"], False)
check("no shipped CA file in tools/package", any(name.lower().endswith((".pem", ".crt", ".cer")) for name in package_files), False)
check("gateway digest", b"gateway_sha256" in presets["LocalRealm.ps1"], True)
check("local realm ephemeral cert", all(tok in presets["LocalRealm.ps1"] for tok in (
    b"ephemeral-cert", b"--realm-proof-cert", b"--realm-proof-key",
    b"--realm-proof-ca", b"--realm-proof-server-name", b"[IO.Directory]::Delete($tlsDir, $true)",
)), True)
with tempfile.TemporaryDirectory() as d:
    comp = Path(d)
    (comp / "Play-Other.cmd").write_bytes(b"old")
    try:
        rg.companion_play_cmd(comp)
        check("gate: unknown launcher refused", False, True)
    except FileNotFoundError:
        check("gate: unknown launcher refused", True, True)
    (comp / "Play.cmd").write_bytes(play)
    check("gate: Play.cmd required", rg.companion_play_cmd(comp).name, "Play.cmd")
    if os.name == "nt":
        # Echo the arguments instead of running a game or connecting to a gateway.
        (comp / "Play.cmd").write_bytes(play.replace(b'"%~dp0d2r-realm.exe"', b'echo %D2R_CLIENT_CHECKED_WINDOW%'))
        for args, expected in [
            ([], "--tcpip"), (["--check"], "--check"), (["--server", "localhost"], "--server localhost"),
            (["--d2r", "--dry-run"], "--d2r --dry-run"), (["--tcpip", "--d2r"], "--tcpip --d2r"),
            (["--server", "192.0.2.1", "--in-window", "--require-email", "--registration-url", "https://example.invalid/register"],
             "--server 192.0.2.1 --in-window --require-email --registration-url https://example.invalid/register"),
            (["--server", "127.0.0.1", "--in-window", "--rust-gateway", "--d2r", "--realm-proof-ca", r"C:\Local\tls\cert.pem", "--realm-proof-server-name", "localhost"],
             r"--server 127.0.0.1 --in-window --rust-gateway --d2r --realm-proof-ca C:\Local\tls\cert.pem --realm-proof-server-name localhost"),
        ]:
            result = subprocess.run(["cmd", "/d", "/c", r".\Play.cmd", *args], cwd=comp, capture_output=True, text=True)
            check(f"launcher {args}", (result.returncode, result.stdout.strip()), (0, f"1 launch {expected}"))
        for args in [[""], ["", "--check"], ["", "--d2r", "--dry-run"]]:
            result = subprocess.run(["cmd", "/d", "/c", r".\Play.cmd", *args], cwd=comp, capture_output=True, text=True)
            check(f"reject empty first argument {args}", (result.returncode, result.stdout.strip()), (1, ""))


with tempfile.TemporaryDirectory() as d:
    stage = Path(d)
    (stage / pp.PS.STAGE_JSON).write_bytes(b"{}")
    revisions = {k: "a" * 40 for k in (pp.PS.SERVER_REPO, *pp.PS.PINNED)}
    record = pp.public_server_record(stage, {
        "revision": revisions[pp.PS.SERVER_REPO], "built_utc": "2026-12-12T10:00:00+00:00",
        "exe": {"bytes": 1, "sha256": "b" * 64}, "files": {},
        "sources": revisions | {"extra": "https://example.invalid/internal"},
    })
    check("only server revisions retained", record["sources"], revisions)
    check("no local server path", "stage" in record or stage.name in json.dumps(record), False)
    check("server stage digest retained", record["stage_json_sha256"], pp.sha(b"{}"))


def save(name, klass, *, length=800, status=0x20, level=99, version=96, magic=0xaa55aa55, size=None):
    data = bytearray(length)
    struct.pack_into("<III", data, 0, magic, version, size or length)
    data[20:36] = name.encode("ascii").ljust(16, b"\0")
    data[36], data[40], data[43] = status, klass, level
    # Independent reference, modulo 2**32, with the checksum field still zero.
    total = 0
    for byte in data:
        total = (2 * total + (total >= 2**31) + byte) % 2**32
    struct.pack_into("<I", data, 12, total)
    return bytes(data)


def d2r_save(name, klass, *, length=900, status=0, level=99, version=105, magic=0xaa55aa55, size=None, game_version=3):
    data = bytearray(length)
    struct.pack_into("<III", data, 0, magic, version, size or length)
    data[20], data[21], data[24], data[27] = status, 15, klass, level
    data[248] = game_version
    data[299:395] = name.encode("ascii").ljust(96, b"\0")
    total = 0
    for byte in data:
        total = (2 * total + (total >= 2**31) + byte) % 2**32
    struct.pack_into("<I", data, 12, total)
    return bytes(data)


def refused(label, fn, reason):
    try:
        fn()
        check(label, "accepted", reason)
    except SystemExit as exc:
        check(label, reason in str(exc), True)


with tempfile.TemporaryDirectory() as d:
    root = Path(d)
    classic_dir = root / "1.14d-saves"
    d2r_dir = root / "d2r-saves"
    classic_dir.mkdir()
    d2r_dir.mkdir()
    classic_roster = {f"1.14d-saves/{name}.d2s": save(name, i) for i, name in enumerate(
        ["Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf"])}
    d2r_roster = {f"d2r-saves/{name}.d2s": d2r_save(name, i) for i, name in enumerate(
        ["Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "MosaicSin", "TestWarlock"])}
    for rel, data in (classic_roster | d2r_roster).items():
        (root / rel).write_bytes(data)
    (classic_dir / "secret.txt").write_bytes(b"ignored")
    check("15 saves in 1.14d-saves + d2r-saves, bytes unchanged",
          pp.save_entries(root) == (classic_roster | d2r_roster), True)
    check("separate --saves and --d2r-saves dirs accepted",
          pp.save_entries(classic_dir, d2r_dir) == (classic_roster | d2r_roster), True)

    extra = classic_dir / "Extra.D2S"
    extra.write_bytes(save("Extra", 7))
    refused("extra classic class", lambda: pp.classic_save_entries(classic_dir), "exactly seven")
    extra.unlink()
    first = classic_dir / "Alpha.d2s"
    for label, data, reason in [
        ("dead", save("Alpha", 0, status=0x28), "living"),
        ("hardcore", save("Alpha", 0, status=0x24), "softcore"),
        ("classic", save("Alpha", 0, status=0), "expansion"),
        ("fresh", save("Alpha", 0, status=0x21), "living"),
        ("wrong level", save("Alpha", 0, level=98), "level-99"),
        ("duplicate class", save("Alpha", 1), "class"),
        ("eighth class", save("Alpha", 7), "class"),
        ("signature", save("Alpha", 0, magic=0), "signature"),
        ("version", save("Alpha", 0, version=105), "version"),
        ("length", save("Alpha", 0, size=900), "length"),
        ("short", save("Alpha", 0, length=764), "765"),
        ("upload limit", save("Alpha", 0, length=8192), "8191"),
        ("bad checksum", classic_roster["1.14d-saves/Alpha.d2s"][:-1] + b"x", "checksum"),
        ("name mismatch", save("Other", 0), "name"),
    ]:
        first.write_bytes(data)
        refused(label, lambda: pp.classic_save_entries(classic_dir), reason)
    first.unlink()
    refused("missing class", lambda: pp.classic_save_entries(classic_dir), "exactly seven")
    for name in ("A", "A.B", "A--B", "ABCDEFGHIJKLMNOP"):
        bad = classic_dir / (name + ".d2s")
        bad.write_bytes(save(name, 0))
        refused("invalid name " + name, lambda: pp.classic_save_entries(classic_dir), "name")
        bad.unlink()

    warlock = d2r_dir / "TestWarlock.d2s"
    for label, data, reason in [
        ("d2r dead", d2r_save("TestWarlock", 7, status=0x08), "living"),
        ("d2r hardcore", d2r_save("TestWarlock", 7, status=0x04), "softcore"),
        ("d2r wrong level", d2r_save("TestWarlock", 7, level=98), "level-99"),
        ("d2r wrong game_version", d2r_save("TestWarlock", 7, game_version=2), "Reign of the Warlock"),
        ("d2r wrong version", d2r_save("TestWarlock", 7, version=96), "version"),
        ("d2r bad class", d2r_save("TestWarlock", 8), "class"),
        ("d2r duplicate class", d2r_save("TestWarlock", 6), "class"),
        ("d2r name mismatch", d2r_save("Other", 7), "name"),
        ("d2r bad checksum", d2r_roster["d2r-saves/TestWarlock.d2s"][:-1] + b"x", "checksum"),
    ]:
        warlock.write_bytes(data)
        refused(label, lambda: pp.d2r_save_entries(d2r_dir), reason)
    warlock.unlink()
    refused("missing d2r class", lambda: pp.d2r_save_entries(d2r_dir), "exactly eight")

print(f"{'FAILED ' + str(len(fails)) if fails else 'all passed'}")
sys.exit(1 if fails else 0)
