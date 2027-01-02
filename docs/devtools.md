# DevTools

`devtools` is a bundled mod with commands for testing in a game that you host: spawn monsters and items, travel,
heal, god mode, gold, level. It is off by default. Turn it on with `Esc` -> **Mods** -> **DevTools**.

## Where it works

Only for the player who hosts the local game. Guests cannot use it, and a realm refuses it. Without the mod the
server has no such commands.

Only games with a D2R character (3.x save) have them. A game with a 1.14d character uses the classic protocol, which has
no channel for mods.

## Commands

Type them in the chat. `/devtools` lists the commands that the running server offers.

| Example | Effect |
| --- | --- |
| `/spawn_monsters fallen 10` | Ten monsters around the hero; `corpses=on` makes dead ones |
| `/travel cold plains` | Moves the hero to an area |
| `/drop_item shako quality=unique` | Drops an item of that base with random rolls |
| `/heal`, `/god on`, `/respec`, `/killall` | |
| `/gold 5000`, `/level 90` | |
| `/players 8` | Player count for monster life and experience |

`/player` and `/monster` give life as the server keeps it, in 1/256 points.

Names may have several words and end where a number begins. `name=value` sets any argument, whatever its place.

A command belongs to the game in which it was asked for. When that game ends, what is left of it is refused, also when
the same hero enters another game at once.

With [Clanker](clanker.md) switched on, the same commands are its tools. They exist only while DevTools runs in the
game; they disappear when the game ends.

## Parts

| Part | Where |
| --- | --- |
| Client side: list of commands, tools, chat line | `src/mods/devtools/` |
| Game window side | `src/presentation/window/devtools.rs` |
| Server side | `mods/devtools/server.wasm`, source `server.wat` |

Both sides talk over the mod's own channel of the mod protocol; the game's own packets stay as they are. Each message
is a request number (4 bytes, little endian) followed by a JSON object, for example
`{"op":"spawn-monster","class":19,"dx":3,"dy":0}`. The answer has the same number and either `"ok": true` with the
result or `"ok": false` with an `"error"`. `{"op":"commands"}` with the number 0 asks for the list of commands.

The Wasm module passes requests to the server's host function `world_command`, which needs the permission
`world.command` in `mod.toml`. The server checks there that the sender hosts the game. Other mods can use the same
function: see [Running Game Commands](mod-wiki/api-wasm-abi.md#running-game-commands-world_command).

While the mod is on, the client keeps the server side in `mods/devtools`. It replaces only files that it wrote there
itself, which it lists in `written-by-client.sha256`. When you have your own files there, they stay and the mod does not
switch on.

## Test scripts

With test drivers on and `D2R_DEVTOOLS_STDIN=1`, the client reads one JSON object per line from its standard input,
for example `{"id": 1, "op": "heal"}`, and answers with a line that starts with `devtools: `. The operation `ready`
returns the commands that can run. `scripts/gpu_harness/devtools.py` does this for the harness.
