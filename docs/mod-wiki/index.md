# D2R Modding Wiki

Auto-generated developer reference for the unified **`d2-mod`** modding system shared across
`d2r-client`, `d2r-engine`, `d2-server`, and `d2-proto`.

> Every opcode table, binary ABI layout, host import signature, and constant in this wiki is
> generated deterministically from the live `d2-proto` and `d2r-client` sources by `python tools/gen_mod_wiki.py`.

## At a Glance

| Component | Coverage | Source of Truth |
| --- | --- | --- |
| Core Wasm Host ABI (`d2r_host`) | **14 imports**, **9 guest exports** | `d2-proto/crates/d2-mod/src/wasm_host.rs` |
| Built-in Engine/Client Hooks | **12 hooks** + automap & server gameplay hooks | `d2-proto/crates/d2-mod/src/hooks.rs` |
| C2S D2GS Packet SDK | **96 typed (103 total)** opcodes | `d2-proto/spec/d2gs/catalogue.toml` |
| S2C D2GS Packet SDK | **130 typed (146 total)** opcodes | `d2-proto/spec/d2gs/catalogue.toml` |
| Mod Negotiation & Channels | `0xE9`-`0xEC`, **16 KiB** frames, `u16` dynamic channels | `d2-proto/spec/d2gs/d2r_mod_*.toml` |
| Automap & Pathfinding Bridge | `automap.overlay` + **4 synchronous `mod:automap.*` services** | `src/ui/automap_wasm_bridge.rs` |

## Categorized Wiki Directory

Browse the full wiki hierarchy below (every category and subentry matches the collapsible left
navigation tree in the rendered HTML site):

### [Getting Started](index.md)

Unified 3-tier mod architecture, 2-layer Wasm SDK model, and package quickstart.

- [Overview](index.md#at-a-glance)
- [3-Tier Architecture](index.md#architecture-3-tier-mod-system)
- [2-Layer Wasm Model](index.md#architecture-2-layer-wasm-mod-model)
- [Quickstart](index.md#quickstart-minimal-wasm-mod-package)

### [Wasm ABI & Mod Protocol](api-wasm-abi.md)

Low-level Core Wasm imports/exports, 256-bit masks, 0xE9-0xEB negotiation, and 0xEC channels.

- [Binary ABI v1 Layout](api-wasm-abi.md#mandatory-binary-abi-v1-encoding)
- [Host Imports (13)](api-wasm-abi.md#host-imports-module-d2r_host)
- [Guest Exports (8)](api-wasm-abi.md#guest-exports)
- [Verdicts & 256-Bit Masks](api-wasm-abi.md#verdicts-and-256-bit-opcode-masks)
- [24-Byte WorldUnit Records](api-wasm-abi.md#worldunit-binary-layout-query_monsters_and_corpses)
- [Execution Limits](api-wasm-abi.md#execution-limits-and-sandboxing)
- [0xE9-0xEB Handshake](api-mod-protocol.md#handshake-sequence)
- [0xEC Channels](api-mod-protocol.md#dynamic-u16-modmessage-0xec-channels)
- [Corpse Transport (0x01-0x03)](api-mod-protocol.md#corpse-transport-walkthrough)

### [Automap & World API](api-automap-and-world.md)

Full automap reveal, live monster rarity queries, DRLG objectives, A* pathing, and vector overlays.

- [Full Reveal & Host Services](api-automap-and-world.md#full-reveal-and-host-services)
- [Monster & Corpse Queries](api-automap-and-world.md#monster-and-rarity-queries)
- [Exits & Quest Goals](api-automap-and-world.md#exits-waypoints-and-quest-goals)
- [A* Pathfinding](api-automap-and-world.md#a-star-pathfinding)
- [Overlay Primitives](api-automap-and-world.md#overlay-primitives)

### [C2S Opcodes & Callbacks](opcodes-c2s.md)

All 96 typed (103 total) Client-to-Server packets with binary ABI v1 layouts and Rust/TS SDK callbacks.

- [Movement](opcodes-c2s.md#subsystem-movement)
- [Skills & Combat](opcodes-c2s.md#subsystem-skills-and-combat)
- [Items & Inventory](opcodes-c2s.md#subsystem-items-and-inventory)
- [NPC, Vendor & Trade](opcodes-c2s.md#subsystem-npc-vendor-and-trade)
- [Party & Chat](opcodes-c2s.md#subsystem-party-and-chat)
- [Quests & Waypoints](opcodes-c2s.md#subsystem-quests-and-waypoints)
- [Session & D2R 3.4 Native](opcodes-c2s.md#subsystem-d2r-34-native)

### [S2C Opcodes & Callbacks](opcodes-s2c.md)

All 130 typed (146 total) Server-to-Client packets with binary ABI v1 layouts and Rust/TS SDK callbacks.

- [World & Rooms](opcodes-s2c.md#subsystem-world-and-rooms)
- [Monsters & Units](opcodes-s2c.md#subsystem-monsters-and-units)
- [Combat, Skills & States](opcodes-s2c.md#subsystem-combat-skills-and-states)
- [Items & Equipment](opcodes-s2c.md#subsystem-items-and-equipment)
- [NPC, Vendor & Trade](opcodes-s2c.md#subsystem-npc-vendor-and-trade)
- [Party, Chat & Quests](opcodes-s2c.md#subsystem-party-chat-and-quests)
- [Session & D2R 3.4 Native](opcodes-s2c.md#subsystem-d2r-34-native)
- [Host-Decoded Bitstreams](opcodes-s2c.md#host-decoded-bitstream-schemas)

### [Value Tables & Enums](value-tables-and-enums.md)

Protocol enums, item bitfields, rarity tiers, immunity masks, capabilities, and classes.

- [Unit Types](value-tables-and-enums.md#unit-types)
- [Item Actions](value-tables-and-enums.md#item-actions)
- [Item Flags](value-tables-and-enums.md#item-flags)
- [Item Qualities](value-tables-and-enums.md#item-qualities)
- [Item Modes & BodyLocs](value-tables-and-enums.md#item-modes)
- [Monster Rarity](value-tables-and-enums.md#monster-rarity)
- [Immunity Bits](value-tables-and-enums.md#immunity-bits)
- [Capabilities](value-tables-and-enums.md#capabilities)
- [Classes, Difficulties & Editions](value-tables-and-enums.md#classes-difficulties-and-editions)
- [Mod Protocol Codes](value-tables-and-enums.md#mod-protocol-codes)

### [Showcase Mods & SDKs](showcase-mods.md)

Walkthroughs of ragdoll-physics (Idea by 4Spartah), maphack (Dr0), and the Rust & TypeScript/AssemblyScript binary SDK examples.

- [ragdoll-physics](showcase-mods.md#ragdoll-physics)
- [maphack (Tier 2 Wasm)](showcase-mods.md#maphack)
- [Rust Wasm SDK (d2r-mod-sdk)](showcase-mods.md#rust-wasm-sdk-d2r-mod-sdk)
- [TS / AssemblyScript Binary SDK](showcase-mods.md#typescript-and-assemblyscript-binary-sdk)

## Architecture: 3-Tier Mod System

All three tiers register onto the same deterministic `HookRegistry` and execute in strict
`(Phase, priority, registration_seq)` order (`Before -> Replace -> After`). When no mods are
enabled, `d2_mod::has_global_hooks()` short-circuits on a single relaxed atomic load with zero
runtime overhead.

1. **Tier 1: Data-Driven Patches (`mod.toml`)**: Declarative keyed patches for Excel `.txt` tables
   (`set`, `add`, `mul`, `append`, `remove_row`, `insert_row`), JSON files (key-matched or RFC 6901
   JSON Pointer), localization overrides, raw asset overrides, and named WGSL shader slots.
2. **Tier 2: WebAssembly Plugins (`wasmi`)**: Sandboxed Core `wasm32` modules compiled from
   TypeScript/AssemblyScript, Rust, C/C++, TinyGo, Zig, or C#. Enforces per-call fuel budgets and
   linear memory bounds without requiring JIT or WASI.
3. **Tier 3: Native Rust `ModPlugin` Crates**: Compiled-in toggleable plugins (`builtin_plugin` or
   `client_plugin`) with zero-serialization hook dispatch and direct engine access.

## Architecture: 2-Layer Wasm Mod Model

```text
+----------------------------------------------------------------------------+
| Layer 2: Auto-Generated Binary SDKs (`tools/gen_mod_sdk.py`)               |
|   - Rust wasm32 (`no_std` + `alloc`): `mods/sdk/rust/` (`d2r-mod-sdk`)     |
|   - TypeScript / AssemblyScript: `mods/sdk/ts/` + `assemblyscript/`        |
|   - Typed on*/send* helpers, BinReader/BinWriter, auto-subscribe           |
+----------------------------------------------------------------------------+
| Layer 1: Mandatory Binary Core Wasm ABI v1 (`d2-mod::wasm_host`)           |
|   - 14 host imports under module "d2r_host"                                |
|   - 9 guest exports (memory, alloc, init, invoke, on_packet, ...)         |
|   - Zero JSON on the packet/world hot path (`MOD_BIN_ABI_VERSION = 1`)     |
|   - 256-bit lock-free AtomicOpcodeMask (~1 ns unsubscribed fast path)      |
+----------------------------------------------------------------------------+
```

## Quickstart: Minimal Wasm Mod Package

Place each mod in its own folder under your mods directory (`--mods-dir <PATH>`, `D2R_MODS_DIR`,
or `<config_root>/mods`):

```text
mods/my-mod/
|-- mod.toml
`-- mod.wasm
```

```toml
id = "my-mod"
name = "My Mod"
version = "0.1.0"
min_version = "0.1.0"
required = false
side = "both"           # "both" | "client" | "server"
wasm_module = "mod.wasm"
# permissions = ["world.command"]   # Lets the server part run game commands

[hooks]
c2s_opcodes = [0x01, 0x15]   # Optional static opcode subscriptions
s2c_opcodes = [0x0C]
```

## Regenerating & Validating

```bash
# Regenerate SDK bindings from d2-proto
python tools/gen_mod_sdk.py

# Regenerate this Markdown wiki, search-index.json, and offline HTML site
python tools/gen_mod_wiki.py

# Verify byte-for-byte freshness and run all link/anchor/search tests
python tools/gen_mod_wiki.py --check
python tools/gen_mod_wiki.py --test
```
