# Core Wasm Binary ABI & Host Imports

Tier 2 mods compile to portable Core WebAssembly (`wasm32-unknown-unknown`) executed inside
`wasmi` with strict fuel metering and linear memory limits — no JIT or WASI runtime is required.
All packet hooks, packet injections, and world-unit queries use the **mandatory canonical
little-endian binary ABI (`MOD_BIN_ABI_VERSION = 1`)** with zero JSON overhead.

## Mandatory Binary ABI v1 Encoding

Every D2GS packet passed across `d2r_mod_on_packet`, `set_packet_output`, and `send_packet`
starts with a fixed 3-byte header followed immediately by that opcode's flat struct fields in
declaration order (no outer enum wrapper):

```text
[0] abi_ver: u8  = 1            (MOD_BIN_ABI_VERSION)
[1] dir:     u8  = 0 | 1        (0 = C2S, 1 = S2C)
[2] opcode:  u8  = 0x00..0xFF   (D2GS wire opcode)
[3..] fields...                 (little-endian struct fields in declaration order)
```

| Type | Binary Encoding (`abi_ver = 1`) |
| --- | --- |
| `bool` | 1 byte (`0` = false, `1` = true) |
| `u8` / `i8` | 1 byte |
| `u16` / `i16` | 2 bytes little-endian |
| `u32` / `i32` / `f32` | 4 bytes little-endian |
| `u64` / `i64` / `f64` | 8 bytes little-endian |
| `Option<T>` | 1-byte tag (`0` = absent, `1` = present followed by `T`) |
| `String` / `Vec<u8>` | `u16 LE` byte length + raw bytes |
| `Vec<T>` | `u16 LE` element count + `count` serialized `T` values |
| `[T; N]` / tuples | `N` elements inline (no length prefix) |
| `enum` | 1-byte `u8` discriminant + variant fields |

Five bit-packed S2C packets (`0x9C`, `0x9D`, `0xAC`, `0xA8`, `0xAA`) append one trailing
`Option<Decoded...>` right after their struct fields (`0` when game `.txt` tables are absent,
`1` + decoded binary struct when tables are loaded). See [Host-Decoded Bitstreams](opcodes-s2c.md#host-decoded-bitstream-schemas).

## Host Imports (Module `"d2r_host"`)

Verified against `d2-proto/crates/d2-mod/src/wasm_host.rs` (**14 imports**):

| # | Import Name | Wasm Signature | Behavior & Return Codes |
| --- | --- | --- | --- |
| 1 | `register_hook` | `(name_ptr: i32, name_len: i32, phase: i32, priority: i32, callback_id: u32) -> i64` | Registers `callback_id` on any built-in or custom hook by UTF-8 string ID (`phase`: `0=Before, 1=Replace, 2=After`). Returns positive handle ID on success; `-1` invalid memory/UTF-8, `-2` invalid phase, `-3` runtime unavailable. |
| 2 | `deregister_hook` | `(handle_id: i64) -> i32` | Removes a hook handle owned by this mod. Returns `1` if removed, `0` if not found or not owned. |
| 3 | `log` | `(level: i32, ptr: i32, len: i32)` | Writes a UTF-8 log message (`level`: `0=Error, 1=Warn, 2=Info, 3=Debug`; max 8192 bytes). Level `0` (`Error`) is surfaced in the in-game Mods panel diagnostics. |
| 4 | `read_asset` | `(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32` | Reads unhooked base game asset bytes by virtual `data/...` path. Pass `out_cap = 0` to query required length; else copies bytes and returns length (`-1` missing/unreadable, `-2` buffer too small, `-3` invalid memory/UTF-8). |
| 5 | `dispatch_hook` | `(name_ptr: i32, name_len: i32, payload_ptr: i32, payload_len: i32, out_ptr: i32, out_cap: i32) -> i32` | Emits a custom inter-mod hook (`"mod:<namespace>.<event>"`) with a binary or structured payload. Pass `out_cap = 0` to query mutated length; else writes bytes (`-1` invalid memory/UTF-8, `-2` buffer too small, `-3` memory write failed, `-4` non-custom hook ID, `-5` recursion depth > 8). |
| 6 | `send_mod_message` | `(target_kind: i32, target_id: u32, channel_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Sends an outbound `0xEC` `ModMessage` frame (max `16384` bytes). `target_kind`: `0=Player(target_id)`, `1=Broadcast`, `2=Server`. Passing `channel_id = 0` routes on this mod's dynamically assigned channel. Returns `0` ok, `-1` bad memory/length, `-2` bad target/channel, `-3` no net sender, `-4` send failed. |
| 7 | `get_mod_channel_id` | `() -> i32` | Returns this mod's dynamically assigned non-zero session channel ID (`1..=65535`), or `0` if unassigned. |
| 8 | `subscribe_packet` | `(dir: i32, opcode: u32) -> i32` | Dynamically sets a bit in this mod's 256-bit opcode subscription mask during `d2r_mod_init()` (`dir`: `0=C2S, 1=S2C`, `opcode`: `0..=255`). Returns `0` ok, `-1` invalid arguments. |
| 9 | `set_packet_output` | `(ptr: i32, len: i32) -> i32` | Stages mutated canonical binary ABI v1 packet bytes (`[1, dir, opcode, ...fields]`, max `65536` bytes) during `d2r_mod_on_packet` before returning `2` (`Modify`). Returns `0` ok, `-1` invalid memory/length. |
| 10 | `send_packet` | `(target_kind: i32, target_id: u32, opcode: u32, bin_ptr: i32, bin_len: i32) -> i32` | Injects a canonical binary ABI v1 D2GS packet (`[1, dir, opcode, ...fields]`, max `65536` bytes) encoded through `d2-gs`'s official bit-aligned codec to `target_kind`/`target_id`. Returns `0` ok, `-1` bad memory/length, `-2` bad target/opcode, `-3` no net sender, `-4` encode/send failed. |
| 11 | `query_monsters_and_corpses` | `(out_ptr: i32, out_cap: i32) -> i32` | Queries live monsters and corpses in canonical binary ABI v1 format (`[abi_ver=1][count: u16 LE]` + `count` x 24-byte LE `WorldUnit` records). Pass `out_cap = 0` to query length; else writes bytes (`-1` no bridge/query error, `-2` buffer too small, `-3` memory write error). |
| 12 | `world_command` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Runs a game command, a UTF-8 JSON object with `op`, for the player whose mod message is being handled. Needs `permissions = ["world.command"]`. Returns `0` queued, `-1` bad memory/length, `-3` second command in this callback, `-5` not permitted. See [Running Game Commands](#running-game-commands-world_command). |
| 13 | `set_corpse_airborne` | `(unit_id: u32, airborne: i32) -> i32` | Marks (`airborne != 0`) or clears (`0`) the authoritative in-transport airborne flag on a dead monster corpse. Returns `1` updated, `0` not a dead monster corpse, `-2` no world bridge, `-3` bridge error. |
| 14 | `land_corpse` | `(unit_id: u32, target_x: i32, target_y: i32) -> i64` | Snaps `(target_x, target_y)` to the nearest walkable tile, updates authoritative corpse coordinates, clears `airborne`, and returns packed `i64`: `>= 0` encodes `((x & 0x7FFF_FFFF) << 32) | (y & 0xFFFF_FFFF)`; `< 0` error (`-1` not a corpse, `-2` no bridge, `-3` bridge error). |

## Guest Exports

Exported by the guest `.wasm` module and resolved by `d2-mod::wasm_host`:

| Export Name | Signature | Required | Purpose |
| --- | --- | --- | --- |
| `memory` | `linear memory` | Yes | Guest linear memory (bounded by `WasmLimits.max_memory_bytes`). |
| `d2r_mod_alloc` | `(len: i32) -> i32` | Yes | Allocates `len` bytes in guest linear memory for host-written binary payloads. |
| `d2r_mod_dealloc` | `(ptr: i32, len: i32)` | Optional | Releases host-allocated input/output buffers after each callback (`cleanup_fuel`). |
| `d2r_mod_init` | `()` | Yes | Called once when the mod is enabled (`init_fuel`). Register hooks and packet subscriptions here. |
| `d2r_mod_shutdown` | `()` | Optional | Called before disabling the mod and deregistering its hooks (`cleanup_fuel`). |
| `d2r_mod_invoke` | `(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64` | Optional | Receives hook callbacks registered via `register_hook` (`fuel_per_call`). Returns packed `i64` flow/buffer verdict. |
| `d2r_mod_on_net_message` | `(sender_id: u32, channel_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Optional | Receives inbound `0xEC` mod-channel binary payloads routed to this mod's channel (`>= 0` ok, `< 0` error). |
| `d2r_mod_on_world_reply` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Optional | Receives the JSON result of a `world_command` (`fuel_per_call`; `>= 0` ok, `< 0` error). Required to use `world_command`. |
| `d2r_mod_on_packet` | `(dir: i32, opcode: u32, peer_id: u32, bin_ptr: i32, bin_len: i32) -> i32` | Optional | Receives decoded D2GS packets in mandatory canonical binary ABI v1 (`[1, dir, opcode, ...fields]`) for subscribed opcodes. Returns `0` (`Allow`), `1` (`Block`), or `2` (`Modify`). |

## Verdicts and 256-Bit Opcode Masks

### `d2r_mod_on_packet` Verdict Codes (`PacketVerdict`)

| Value | Variant | Behavior |
| --- | --- | --- |
| `0` | `Allow` | Forward/process the packet unchanged (zero re-deserialization on the Wasm boundary). |
| `1` | `Block` | Drop/suppress the packet completely. |
| `2` | `Modify` | Read mutated binary ABI v1 bytes staged via `set_packet_output`, validate via `d2-gs`, and re-encode wire bytes. |

### `d2r_mod_invoke` Packed `i64` Encoding

- `0`: Payload unchanged, `HookFlow::Continue`.
- `-1`: Payload unchanged, `HookFlow::Cancel` (stops remaining callbacks on this hook).
- `< -1`: Guest error code (isolated to this mod; logged and displayed in Mods panel diagnostics).
- `> 0`: Mutated payload buffer in guest linear memory:
  - Upper 32 bits: `out_ptr` (`u32`)
  - Lower 32 bits: `(cancel_bit << 31) | (out_len & 0x7FFF_FFFF)`

### `land_corpse` Packed `i64` Return

- `>= 0`: Landed walkable tile coordinate `(x, y)` where `x = (ret >> 32) & 0x7FFF_FFFF` and `y = (ret & 0xFFFF_FFFF) as i32`.
- `< 0`: Error (`-1` not a dead monster corpse, `-2` no world bridge, `-3` bridge error).

### 256-Bit `AtomicOpcodeMask` Fast Path

Packet interception uses two lock-free 256-bit bitmasks (`[AtomicU64; 4]`, one for C2S and one for S2C):

- Bit index for `opcode: u8`: word `opcode >> 6` (`0..=3`), bit `1u64 << (opcode & 63)`.
- **Unsubscribed bit (`0`)**: hot path skips binary decoding and Wasm invocation completely (`~1 ns`).
- **Subscribed bit (`1`)**: host decodes the wire frame through `d2-gs`, passes canonical binary
  ABI v1 bytes to `d2r_mod_on_packet`, and applies `Allow` / `Block` / `Modify`.
- Subscriptions from `mod.toml` (`[hooks] c2s_opcodes` / `s2c_opcodes`) and dynamic
  `d2r_host.subscribe_packet(dir, opcode)` calls during `d2r_mod_init()` are merged via bitwise OR.

## Running Game Commands (`world_command`)

A server-side Wasm mod can run commands in the game: spawn monsters and items, move, heal, set gold or level.
The commands belong to `d2-server`; the mod only passes JSON to them, so no packet or opcode is involved.

1. Allow it in `mod.toml`, at the top level: `permissions = ["world.command"]`. The server reads this from its own
   installed copy of the mod. It is never sent to or accepted from the other side.
2. Export `d2r_mod_on_world_reply`. Without it, every call returns `-5`.
3. In `d2r_mod_on_net_message`, call `world_command(player_id, request_id, ptr, len)` with the sender of that message
   and a UTF-8 JSON object such as `{"op":"heal"}`. `0` means queued. `request_id` is any number you choose.
4. After the callback returns, the server runs the command and calls `d2r_mod_on_world_reply` once with the same
   `player_id` and `request_id` and the JSON result.

### Rules

- Only the player who hosts the game can use it, in an open native D2R game. Guests, realm games and 1.14d
  connections cannot. The command always acts on the sender; a request with `name` is refused.
- One command per `d2r_mod_on_net_message` call. Inside `d2r_mod_on_world_reply`, `d2r_mod_init` and
  `d2r_mod_on_packet`, `world_command` returns `-5`.
- If `d2r_mod_on_net_message` traps or returns a negative value, the queued command is dropped.
- Requests and results have at most 16,380 bytes. That leaves 4 bytes of a mod message for a number of your own.
- The client also loads the Wasm module of a `side = "both"` mod. There, every call returns `-5`.
- A `d2-server` or `d2r-client` built without `world_command` cannot load a module that imports it.
- A mod with this permission can change saved characters. Pass on only the commands your mod needs.

### Return Codes

| Value | Meaning |
| --- | --- |
| `0` | Queued; the result follows in `d2r_mod_on_world_reply` |
| `-1` | Invalid memory, empty, or longer than 16,380 bytes |
| `-3` | A command is already queued in this callback |
| `-5` | Not permitted: no permission, no reply export, wrong callback, or the sender is not the host |

### Results and Commands

A result is `{"ok":true, ...}` with the fields below or `{"ok":false,"error":"..."}`. `life` and `max_life` are
1/256 hit points: divide by 256. Ask the running server with `{"op":"commands"}` instead of relying on a fixed list.

| `op` | Arguments | Fields of the result |
| --- | --- | --- |
| `commands` | - | `commands`: every operation with a description and a JSON schema of its arguments |
| `player` | - | `guid act level x y life max_life`; `level` is the area |
| `monster` | `guid` | `guid class mode x y level life max_life` |
| `spawn-monster` | `class`; optional `dx`, `dy`, `dead` | as `monster` |
| `spawn-corpse` | optional `class`, `count` (1 to 64), `dx`, `dy` or `x`, `y` | as `monster`, plus `corpse_selectable count guids` |
| `spawn-item` | `code`; optional `quality`, `level` | `guid code x y` |
| `warp` | `level` (area) | as `player` |
| `god` | optional `on` | `on` |
| `gold` | optional `amount`; without it, fills to the limit | `gold` |
| `heal` | - | `healed` |
| `level` | `level` (1 to 255) | `level` |
| `respec` | - | `reset` |
| `killall` | - | `killed` |
| `players` | `count` (1 to 8 or `"auto"`) | `count effective` |

The SDKs wrap this as `world_command` / `on_world_reply` (Rust), `worldCommand` / `onWorldReply` (TypeScript) and
`worldCommandUtf8` (AssemblyScript). Examples are in `docs/modding-sdk.md`; the bundled `mods/devtools/server.wat`
is a complete module.

## Execution Limits and Sandboxing

Parsed directly from `WasmLimits::default()` in `d2-proto/crates/d2-mod/src/wasm_host.rs`:

| Limit | Default Value | Description |
| --- | --- | --- |
| `init_fuel` | `10,000,000` | Fuel budget for module startup and `d2r_mod_init()` |
| `fuel_per_call` | `5,000,000` | Fuel budget per `d2r_mod_invoke`, `d2r_mod_on_packet`, `d2r_mod_on_net_message`, or `d2r_mod_on_world_reply` call |
| `cleanup_fuel` | `250,000` | Fuel budget for `d2r_mod_shutdown()` and `d2r_mod_dealloc()` |
| `max_memory_bytes` | `16,777,216` (16 MiB) | Hard cap on guest linear memory growth |
| `max_table_elements` | `10,000` | Hard cap on Wasm function table elements |
| `MAX_CUSTOM_DISPATCH_DEPTH` | `8` | Maximum nested `d2r_host.dispatch_hook` recursion depth |
| `MAX_MOD_MESSAGE_PAYLOAD` | `16,384` (16 KiB) | Maximum `0xEC` payload bytes |
| `MAX_MOD_PACKET_BIN` | `65,536` (64 KiB) | Maximum canonical binary ABI v1 bytes for `set_packet_output` / `send_packet` |

## `WorldUnit` Binary Layout (`query_monsters_and_corpses`)

`query_monsters_and_corpses` returns a 3-byte header `[abi_ver: u8 = 1][count: u16 LE]` followed by
`count` fixed **24-byte little-endian records**:

| Offset | Size | Field | Type | Notes |
| --- | --- | --- | --- | --- |
| `0..4` | 4 | `unit_id` | `u32 LE` | Live server unit GUID |
| `4..6` | 2 | `class_id` | `u16 LE` | Monster class index (`monstats.txt` record ID) |
| `6..7` | 1 | `rarity` | `u8` | `0=Normal, 1=Champion, 2=Unique, 3=SuperUnique, 4=Minion` |
| `7..8` | 1 | `flags` | `u8` | Bit 0 (`0x01`)=`alive`, Bit 1 (`0x02`)=`is_corpse`, Bit 2 (`0x04`)=`airborne` |
| `8..12` | 4 | `x` | `i32 LE` | Authoritative world tile/subtile X coordinate |
| `12..16` | 4 | `y` | `i32 LE` | Authoritative world tile/subtile Y coordinate |
| `16..20` | 4 | `hp` | `i32 LE` | Current hit points (`0` when dead) |
| `20..24` | 4 | `reserved` | `u32 LE` | Reserved (`0`) |

### Decoded `WorldUnitSnapshot` Struct Fields

| Field | Rust Type | TypeScript Type | Notes |
| --- | --- | --- | --- |
| `unit_id` | `u32` | `number` | Live server unit GUID |
| `class_id` | `u16` | `number` | Monster class index (`monstats.txt` record ID) |
| `x` | `i32` | `number` | Authoritative world tile/subtile X coordinate |
| `y` | `i32` | `number` | Authoritative world tile/subtile Y coordinate |
| `hp` | `i32` | `number` | Current hit points (`0` when dead) |
| `alive` | `bool` | `boolean` | `true` while living |
| `is_corpse` | `bool` | `boolean` | `true` when dead and targetable as a corpse |
| `airborne` | `bool` | `boolean` | `true` while in physics transport (blocks duplicate corpse skills) |
| `rarity` | `u8` | `number` | `0=Normal, 1=Champion, 2=Unique, 3=SuperUnique, 4=Minion` |

## Built-in Hook Catalog (`d2-mod`)

Any Wasm mod can hook these built-in event IDs with `register_hook(id, phase, priority, callback_id)`:

| Hook ID | Rust Marker | Payload Struct | Purpose |
| --- | --- | --- | --- |
| `asset.read_raw` | `AssetReadRaw` | `AssetReadRawPayload` | Inspect or replace raw bytes of any loaded game asset or config file by virtual path. |
| `asset.parse_json` | `AssetParseJson` | `AssetParseJsonPayload` | Modify parsed JSON configuration, layout, entity, biome, or string files in code. |
| `table.parse_tsv` | `TableParseTsv` | `TableParseTsvPayload` | Modify parsed D2 Excel `.txt` tables (`weapons.txt`, `armor.txt`, `misc.txt`, `skills.txt`, etc.) in code. |
| `localization.resolve` | `LocalizationResolve` | `LocalizationResolvePayload` | Intercept or override resolved localization strings. |
| `lifecycle.startup` | `LifecycleStartup` | `LifecycleStartupPayload` | Fired once mod initialization finishes at client startup. |
| `lifecycle.shutdown` | `LifecycleShutdown` | `LifecycleShutdownPayload` | Fired before client shutdown tears down active mods. |
| `lifecycle.world_enter` | `LifecycleWorldEnter` | `LifecycleWorldEnterPayload` | Fired when entering a game world / area. |
| `lifecycle.world_leave` | `LifecycleWorldLeave` | `LifecycleWorldLeavePayload` | Fired when leaving a game world / area. |
| `lifecycle.frame_tick` | `LifecycleFrameTick` | `LifecycleFrameTickPayload` | Fired once per frame tick (use sparingly in Wasm mods due to per-frame cost). |
| `item.tooltip_build` | `ItemTooltipBuild` | `ItemTooltipBuildPayload` | Inspect, append, or rewrite item tooltip lines. |
| `loot.evaluate` | `LootEvaluate` | `LootEvaluatePayload` | Inspect or override loot filter visibility, highlight color, and drop sound cue. |
| `shader.resolve_wgsl` | `ShaderResolveWgsl` | `ShaderResolveWgslPayload` | Supply or override WGSL source for named shader slots. |

In addition to the built-in catalog above, `d2r-client` exposes [`automap.overlay`](api-automap-and-world.md)
and `d2-server` exposes five authoritative gameplay hooks (`server.drop.roll`, `server.combat.hit`,
`server.unit.killed`, `server.skill.cast`, `server.cube.transmute`).

## Raw C Layer 1 Example (`clang --target=wasm32`)

```c
#include <stdint.h>

__attribute__((import_module("d2r_host"), import_name("subscribe_packet")))
extern int32_t d2r_subscribe_packet(int32_t dir, uint32_t opcode);

__attribute__((import_module("d2r_host"), import_name("set_packet_output")))
extern int32_t d2r_set_packet_output(int32_t ptr, int32_t len);

void d2r_mod_init(void) {
    d2r_subscribe_packet(0 /* C2S */, 0x01 /* Walk */);
}

int32_t d2r_mod_on_packet(int32_t dir, uint32_t opcode, uint32_t peer_id,
                          int32_t bin_ptr, int32_t bin_len) {
    // C2S 0x01 Walk binary ABI v1: [abi_ver=1][dir=0][opcode=0x01][x: u16 LE][y: u16 LE]
    if (dir == 0 && opcode == 0x01 && bin_len == 7) {
        uint8_t mutated[7] = { 1, 0, 0x01, (uint8_t)(1200 & 0xFF), (uint8_t)(1200 >> 8),
                                           (uint8_t)(3400 & 0xFF), (uint8_t)(3400 >> 8) };
        d2r_set_packet_output((int32_t)(uintptr_t)mutated, 7);
        return 2; // PacketVerdict::Modify
    }
    return 0; // PacketVerdict::Allow
}
```
