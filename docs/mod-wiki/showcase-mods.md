# Showcase Mods & Binary SDK Examples

The repository ships bundled showcase mods and copy-pasteable binary Wasm SDK examples
in both **Rust (`mods/sdk/rust/`)** and **TypeScript / AssemblyScript (`mods/sdk/ts/`)**.

## `ragdoll-physics`

> **Credits & Original Inspiration:** Full credit goes to **4Spartah**, creator of the original
> [D2R Ragdoll Physics Mod](https://www.nexusmods.com/diablo2resurrected/mods/1402) on Nexus Mods.

Adds articulated death ragdolls, directional hit-lean recoil, spell blast and vortex force
fields, and reactive world props (`mods/ragdoll-physics/`, implementation in `src/mods/ragdoll_physics.rs`):

- **Author:** `Idea by 4Spartah` — [D2R Ragdoll Physics Mod (Nexus Mods #1402)](https://www.nexusmods.com/diablo2resurrected/mods/1402)
- **Manifest ID:** `ragdoll-physics` (`version = "0.1.0"`, `target = "client"`, `enabled = false`)
- **Environment override:** `D2R_RAGDOLL_PHYSICS` (`1`/`true`/`yes`, `0`/`false`/`no`, or float scale `0.1..=3.0`)
- **Realm & 1.14d safety:** 100% client-side visual physics on classic realms; automatically
  upgrades to server-authoritative corpse transport over dynamic `0xEC` sub-opcodes (`0x01`/`0x02`/`0x03`)
  when connected to a modded D2R server (see [Corpse Transport Walkthrough](api-mod-protocol.md#corpse-transport-walkthrough)).

### Reusable Inter-Mod Physics Hooks

When `ragdoll-physics` is enabled, any Rust or Wasm mod can emit impulses, vortices, or live
config overrides through `d2r_host.dispatch_hook`:

| Constant | Custom Hook ID | Payload Summary |
| --- | --- | --- |
| `HOOK_IMPULSE` | `mod:physics.impulse` | `origin: [x,y,z]`, `direction?`, `radius`, `strength`, `upward_lift?`, `torque?`, `ttl_s?` |
| `HOOK_VORTEX` | `mod:physics.vortex` | `id?`, `origin: [x,y,z]`, `velocity?`, `radius`, `swirl_strength`, `inward_pull?`, `upward_lift?`, `remaining_s`, `owner_unit?` |
| `HOOK_CONFIG` | `mod:physics.config` | Live-patch `gravity`, `impulse_scale`, `air_damping`, `ground_restitution`, `ground_friction`, `wall_restitution`, `max_corpse_drift_hd`, `hit_recoil_scale`, `prop_reaction_scale`, `wind_strength` |
| `HOOK_CORPSE_LANDING` | `mod:physics.corpse_landing` | `unit_id: u64`, `world_x: f32`, `world_y: f32` (converge airborne corpse onto server landing tile) |

## Hotkeys

`[[hotkeys]]` in `mod.toml` lists commands with a default key. They appear in Options > Controls below the
game's commands. The hook `mod:<mod id>.hotkey` gets `{"hotkey", "pressed"}` for each press and release. A
command with `on_item = true` works on the item under the cursor and may use the right mouse button (`Mouse2`). A
default key never takes a key away from the game or from a mod that was there first. See `docs/modding.md`.

## `clanker`

Connects Codex or Claude to the running game by chat or voice (`mods/clanker/`, implementation in
`src/mods/clanker/`). Other mods give it MCP tools, prompts and buttons with a `[clanker]` section in
`mod.toml`:

- **Tools:** carried out by the hook `mod:<mod id>.clanker` with `{"tool", "arguments"}`; the mod adds `"result"` or `"error"`.
- **Prompts:** buttons in the chat, beside the inventory or on the game screen, optional hotkeys in Options > Controls, or the hook `mod:clanker.ask`.
- **Example:** `mods/sdk/examples/rust-clanker-tools`.
- **Default hotkeys:** `Ctrl+Shift+A` opens the window, `Ctrl+Shift+T` held listens.

The guide for players and mod authors is `docs/clanker.md`.

## `devtools`

Commands for testing in a game that the player hosts (`mods/devtools/`, implementation in `src/mods/devtools/`):

- **Parts:** a native client plugin and the Wasm module `server.wasm`, which passes requests from the mod's
  channel to the host function [`world_command`](api-wasm-abi.md#running-game-commands-world_command).
- **Message:** a request number (u32, little endian) and a JSON object, the same way back.
- **Use:** the chat line, tools for `clanker`, and the GPU harness.

The guide is `docs/devtools.md`.

## `theorycrafter`

Edits items and the hero and shows damage numbers and a damage log in a private local game
(`mods/theorycrafter/`, implementation in `src/mods/theorycrafter/`). It needs `clanker` and gives it tools:

- **Parts:** a native client plugin and the Wasm module `server.wasm`, which reports applied damage from the
  hooks `server.combat.hit` and `server.unit.killed` in the log of the local game server.
- **Scope:** private local games only. Joined games and realms are never changed.
- **Default hotkeys:** `Ctrl+Shift+E` opens the editor, a right click on an item opens that item.

The user guide is `docs/theorycrafter.md`.

## `maphack`

Reveals the full automap, marks monsters by rarity tier, and draws walkable A* paths to
quest objectives, exits, and waypoints (`mods/maphack/mod.toml`, `mods/maphack/src/lib.rs`, `mods/maphack/client.wasm`):

- **Author:** `Dr0`
- **Manifest ID:** `maphack` (`version = "0.1.0"`, `side = "client"`, `client_only = true`, `enabled = false`)
- **Wasm binary:** `client.wasm` (zero external crate dependencies)

### Features Implemented Inside WebAssembly

1. Full automap reveal (`reveal_map = true`) while enabled; cleanly clears when disabled.
2. 6-tier color-coded monster rarity crosses plus labeled Boss (`star`) and SuperUnique (`diamond`) markers.
3. Synchronous A* collision-grid pathing via `dispatch_hook("mod:automap.find_path", ...)` with
   directional arrows, destination markers, and polylines toward quest goals, level exits, and waypoints.

### Rebuilding `mods/maphack/client.wasm`

```bash
rustc --edition 2024 --target wasm32-unknown-unknown --crate-type cdylib \
    -C opt-level=s -C panic=abort mods/maphack/src/lib.rs -o mods/maphack/client.wasm
```

See [Automap & World API](api-automap-and-world.md) for full binary schemas and color tables.

## Rust Wasm SDK (`d2r-mod-sdk`)

The standalone **`no_std` + `alloc`** Rust crate at `mods/sdk/rust/` (`d2r-mod-sdk`, MIT-licensed,
zero external dependencies) compiles directly to `wasm32-unknown-unknown` and gives you:

- `BinReader` / `BinWriter` (`MOD_BIN_ABI_VERSION = 1` little-endian cursor matching `d2-proto` byte-for-byte).
- Typed Rust structs with `read_from` / `write_to` / `to_bin` / `from_bin` for all 103 C2S + 146 S2C packets,
  including `DecodedItem`, `DecodedAssignBits`, `DecodedStateStat`, `DecodedUnitState`, `WorldUnit`, and `automap::*`.
- Namespaced `d2r_host::*` wrappers, `ModApp` / `PacketRouter` per-opcode callbacks (`on_walk`, `on_s2c_item_world`,
  `on_unit_hit`, `on_chat`, ...), and the `export_wasm_mod!(init)` macro.

```rust
use d2r_mod_sdk::{ModApp, PacketVerdict, export_wasm_mod, log_info, query_monsters_and_corpses};

fn init(app: &mut ModApp) {
    app.on_walk(|_ctx, mut walk| {
        walk.x &= !1;
        walk.y &= !1;
        PacketVerdict::Modify(walk)
    });
    app.on_s2c_item_world(|_ctx, pkt| {
        if let Some(item) = pkt.decoded {
            log_info(&format!("Ground item id={} code={:?} stats={}", item.id, item.code, item.stats.len()));
        }
        PacketVerdict::Allow
    });
    let _ = query_monsters_and_corpses();
}

export_wasm_mod!(init);
```

Complete runnable example: `mods/sdk/examples/rust-combat-toolkit/` (`id = "combat-toolkit-rust"`, `version = "0.1.0"`):

```bash
cargo build --manifest-path mods/sdk/examples/rust-combat-toolkit/Cargo.toml \
    --target wasm32-unknown-unknown --release
```

## TypeScript and AssemblyScript Binary SDK

Lives under `mods/sdk/ts/` (`abi.ts`, `packets.ts`, `sdk.ts`, `assemblyscript/d2r_host.ts`) with a
runnable example at `mods/sdk/examples/ts-combat-toolkit/` (`id = "combat-toolkit-ts"`, `version = "0.1.0"`):

- Zero JSON on packet or world queries: uses `BinReader` / `BinWriter` (`DataView` + `Uint8Array`),
  `encodeC2SPacketBin` / `decodeC2SPacketBin`, `encodeS2CPacketBin` / `decodeS2CPacketBin`,
  `decodeWorldUnits` (24-byte LE records), and `encodeAutomapOverlayBin` / `decodeAutomapOverlayBin`.
- AssemblyScript bindings in `mods/sdk/ts/assemblyscript/d2r_host.ts` compile directly to Core `wasm32`:

```typescript
import { BinReader, BinWriter, C2S, MOD_BIN_ABI_VERSION, PACKET_DIR_C2S, VERDICT_ALLOW, VERDICT_MODIFY, readBytes, setPacketOutputBin, subscribePacket } from "../../ts/assemblyscript/d2r_host";

export function d2r_mod_init(): void {
  subscribePacket(PACKET_DIR_C2S, C2S.Walk);
}

export function d2r_mod_on_packet(dir: i32, opcode: u32, _peerId: u32, binPtr: i32, binLen: i32): i32 {
  const r = new BinReader(readBytes(binPtr, binLen));
  if (r.readU8() != MOD_BIN_ABI_VERSION) return VERDICT_ALLOW;
  r.readU8(); r.readU8();
  if (dir == PACKET_DIR_C2S && opcode == C2S.Walk && r.remaining >= 4) {
    const x = r.readU16() & <u16>0xfffe;
    const y = r.readU16() & <u16>0xfffe;
    const w = new BinWriter(7);
    w.writePacketHeader(<u8>PACKET_DIR_C2S, <u8>C2S.Walk);
    w.writeU16(x); w.writeU16(y);
    setPacketOutputBin(w.toBytes());
    return VERDICT_MODIFY;
  }
  return VERDICT_ALLOW;
}
```

```bash
asc mods/sdk/examples/ts-combat-toolkit/assemblyscript_mod.ts \
    -o mods/sdk/examples/ts-combat-toolkit/mod.wasm \
    --optimize --runtime minimal --exportRuntime --use abort=
```
