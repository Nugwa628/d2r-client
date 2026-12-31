# Gameplay client changelog

## Unreleased

- The connected render host (`world`) builds on macOS (Metal) as well as Windows (DX12) and Linux (Vulkan). Unix loot and Chronicle stores resolve macOS `/var` `/tmp` `/etc` prefixes, read open-file paths with `F_GETPATH`, and rename with `renameatx_np(RENAME_EXCL)`.
- When the Battle.net sign-in is missing or has expired, Windows says so in plain words, and the exact reason is in the log before the message opens, so the launcher can explain it right away.
- Uses less main memory: the Legacy view lets go of the files the HD world loaded with, and memory freed while an area loads returns to the system at once.
- Legacy 2D: summon, mercenary and party portraits, the chat window and chat lines, message log, quest log, party, waypoint, trade, hire and imbue windows, NPC menu and speech have the same size and place as in the HD view. Before, they were about 3.5 times too large or off the screen.
- Legacy 2D: the hire and imbue windows have the Legacy side border, which leaves the life globe free, and the imbue window shows the picture of the item in it.
- Legacy 2D: the inventory shows the weapons of weapon set II.
- Legacy 2D: texts over a player's head ("!text" in chat) have the same size as in the HD view. Before, they were about 3.5 times too large.
- Legacy 2D: the optional Legacy UI pass (`D2R_LEGACY_UI_COORDINATOR=1`) draws the texts over a player's head ("!text" in chat) too.
- Legacy 2D: attacks, throws, kicks, bow shots and skills play their own animation, at the right speed and for its full length, for your hero and for other players. Before, every action showed the spell cast animation for 0.36 seconds.
- The Wasm mod SDK reads game tables and string tables cheaply for fuel-metered guests: `tsv` (zero-copy `Table` and `Picker`, `table_text`) and `jsonscan` (streaming reader for a JSON array of objects).
- The client CLI reports its workspace version with `--version` before starting the UI or connecting to a server.
- The client inherits its workspace version. [Cargo.toml](Cargo.toml) pins the protocol crates to a d2-proto revision.
- The Cargo feature for the live scene renderer is now `world`.
- The connected render host (`world`) builds and links on Linux (Vulkan) as well as Windows (DX12): `build.rs` sets `cfg(d2r_world_host)` for these systems. Linux also uses the custom allocator. Win32 diagnostics and window placement stay Windows-only. On Unix the loot, Chronicle and open-game stores use advisory file locks and no-follow opens (`unix_fs_compat`) in place of Windows share modes and mutexes, and without `D2R_GAME` or `--server-data-dir` the local TCP/IP server names the missing game folder instead of assuming the Windows install path.

## 0.1.0 baseline

- Provides a 1.14d test-realm console, a gameplay window and an offline UI preview.
- The optional renderer presents the live scene and uses its drawn bounds for pointer targets.

[Windows x64 release process](docs/releases.md)
