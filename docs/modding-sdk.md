# Typed Binary Wasm Mod SDK & Developer Guide

This guide covers the **Auto-Generated Binary Wasm Mod SDK** (`MOD_BIN_ABI_VERSION = 1`) for
building gameplay, networking, item-inspection, automap, and world-interaction mods in **Rust**
(`no_std` + `alloc`), **TypeScript / AssemblyScript**, **C / C++**, **Go (TinyGo)**, **C# (Wasm)**,
or any other language that compiles to Core WebAssembly (`wasm32-unknown-unknown`).

For Tier 1 data patches (`mod.toml` TSV/JSON/shader overrides) and Tier 3 native Rust plugins, see
[`docs/modding.md`](modding.md). For the full browsable opcode and API reference, see the offline
[Mod Wiki](mod-wiki/index.md).

---

## Architecture: The 2-Layer Mandatory Binary Wasm Model

The modding runtime in `d2-proto` (`d2-mod` + `d2-gs`) uses a mandatory little-endian binary ABI
(`MOD_BIN_ABI_VERSION = 1`) across all Wasm packet hooks, world-unit queries, and automap overlay
channels:

- **Zero JSON on the packet and world hot path** — unmodded gameplay and unsubscribed packets pay
  ~1 ns (a single relaxed atomic bit test on a 256-bit opcode mask), and subscribed packets cross
  the Wasm boundary as compact little-endian binary buffers.
- **Mod authors never fight raw bit-aligned D2GS wire streams** — the host decodes D2GS packets
  (including the 5 bit-packed S2C item/NPC/state packets using installed game tables) into flat
  little-endian structs and re-encodes modified or injected binary payloads back to wire bytes.
- **No WASI or JIT is required** — every mod is a portable Core `wasm32` module executed inside
  `wasmi` with strict per-call fuel budgets and memory limits.

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ Layer 2: Auto-Generated Dual Binary SDKs (`tools/gen_mod_sdk.py`)            │
│   • Rust (`no_std` + `alloc`): `mods/sdk/rust/` (`d2r-mod-sdk`, MIT)         │
│   • TypeScript / AssemblyScript: `mods/sdk/ts/` + `assemblyscript/d2r_host`  │
│   • `BinReader` / `BinWriter` matching `d2-proto` `MOD_BIN_ABI_VERSION = 1`  │
│   • Typed `onWalk` / `onS2CItemWorld` / `onUnitHit` / `send*` / `PacketRouter`│
├──────────────────────────────────────────────────────────────────────────────┤
│ Layer 1: Portable Core Wasm Binary ABI (`d2-mod::wasm_host` + `binary.rs`)   │
│   • 14 Host imports in module `"d2r_host"`                                   │
│   • 9 Guest exports (`memory`, `d2r_mod_alloc`, `d2r_mod_init`,              │
│     `d2r_mod_on_packet`, `d2r_mod_on_net_message`, `d2r_mod_invoke`, …)      │
│   • Callable directly from C, C++, TinyGo, Zig, C# Wasm, AssemblyScript      │
└──────────────────────────────────────────────────────────────────────────────┘
```

All generated SDK files under [`mods/sdk/`](../mods/sdk/) are produced deterministically from
`d2-proto` (`spec/d2gs/catalogue.toml`, `d2r_mod_*.toml`, `d2gs_messages.rs`, `mod_packets/`,
`binary.rs`, `wasm_host.rs`, and `net.rs`), covering all **103 C2S** and **146 S2C** D2GS packets,
the 5 trailing `Option<Decoded...>` bit-packed S2C decoders, 24-byte `WorldUnit` records, and
binary Automap/Pathing overlay payloads.

---

## Quickstart & Mod Package Layout

Every Wasm mod lives in its own folder under your mods directory (`mods/<mod-id>/`):

```text
mods/combat-toolkit/
├── mod.toml       # Manifest (id, version, wasm_module, optional [hooks])
└── mod.wasm       # Compiled Core wasm32 module
```

Minimal `mod.toml`:

```toml
id = "combat-toolkit"
name = "Combat Toolkit"
version = "0.1.0"
min_version = "0.1.0"    # Minimum peer version checked during 0xE9/0xEA/0xEB handshake
required = false         # Set true if clients must have this mod to join the server
wasm_module = "mod.wasm"

# Optional declarative opcode subscriptions (also merged with dynamic subscribe_packet calls)
[hooks]
c2s_opcodes = [0x01, 0x15]   # C2S Walk, C2S Chat
s2c_opcodes = [0x0C, 0x9C]   # S2C UnitHit, S2C ItemWorld
```

Complete working binary examples live under:

- **Rust (`wasm32-unknown-unknown`, `no_std` + `alloc`)**: [`mods/sdk/examples/rust-combat-toolkit/`](../mods/sdk/examples/rust-combat-toolkit/)
- **TypeScript / AssemblyScript**: [`mods/sdk/examples/ts-combat-toolkit/`](../mods/sdk/examples/ts-combat-toolkit/)

---

## Canonical Binary Wire Format (`MOD_BIN_ABI_VERSION = 1`)

### Packet Frame Encoding

Every packet buffer passed into `d2r_mod_on_packet`, returned via `set_packet_output`, or sent via
`send_packet` uses a 3-byte header followed by the flat packet struct fields in declaration order
(no outer wrapper enum):

```text
Offset  Size  Type   Field
------  ----  -----  ------------------------------------------------
0       1     u8     abi_ver = 1 (MOD_BIN_ABI_VERSION)
1       1     u8     dir     (0 = C2S, 1 = S2C)
2       1     u8     opcode  (D2GS packet opcode, 0x00..=0xFF)
3..     var   bytes  Flat struct fields in declaration order (little-endian)
```

Field encoding rules (shared across `d2-proto`, `mods/sdk/rust/`, and `mods/sdk/ts/`):

| Type | Binary Representation |
| --- | --- |
| `bool` | `1 byte`: `0` = false, `1` = true |
| `u8`, `i8` | `1 byte` |
| `u16`, `i16` | `2 bytes` little-endian |
| `u32`, `i32`, `f32` | `4 bytes` little-endian |
| `u64`, `i64`, `f64` | `8 bytes` little-endian |
| `Option<T>` | `1 byte` tag (`0` = `None`, `1` = `Some`) followed by `T` when `1` |
| `String`, `Vec<u8>` | `u16 LE` byte length + raw bytes |
| `Vec<T>` | `u16 LE` element count + `count` encoded `T` values |
| `[T; N]` | `N` inline encoded `T` values (no length prefix) |
| `enum` | `u8` discriminant + variant fields in declaration order |

Maximum binary packet buffer size is `MAX_MOD_PACKET_BIN = 65_536` bytes (64 KiB).

### Bit-Packed S2C Packets with Host-Decoded Trailing Fields

Five variable-length bit-packed S2C packets carry an additional trailing `Option<Decoded...>`
struct decoded by the host from the installed game tables (when tables are loaded):

| Opcode | Packet Struct | Trailing Binary Field |
| --- | --- | --- |
| `0x9C` | `s2c::ItemWorld` | `decoded: Option<DecodedItem>` (item code, quality, ilvl, sockets, stats, affixes) |
| `0x9D` | `s2c::ItemOwned` | `decoded: Option<DecodedItem>` (item code, owner, quality, ilvl, sockets, stats) |
| `0xAC` | `s2c::AssignNpc` | `decoded: Option<DecodedAssignBits>` (NPC mods, name seed, minion/champion flags) |
| `0xA8` | `s2c::SetState` | `decoded: Option<Vec<DecodedStateStat>>` (decoded active state stat values) |
| `0xAA` | `s2c::AddState` | `decoded: Option<Vec<DecodedUnitState>>` (decoded unit state stat entries) |

When returning `Modify` on one of these packets, you can mutate the decoded fields and re-encode
into canonical binary — the host rebuilds the exact bit-packed D2GS frame automatically.

---

## 1. On-Demand 256-Bit Opcode Subscription (`Allow` / `Block` / `Modify`)

The host maintains two lock-free 256-bit masks (`AtomicOpcodeMask`, one for C2S and one for S2C).
When a packet arrives on the wire, the host checks `mask.contains(opcode)` first:

- If **bit is 0**: the packet skips binary encoding and Wasm completely.
- If **bit is 1**: the host decodes the packet via `d2-gs` into canonical binary ABI v1, passes
  `(bin_ptr, bin_len)` into `d2r_mod_on_packet(dir, opcode, peer_id, bin_ptr, bin_len)`, and applies
  your verdict:
  - `0` (**`Allow`**): forward unchanged (zero re-encoding on the Wasm boundary).
  - `1` (**`Block`**): drop/suppress the packet completely.
  - `2` (**`Modify`**): read mutated binary bytes previously written via `d2r_host.set_packet_output`,
    validate the header + fields, and re-encode bit-aligned wire bytes.

Calling any typed `on*` method in the Rust or TypeScript SDK automatically calls
`d2r_host.subscribe_packet(dir, opcode)` during `d2r_mod_init()`.

### Rust (`mods/sdk/rust`, `d2r-mod-sdk`, `no_std` + `alloc`)

```rust
use d2r_mod_sdk::{ModApp, PacketVerdict, export_wasm_mod, log_debug, log_info};

fn init(app: &mut ModApp) {
    // C2S 0x01 Walk — auto-subscribes C2S 0x01
    app.on_walk(|_ctx, mut walk| {
        let (x, y) = (walk.x & !1, walk.y & !1);
        if (x, y) != (walk.x, walk.y) {
            walk.x = x;
            walk.y = y;
            PacketVerdict::Modify(walk)
        } else {
            PacketVerdict::Allow
        }
    });

    // S2C 0x9C ItemWorld — inspect host-decoded item stats from binary ABI v1
    app.on_s2c_item_world(|_ctx, item_pkt| {
        if let Some(ref item) = item_pkt.decoded
            && let Some(ref code) = item.code
        {
            log_debug(&format!(
                "ground item id={} code={code} ilvl={:?} stats={}",
                item.id,
                item.ilvl,
                item.stats.len()
            ));
        }
        PacketVerdict::Allow
    });

    // S2C 0x0C UnitHit — auto-subscribes S2C 0x0C
    app.on_unit_hit(|ctx, hit| {
        if hit.life <= 16 {
            log_info(&format!(
                "Unit {} nearly dead (life={}/128, peer={})",
                hit.unit_id, hit.life, ctx.peer_id
            ));
        }
        PacketVerdict::Allow
    });
}

export_wasm_mod!(init);
```

### TypeScript / AssemblyScript (`mods/sdk/ts/sdk.ts`)

```ts
import { D2RMod, PacketVerdict } from "../../ts/sdk";

export function setup(mod: D2RMod): void {
  // C2S 0x01 Walk: auto-subscribes C2S 0x01 and snaps odd coordinates to even subtiles.
  mod.onWalk((_ctx, walk) => {
    const x = walk.x & ~1;
    const y = walk.y & ~1;
    if (x !== walk.x || y !== walk.y) {
      return PacketVerdict.modify({ x, y });
    }
    return PacketVerdict.allow();
  });

  // S2C 0x9C ItemWorld: read decoded item stats directly from binary ABI v1.
  mod.onS2CItemWorld((_ctx, itemPkt) => {
    const decoded = itemPkt.decoded;
    if (decoded && decoded.code) {
      mod.logDebug(
        `ground item id=${decoded.id} code=${decoded.code} ilvl=${decoded.ilvl ?? 0} stats=${decoded.stats.length}`,
      );
    }
    return PacketVerdict.allow();
  });

  // S2C 0x0C UnitHit: auto-subscribes S2C 0x0C and logs low-HP hits.
  mod.onUnitHit((ctx, hit) => {
    if (hit.life <= 16) {
      mod.logInfo(`Unit ${hit.unit_id} nearly dead (life=${hit.life}/128, peer=${ctx.peerId})`);
    }
    return PacketVerdict.allow();
  });
}
```

### C / C++ / TinyGo / C# (Layer 1 Raw Binary ABI)

Any language that targets `wasm32` can import `"d2r_host"` directly and write the 3-byte binary
header + little-endian fields without any SDK wrapper. Here is `C2S 0x01 Walk` (`x: u16 LE`,
`y: u16 LE`, 7 bytes total) in C (`clang --target=wasm32 -nostdlib -Wl,--no-entry -Wl,--export-all`):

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
    if (dir == 0 && opcode == 0x01 && bin_len >= 7) {
        // [abi_ver=1][dir=0 (C2S)][opcode=0x01][x=1200 (0x04B0 LE)][y=3400 (0x0D48 LE)]
        static const uint8_t mutated[7] = { 1, 0, 0x01, 0xB0, 0x04, 0x48, 0x0D };
        d2r_set_packet_output((int32_t)(uintptr_t)mutated, 7);
        return 2; // PacketVerdict::Modify
    }
    return 0; // PacketVerdict::Allow
}
```

> **Tip on text fields:** D2GS packet text fields (`Chat.message`, `ServerChat.message`,
> `OverheadMessage.message`, etc.) are raw UTF-8/ASCII byte buffers (`Vec<u8>` in Rust,
> `number[]`/`Uint8Array` in TS) to preserve lossless 1.14d byte round-tripping. Use
> `decode_utf8_nul` / `send_chat_text` / `send_server_chat_text` (Rust) or
> `decodeUtf8` / `stringToByteArray` / `sendServerChatText` (TS).

---

## 2. Sending Typed Packets Without Fighting Bit Alignment

Calling `d2r_host.send_packet(target_kind, target_id, opcode, bin_ptr, bin_len)` hands your
canonical binary packet buffer (`[abi_ver=1][dir][opcode][fields...]`) to the host, which encodes
the exact bit-aligned D2GS wire frame via `d2-gs` and queues or transmits it cleanly.

Recipients (`ModNetTarget`):

| Target | `target_kind` | `target_id` | Direction |
| --- | --- | --- | --- |
| `Player(unit_id)` | `0` | live player `unit_id` | Server -> single client |
| `Broadcast` | `1` | `0` | Server -> all connected clients |
| `Server` | `2` | `0` | Client -> server |

### Rust

```rust
use d2r_mod_sdk::{
    ModApp, ModNetTarget, PacketVerdict, c2s, decode_utf8_nul, send_chat_text, send_packet,
    send_server_chat_text,
};

fn register_commands(app: &mut ModApp) {
    app.on_chat(|ctx, chat| {
        let msg = decode_utf8_nul(&chat.message);
        match msg.trim() {
            "/where" => {
                let _ = send_server_chat_text(
                    ModNetTarget::Player(ctx.peer_id),
                    "Server",
                    "You are in Sanctuary.",
                    1,
                    0,
                    0,
                );
                PacketVerdict::Block
            }
            "/nudge" => {
                let _ = send_packet(ModNetTarget::Server, &c2s::Walk { x: 5120, y: 5120 });
                PacketVerdict::Block
            }
            "/hi" => {
                let _ = send_chat_text(ModNetTarget::Server, "Hello via d2r-mod-sdk!", 1, "");
                PacketVerdict::Block
            }
            _ => PacketVerdict::Allow,
        }
    });
}
```

### TypeScript

```ts
import { D2RMod, ModNetTarget, PacketVerdict, decodeUtf8, stringToByteArray } from "../../ts/sdk";

export function setupCommands(mod: D2RMod): void {
  mod.onChat((ctx, chat) => {
    const text = decodeUtf8(chat.message).trim();
    if (text === "/where") {
      // Reply directly to the sending player with an S2C 0x26 chat packet:
      mod.sendServerChatText(ModNetTarget.player(ctx.peerId), "Server", "You are in Sanctuary.");
      return PacketVerdict.block();
    }
    if (text === "/nudge") {
      // Inject a typed C2S 0x01 Walk packet in binary ABI v1:
      mod.sendWalk(ModNetTarget.server(), { x: 5120, y: 5120 });
      return PacketVerdict.block();
    }
    if (text === "/rawchat") {
      mod.sendChat(ModNetTarget.server(), {
        chat_type: 1,
        language: 0,
        message: stringToByteArray("Hello via typed sendChat!"),
        target: [],
        extra: [],
      });
      return PacketVerdict.block();
    }
    return PacketVerdict.allow();
  });
}
```

---

## 3. Dynamic `u16` `ModMessage` (`0xEC`) Channels & Custom Sub-Opcodes

Mods **never hardcode global protocol opcodes**. During the native D2R handshake (`0xE9` -> `0xEA` -> `0xEB`):

1. The server sends **`ModManifest` (`0xE9`)**, dynamically assigning every active server mod a
   session-scoped non-zero `u16` channel ID (`1..=65535`) together with its `mod_id`, `min_version`,
   and `required` flag.
2. The client replies with **`ModHandshake` (`0xEA`)** reporting its installed matching mod versions.
3. The server validates SemVer constraints and replies with **`ModReject` (`0xEB`)** (`accepted = true`
   or structured missing/outdated diagnostics).
4. Once in-game, both sides send arbitrary binary payloads (up to **16 KiB** per frame) on wire
   opcode **`0xEC` (`ModMessage`)**: `[0xEC][channel_id: u16 LE][length: u16 LE][payload]`.

When calling `send_mod_message`, passing **`channel_id = 0`** automatically sends on your own mod's
assigned session channel (read the numeric ID via `get_mod_channel_id()`). To multiplex multiple
custom message types inside your mod, prefix the payload with your own 1-byte or 2-byte sub-opcode
and serialize fields with `BinWriter` / `BinReader`.

### Rust (`0xEC` Custom Sub-Opcodes)

```rust
use d2r_mod_sdk::{ModApp, ModNetTarget, send_mod_message};

const SUB_OP_PING: u8 = 0x01;
const SUB_OP_PONG: u8 = 0x02;

fn setup_channel(app: &mut ModApp) {
    app.on_net_message(|sender_id, _channel_id, payload| {
        if let Some((&SUB_OP_PING, rest)) = payload.split_first() {
            let mut reply = Vec::with_capacity(1 + rest.len());
            reply.push(SUB_OP_PONG);
            reply.extend_from_slice(rest);
            let _ = send_mod_message(
                ModNetTarget::Player(sender_id),
                &reply,
                0, // 0 => use this mod's dynamically assigned session channel
            );
        }
    });
}
```

### TypeScript (`0xEC` Custom Sub-Opcodes)

```ts
import { BinReader, BinWriter, D2RMod, ModNetTarget } from "../../ts/sdk";

const SUB_OP_PING = 0x01;
const SUB_OP_PONG = 0x02;

export function setupChannel(mod: D2RMod): void {
  const w = new BinWriter(3);
  w.writeU8(SUB_OP_PING);
  w.writeU16(42);
  mod.sendModMessage(ModNetTarget.server(), w.toBytes(), 0);

  mod.onNetMessage((senderId, _channelId, payload) => {
    if (payload.length < 3) return;
    const r = new BinReader(payload);
    const subOp = r.readU8();
    if (subOp === SUB_OP_PING) {
      const token = r.readU16();
      const reply = new BinWriter(3);
      reply.writeU8(SUB_OP_PONG);
      reply.writeU16(token);
      mod.sendModMessage(ModNetTarget.player(senderId), reply.toBytes(), 0);
    }
  });
}
```

### Go (TinyGo) Layer 1 Example (`0xEC` Host Import)

```go
package main

import "unsafe"

//go:wasmimport d2r_host send_mod_message
func hostSendModMessage(targetKind int32, targetId uint32, channelId uint32, ptr int32, length int32) int32

func sendCustomSubOp(playerID uint32, subOp byte, body []byte) int32 {
	frame := append([]byte{subOp}, body...)
	ptr := int32(uintptr(unsafe.Pointer(&frame[0])))
	return hostSendModMessage(0 /* Player */, playerID, 0 /* own channel */, ptr, int32(len(frame)))
}
```

---

## 4. Running Game Commands (`world_command`)

The server part of a mod can run commands in the game: spawn monsters and items, move, heal, set gold or level. Add
this at the top level of `mod.toml`:

```toml
permissions = ["world.command"]
```

Call `world_command` inside the handler of a mod message, with the sender of that message. The server runs the
command after the handler returns and delivers the JSON result to the world reply handler, with the request number you
chose. Only the player who hosts the game may do this; for everyone else the call returns `-5`.

The [Mod Wiki](mod-wiki/api-wasm-abi.md#running-game-commands-world_command) has all rules, return codes and commands.

### Rust

```rust
use d2r_mod_sdk::{ModApp, ModNetTarget, send_mod_message, world_command};

const MSG_HEAL: &[u8] = b"heal";
const REQUEST_HEAL: u32 = 1;

fn setup_heal(app: &mut ModApp) {
    app.on_net_message(|player_id, _channel_id, payload| {
        if payload != MSG_HEAL {
            return;
        }
        if world_command(player_id, REQUEST_HEAL, br#"{"op":"heal"}"#) != 0 {
            let _ = send_mod_message(ModNetTarget::Player(player_id), b"not allowed", 0);
        }
    });
    // `{"healed":true,"ok":true}` or `{"error":"...","ok":false}`
    app.on_world_reply(|player_id, request_id, payload| {
        if request_id == REQUEST_HEAL {
            let _ = send_mod_message(ModNetTarget::Player(player_id), payload, 0);
        }
    });
}
```

`export_wasm_mod!` exports `d2r_mod_on_world_reply` for you.

### AssemblyScript

```ts
import {
  TARGET_PLAYER, d2r_mod_alloc, d2r_mod_dealloc, readBytes, readUtf8, sendModMessageBytes, sendModMessageUtf8,
  worldCommandUtf8,
} from "../../ts/assemblyscript/d2r_host";

export { d2r_mod_alloc, d2r_mod_dealloc };

export function d2r_mod_init(): void {}

export function d2r_mod_on_net_message(playerId: u32, _channelId: u32, ptr: i32, len: i32): i32 {
  if (readUtf8(ptr, len) == "heal" && worldCommandUtf8(playerId, 1, '{"op":"heal"}') != 0) {
    sendModMessageUtf8(TARGET_PLAYER, playerId, 0, "not allowed");
  }
  return 0;
}

export function d2r_mod_on_world_reply(playerId: u32, _requestId: u32, ptr: i32, len: i32): i32 {
  sendModMessageBytes(TARGET_PLAYER, playerId, 0, readBytes(ptr, len));
  return 0;
}
```

Build with `--use abort=`, as in the [toolchain table](#toolchain-quick-reference). Without it, the module imports
`env.abort`, which the mod host does not have, and does not load.

With `D2RMod` from `sdk.ts`, use `worldCommand` and `onWorldReply`, and call `handleWorldReply` from the export.

---

## 5. Binary World Queries (`WorldUnit`, 24-Byte Records) & Corpse Transport

Mods can inspect all live monsters and corpses on-demand and coordinate physics or telekinetic
corpse displacement cleanly with the server's collision map:

### `query_monsters_and_corpses` Binary Layout

Header (3 bytes): `[abi_ver: u8 = 1][count: u16 LE]`, followed by `count` fixed **24-byte**
little-endian `WorldUnit` records (`WORLD_UNIT_RECORD_LEN = 24`):

| Offset | Size | Type | Field |
| --- | --- | --- | --- |
| `0` | `4` | `u32 LE` | `unit_id` |
| `4` | `2` | `u16 LE` | `class_id` |
| `6` | `1` | `u8` | `rarity` (`0` Normal, `1` Champion, `2` Unique, `3` SuperUnique/Boss, `4` Minion) |
| `7` | `1` | `u8` | `flags` (`bit 0 = alive`, `bit 1 = is_corpse`, `bit 2 = airborne`) |
| `8` | `4` | `i32 LE` | `x` |
| `12` | `4` | `i32 LE` | `y` |
| `16` | `4` | `i32 LE` | `hp` |
| `20` | `4` | `u32 LE` | `reserved` (`0`) |

### Corpse Transport Host Calls

- **`set_corpse_airborne(unit_id, airborne)`** marks a dead monster corpse as in-transport (`true`)
  or grounded (`false`), preventing duplicate corpse skills while a corpse is mid-flight.
- **`land_corpse(unit_id, target_x, target_y)`** snaps `(target_x, target_y)` to the nearest valid
  walkable tile, updates the corpse's authoritative server coordinates, clears `airborne = false`,
  and returns the final landed `(x, y)` packed into `i64`:
  - `>= 0`: `x = (ret >> 32) & 0x7FFF_FFFF`, `y = (ret & 0xFFFF_FFFF) as i32`
  - `< 0`: error (`-1` unit not found / not a corpse, `-2` no world bridge, `-3` bridge error)

### Rust

```rust
use d2r_mod_sdk::{
    ModNetTarget, land_corpse, query_monsters_and_corpses, send_mod_message, set_corpse_airborne,
};

pub fn fling_nearest_corpse(dx: i32, dy: i32) {
    let Ok(units) = query_monsters_and_corpses() else { return };
    let Some(corpse) = units.iter().find(|u| u.is_corpse && !u.airborne) else { return };

    if set_corpse_airborne(corpse.unit_id, true) == Ok(true)
        && let Ok((lx, ly)) = land_corpse(corpse.unit_id, corpse.x + dx, corpse.y + dy)
    {
        let mut msg = Vec::with_capacity(13);
        msg.push(0x02); // custom sub-opcode: corpse_landed
        msg.extend_from_slice(&corpse.unit_id.to_le_bytes());
        msg.extend_from_slice(&lx.to_le_bytes());
        msg.extend_from_slice(&ly.to_le_bytes());
        let _ = send_mod_message(ModNetTarget::Broadcast, &msg, 0);
    }
}
```

### TypeScript

```ts
import { BinWriter, D2RMod, ModNetTarget } from "../../ts/sdk";

export function flingNearestCorpse(mod: D2RMod, dx: number, dy: number): void {
  const corpse = mod.queryMonstersAndCorpses().find((u) => u.is_corpse && !u.airborne);
  if (!corpse) return;

  if (mod.setCorpseAirborne(corpse.unit_id, true)) {
    const landed = mod.landCorpse(corpse.unit_id, corpse.x + dx, corpse.y + dy);
    if (landed) {
      const w = new BinWriter(13);
      w.writeU8(0x02); // custom sub-opcode: corpse_landed
      w.writeU32(corpse.unit_id);
      w.writeI32(landed.x);
      w.writeI32(landed.y);
      mod.sendModMessage(ModNetTarget.broadcast(), w.toBytes(), 0);
    }
  }
}
```

---

## 6. Binary Automap & Pathing Overlays (`automap` Module)

Both `mods/sdk/rust/` (`d2r_mod_sdk::packets::automap`) and `mods/sdk/ts/packets.ts` include
typed binary encoders/decoders for the client's Automap & Pathing overlay hooks (`abi_ver = 1`):

- `AutomapLevelInfo` (current level ID, act, seed, player subtile position, room bounds)
- `AutomapOverlayBatch` / `AutomapMarker` / `AutomapPathLine` (markers, exit vectors, waypoints,
  quest objectives, and A* path lines rendered directly onto the client automap)

See the [Automap & World API page](mod-wiki/api-automap-and-world.md) in the Mod Wiki for the
exact field layouts and hook IDs.

---

## Complete Core Wasm ABI Reference (Layer 1)

### Host Imports (module `"d2r_host"`)

| Import | Signature | Return Values & Error Codes |
| --- | --- | --- |
| `register_hook` | `(name_ptr: i32, name_len: i32, phase: i32, priority: i32, callback_id: u32) -> i64` | Positive handle ID; `-1` bad memory/UTF-8, `-2` bad phase (`0=Before, 1=Replace, 2=After`) |
| `deregister_hook` | `(handle_id: i64) -> i32` | `1` removed, `0` not found / not owned |
| `log` | `(level: i32, ptr: i32, len: i32)` | `level`: `0=Error, 1=Warn, 2=Info, 3=Debug` (max 8192 bytes) |
| `read_asset` | `(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32` | `out_cap=0` queries length; else bytes written (`-1` missing, `-2` buffer too small, `-3` bad memory) |
| `dispatch_hook` | `(name_ptr: i32, name_len: i32, payload_ptr: i32, payload_len: i32, out_ptr: i32, out_cap: i32) -> i32` | Emits `"mod:<ns>.<event>"`; `out_cap=0` queries length (`-1` bad mem, `-2` small buf, `-3` write err, `-4` non-custom hook ID, `-5` depth > 8) |
| `send_mod_message` | `(target_kind: i32, target_id: u32, channel_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | `0` ok; `-1` bad memory/length (> 16 KiB), `-2` bad target/channel, `-3` no net sender, `-4` send failed |
| `get_mod_channel_id` | `() -> i32` | Assigned session channel ID (`1..=65535`), or `0` if unassigned |
| `subscribe_packet` | `(dir: i32, opcode: u32) -> i32` | `dir`: `0=C2S, 1=S2C`, `opcode`: `0..=255`; `0` ok, `-1` invalid argument |
| `set_packet_output` | `(ptr: i32, len: i32) -> i32` | Supplies mutated canonical binary packet (`abi_ver=1`, max `MAX_MOD_PACKET_BIN` = 64 KiB) before returning `2` (`Modify`); `0` ok, `-1` invalid memory/length |
| `send_packet` | `(target_kind: i32, target_id: u32, opcode: u32, bin_ptr: i32, bin_len: i32) -> i32` | Sends canonical binary packet (`abi_ver=1`, max 64 KiB); `0` ok, `-1` bad memory/length, `-2` bad target/opcode, `-3` no net sender, `-4` encode/send failed |
| `query_monsters_and_corpses` | `(out_ptr: i32, out_cap: i32) -> i32` | `out_cap=0` queries binary byte length (`3 + 24 * count`); else writes `[abi_ver=1][count: u16 LE][24-byte WorldUnit records...]` (`-1` no bridge/query err, `-2` small buf, `-3` write err) |
| `world_command` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Needs `permissions = ["world.command"]`; `0` queued, `-1` bad memory/length (1 to 16,380 bytes), `-3` second command in this callback, `-5` not permitted |
| `set_corpse_airborne` | `(unit_id: u32, airborne: i32) -> i32` | `1` updated, `0` not a dead monster corpse, `-2` no world bridge, `-3` bridge error |
| `land_corpse` | `(unit_id: u32, target_x: i32, target_y: i32) -> i64` | `>= 0`: `((x & 0x7FFF_FFFF) << 32) \| (y & 0xFFFF_FFFF)`; `-1` not a corpse, `-2` no bridge, `-3` error |

### Guest Exports

| Export | Signature | Requirement |
| --- | --- | --- |
| `memory` | Linear memory | Required (max 16 MiB default) |
| `d2r_mod_alloc` | `(len: i32) -> i32` | Required; allocates `len` bytes for host-written buffers |
| `d2r_mod_dealloc` | `(ptr: i32, len: i32)` | Optional; frees host-allocated input/output buffers |
| `d2r_mod_init` | `()` | Required; called once on enable (`init_fuel = 10_000_000`) |
| `d2r_mod_shutdown` | `()` | Optional; called on disable (`cleanup_fuel = 250_000`) |
| `d2r_mod_invoke` | `(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64` | Required if using `register_hook` (`fuel_per_call = 5_000_000`) |
| `d2r_mod_on_net_message` | `(sender_id: u32, channel_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Optional; inbound `0xEC` mod messages (`>= 0` ok, `< 0` error) |
| `d2r_mod_on_world_reply` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Required when using `world_command`; receives the JSON result (`>= 0` ok, `< 0` error) |
| `d2r_mod_on_packet` | `(dir: i32, opcode: u32, peer_id: u32, bin_ptr: i32, bin_len: i32) -> i32` | Optional; subscribed packets in binary ABI v1 (`0=Allow, 1=Block, 2=Modify`) |

---

## Toolchain Quick Reference

| Language | Recommended Build Command | SDK Entry Point |
| --- | --- | --- |
| **Rust (`no_std` + `alloc`)** | `cargo build --target wasm32-unknown-unknown --release` | `mods/sdk/rust` (`d2r-mod-sdk`, zero dependencies, MIT) |
| **AssemblyScript / TS** | `asc assemblyscript_mod.ts -o mod.wasm --optimize --runtime minimal --exportRuntime --use abort=` | `mods/sdk/ts/assemblyscript/d2r_host.ts` + `mods/sdk/ts/sdk.ts` |
| **C / C++ (Clang)** | `clang --target=wasm32 -O2 -nostdlib -Wl,--no-entry -Wl,--export-dynamic mod.c -o mod.wasm` | Layer 1 `"d2r_host"` imports |
| **Go (TinyGo)** | `tinygo build -target=wasm-unknown -no-debug -o mod.wasm .` | `//go:wasmimport d2r_host ...` |
| **C# (.NET / Wasm)** | NativeAOT-LLVM / Wasm target with `[DllImport("d2r_host")]` & `[UnmanagedCallersOnly]` | Layer 1 `"d2r_host"` imports |

---

## Regenerating & Verifying the SDK & Mod Wiki

Whenever `d2-proto`'s `spec/d2gs/catalogue.toml`, `d2gs_messages.rs`, `mod_packets/`, `binary.rs`,
or `wasm_host.rs` changes, regenerate and validate both SDKs and the Mod Wiki deterministically
with Python 3 (standard library only):

```bash
# Regenerate all Rust, TypeScript, and AssemblyScript Binary SDK files
python tools/gen_mod_sdk.py

# Verify generated SDK files match d2-proto byte-for-byte (CI check)
python tools/gen_mod_sdk.py --check

# Run SDK generator self-tests (determinism, binary ABI v1 invariants, full opcode/field coverage)
python tools/gen_mod_sdk.py --test

# Regenerate & verify the offline Mod Wiki (Markdown + static HTML)
python tools/gen_mod_wiki.py --check
python tools/gen_mod_wiki.py --test
```

Pass `--d2-proto <PATH>` or set `D2R_PROTO_DIR` if your `d2-proto` checkout is not a direct sibling
of `d2r-client`.
