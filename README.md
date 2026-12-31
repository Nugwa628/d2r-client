# d2r-client

[![License](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](https://github.com/5andr0/d2r-client/blob/main/LICENSE)
[![Discord](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fdiscord.com%2Fapi%2Fv10%2Finvites%2FSaaFAgVAN5%3Fwith_counts%3Dtrue&query=%24.approximate_presence_count&suffix=%20online&label=&logo=discord&logoColor=ffffff&color=7389D8&labelColor=6A7EC2)](https://discord.gg/SaaFAgVAN5)
![Status](https://img.shields.io/badge/status-work%20in%20progress-yellow)
![Development](https://img.shields.io/badge/development-alpha-orange)

## Battle.net login check

`d2r-client` ships no game data and requires an installed copy of **Diablo II: Resurrected**.
At startup the client checks your Battle.net ClientSdk `cookie.bin` locally to verify your session
and entitlements (including Reign of the Warlock).

- **Windows:** `cookie.bin`, `MachineGuid`, and the volume serial of the drive holding your
  Diablo II: Resurrected installation are read automatically.
- **Linux and macOS:** pass `--cookie-path <PATH>`, `--machine-guid <GUID>`, and
  `--volume-serial <HEX>` from the Windows machine or Wine prefix that owns your Battle.net
  install. `--volume-serial` accepts an 8-digit hex serial (`XXXXXXXX` or `vol` output
  `XXXX-XXXX`), with an optional `0x` prefix.

To print `--machine-guid` and `--volume-serial`, run `ids.cmd` or `ids.sh` (shipped in the
release package and at the repository root):

- **Windows:** run `ids.cmd` (or pass a path on the D2R drive, e.g. `ids.cmd "D:\Games\Diablo II Resurrected"`).
- **Linux / macOS (Wine prefix, without launching Wine):** run `./ids.sh /path/to/wineprefix` (or
  set `WINEPREFIX`; pass `--with-cookie` to also locate `--cookie-path`, or `-d <LETTER>` for a
  non-`C:` drive).
- **Wine:** run `wine cmd /c ids.cmd` (optionally with a path on the D2R drive).

When connecting to a realm or host that uses the TLS login proof (`--realm-proof-ca`), only a
session-bound **zero-knowledge proof** is sent to the server, so the cookie signature (the actual
credential) never leaves your machine; `MachineGuid` and the volume serial are sent only as a hash.

## Windows x64 package

Use a local Diablo II: Resurrected installation and DirectX 12. For a **published ZIP**,
compare its SHA-256 with the release's `.zip.sha256` file before extracting it to a fresh local
folder. Run `Play.cmd` for 1.14d TCP/IP or `Play.cmd --check` to check the packaged client and
server offline. Follow the instructions for that tag. Older packages may have `Play-TCPIP.cmd`
and `Play-MadWars.cmd` and lack the gateway components below.

### Development package

The development layout adds five fixed presets alongside `Play.cmd`. Run a preset without
arguments to play or with `--check` to verify files offline. Keep the whole package together.

| Launcher | Where you play | Characters |
| --- | --- | --- |
| `Play-1.14d-TCPIP.cmd` | Private game, Host Game or Join | `1.14d-saves` (v96), including seven level-99 expansion saves |
| `Play-3.4-TCPIP.cmd` | Private game, Host Game or Join | Local v105 hero and shared stash in `d2r-saves` (build **95032**) |
| `Play-1.14d-MadWars-online.cmd` | Third-party 1.14d realm, address looked up at launch | MadWars roster |
| `Play-1.14d-Gateway.cmd` | Private realm on this PC, requires classic 1.14d archives | Local 1.14d realm roster |
| `Play-3.4-Gateway.cmd` | Private realm on this PC, requires matched client, launcher, gateway and server plus build **95032** | Local 3.4 realm roster |

Both Gateway presets use `LocalRealm.ps1` to start and stop the bundled services. Each keeps
its own database at `%LOCALAPPDATA%\d2r-client\realms\<version>\realm.redb`. Online characters
belong to the realm. The 3.4 private realm uploads neither your local hero nor your local stash.

**Join only hosts you trust.** With `Play-3.4-TCPIP.cmd`, even **Join** uploads your hero
and the **entire shared stash** for that hero's mode. The host can replace both local
copies. Keep separate backups outside the play folders and use only disposable copies.
See [3.4 save setup](docs/native-play.md#play-a-34-character-locally) before playing.

For custom options use `Play.cmd --help`. `Play.cmd --tcpip --d2r --shared-stash` selects 3.4
TCP/IP with shared stash and `Play.cmd --server HOST` selects a 1.14d realm. See the [play guide](docs/native-play.md)
for package checks, private realm setup and direct client commands, the
[Loot filter guide](docs/loot-filter.md) for in-game filter profiles, PlugY and BH external filter
files, glow highlights and custom drop sounds, and the [Modding guide](docs/modding.md) for
data-driven patches, sandboxed WebAssembly (`wasmi`) plugins, native Rust plugins, and custom
inter-mod hooks.

**Upgrading from loose 1.14d saves?** Extract the ZIP into a fresh folder. With the client
closed, copy your own loose `.d2s` files into `1.14d-saves` beside `d2r-client.exe`.
Keep the originals and skip any name conflicts. The client ignores loose files and never
moves them automatically. Keep both play folders separate from retail saves.
See [local save folders](docs/native-play.md#local-save-folders) before playing.

See the [Windows x64 release guide](docs/releases.md) for
protected tags, server and gateway pins, the GPU gate and the ZIP checksum.

## Development commands

The direct game connection uses a ticket from MCP_JOINGAME. Use `play` to open the gameplay
panels with the installed HD art and layouts, or `attach` for the interactive protocol console.

~~~text
d2r-client.exe attach ADDRESS GAME_HASH GAME_TOKEN CLASS CHARACTER
d2r-client.exe play ADDRESS GAME_HASH GAME_TOKEN CLASS CHARACTER
d2r-client.exe --ui-preview
~~~

Use decimal game hash, game token, and character class. Once the world loads,
the console accepts walk X Y, run X Y, skill ID, cast X Y, cast-on TYPE ID,
read, hud, items, monsters, and quit. The item listing shows the server
instance ID, inventory name, position and icon path. The monster listing
shows instance IDs, names, model paths and server coordinates in subtiles.
An unresolved entry stays visible. Use the installed game assets for lookups.

In the window, I or B opens inventory, C opens the character sheet, and T
opens the skill tree. Inventory and the skill tree share the right side.
Click a skill button on the lower HUD to open that hand's picker. The HUD
updates the selected skill when the server confirms it. Esc dismisses the
current panel. The offline UI preview uses sample character and inventory
values to display the same panels without a game ticket.

The d2-proto crates own the layout specs for the implemented
subsets of BNCS, MCP and D2GS. Its generated readers and writers are checked
against the recorded frames and byte fixtures. The game reader handles observed
Act I entry framing, player assignment, act loading, movement, item and monster
updates, and character skill and stat updates. Items and monsters retain their
server instance IDs. Inventory and belt pictures come from the installed item
catalogue. Monster class IDs resolve to table names and HD entities. Live
walks passed in Classic and Expansion
mode on the private 1.14d test realm. Additional packet bodies and compressed
game streams need separate verification.

The protocol and file-format codecs (`d2-gs`, `d2-items`, `d2-tables`, `d2-bnet`) and the `d2hero` save
tool live in the [d2-proto](https://github.com/5andr0/d2-proto) repository.
`Cargo.toml` pins it by revision; inside the `d2/` layout the committed
`.cargo/config.toml` points the pin at the sibling `d2-proto` checkout. The
layouts are generated there from the TOML specs under `spec/` (`cargo xtask gen`).

The production client and launcher (`tools/d2r-realm`) disable defaults on `d2-gs` and `d2-bnet` and select
only `client` (C->S encoders and S->C decoders). The engine depends on `d2-proto` only for the shared `d2-mod`
crate (no wire protocol crates). Realm protocol
choices such as the MCP ladder type of the lobby's `LadderChoice` stay in this repository.

- The optional `wire-raw-send` diagnostic enables `d2-gs/server` to validate raw console frames.
  `--all-features` includes it. Ordinary builds, including `world`, refuse raw frames.
- Client tests enable `server` (the reverse direction) on both crates and `fixtures` on `d2-gs`.
- The standalone `tools/d2r-stage-server` workspace selects `d2-gs/server` for its offline server.
  Its tests also enable `client`. The game client shares only the scene crate with this tool.

`d2_gs::d2gs_messages` types every D2GS message of 1.14d in both
directions: 146 server ids and 102 client ids. `decode_world_typed` (which the
session uses) returns a frame that no hand-written decoder takes as
`WorldEvent::Message`. `Session::send_message` sends any `ClientMessage`.

Wire references include the MephisTools 1.14 schema at
173e55723b90a37aa8baabe913cd8e4dfb3fb9b4, BNETDocs protocol headers and
packet documentation, and diablo2-web's framing observations at
b6d768ca6ddce7a23f438b8319168d235e7255de. The Act I framing subset was
cross-checked against a local 1.14d server stream.

## Checkout layout

The repositories build side by side under one layout root:

~~~text
d2/
  .cargo/config.toml   [net] only (a [patch] here would reach every workspace below d2/)
  d2r-engine/          shared engine libraries
  d2r-client/          connected client (depends on d2r-engine)
  d2-proto/            protocol and file-format crates
  casc-reader-rs/      CASC reader pinned by d2r-engine
  dxbc-shader-translator/  separate executable pinned by d2r-client
  d2r-es/              Evil Survivors and the offline viewer (depends on d2r-engine)
~~~

Products pin d2r-engine as a git dependency by `rev`. The `[patch]` section in the committed
`.cargo/config.toml` of d2r-client and d2r-es builds the sibling checkout instead, one line per engine
crate. Their `Cargo.lock` is resolved that way, so they need the sibling `d2r-engine` checkout:

~~~toml
[patch."https://github.com/5andr0/d2r-engine"]
d2r-render = { path = "../d2r-engine/crates/d2r-render" }
~~~

The same files (and d2r-engine's) carry commented `[patch.crates-io]` lines for editing a fork checkout in
`d2/forks/`.

The [release gate](scripts/release_gate.py) and the [packager](scripts/package_playtest.py) live in `scripts/`.
The gate runs its GPU legs through a host GPU runner (the `gpu_run` setting, `D2R_GPU_RUN_PY`).

## Special thanks

- Thanks to The Phrozen Keep community for its work on classic game mechanics. See [third-party notices](NOTICE.md).
- [D2ItemToolkit](https://github.com/ResurrectedTrader/D2ItemToolkit) by Resurrected Trader was our reference for item tooltip wording, line order, colors and set states (see `CREDITS.md`).

The client builds on d2r-engine; its README and `CREDITS.md` thank the research foundations of the engine
(map, model, particle, archive and shader work).

### Classic Warlock

Special thanks to **Legbreak** ([CaptainLegbreak](https://github.com/CaptainLegbreak)) for the Warlock / Reign of the Warlock backport reference work ([Iblis-2R](https://github.com/CaptainLegbreak/Iblis-2R) / [Iblis-2R-Debug](https://github.com/CaptainLegbreak/Iblis-2R-Debug)) that the classic Warlock work builds on. `Iblis-2R` and `Iblis-2R-Debug` are used strictly as a read-only reference for Reign of the Warlock rules, formulas, timing, and UI behavior; no Iblis-2R code is included.

## Licence

Copyright (C) 2026 the d2r-client contributors

Licensed under the GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`, see `LICENSE`). Third-party notices are in `NOTICE.md`.
Third-party components keep their own licences; see `CREDITS.md`, `RUSTY_ALLOC-LICENSE`, the notices in the source files and the `CREDITS.md` of d2r-engine.

The licence covers this repository's source code. It does not cover Diablo II: Resurrected content
read from a local game installation or proprietary components loaded at run time.
