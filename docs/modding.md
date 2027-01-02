# Mod System Architecture & Developer Guide

The unified mod system (`d2-mod` in `d2-proto`, shared across `d2r-engine`, `d2r-client`, and
`d2-server`) provides three composable tiers backed by a single deterministic hook registry
(`HookRegistry`):

1. **Tier 1 — Data-Driven Patches (`mod.toml`)**: declarative keyed patches for Excel `.txt` tables,
   JSON config/string files, localization overrides, raw asset overrides, and named WGSL shader
   slots.
2. **Tier 2 — WebAssembly Plugins (`wasmi`)**: sandboxed Core Wasm (`wasm32-unknown-unknown`)
   modules for custom logic (dynamic table transforms, loot filters, tooltips, server drop/combat
   rules, and inter-mod events) with strict fuel metering and linear memory limits.
3. **Tier 3 — Native Rust `ModPlugin` Crates**: compiled-in toggleable plugins or workspace crates
   with zero-serialization hook dispatch and direct engine/shader access.

All three tiers register onto the **exact same hooks** and run in deterministic
`(Phase, priority, registration_seq)` order so multiple mods compose cleanly instead of clobbering
each other.

---

## Folder Layout & Loading (`d2r-client` + `d2-server`)

Both `d2r-client` and `d2-server` share the exact same `mods/` directory layout:

```text
mods/
├── mods-state.json          # Managed by d2r-client Mods panel (enable/disable + load-order overrides)
├── better-axes/
│   ├── mod.toml             # Required manifest
│   ├── assets/              # Optional raw asset override files (referenced by [[raw_overrides]])
│   └── shaders/             # Optional WGSL shader files (referenced by [[shader_overrides]])
└── dynamic-loot-wasm/
    ├── mod.toml
    └── mod.wasm             # Optional Core Wasm module (referenced by wasm_module)
```

Every immediate subdirectory containing a `mod.toml` file is discovered in deterministic sorted
directory order.

### CLI Flags & Environment Variables

| Option | `d2r-client` | `d2-server` | Behavior |
| --- | --- | --- | --- |
| `--mods-dir <PATH>` / `--mods-dir=<PATH>` | Supported | Supported | Loads mods from `<PATH>` |
| `D2R_MODS_DIR=<PATH>` | Supported | — | Fallback mods directory when CLI flag is omitted |
| Default directory | `<config_root>/mods` | Disabled unless `--mods-dir` is passed | E.g. `%LOCALAPPDATA%\D2RES\mods` on Windows |
| `--no-mods` / `D2R_NO_MODS=1` | Supported | `--no-mods` | Completely disables mod discovery and loading |

When no mods are installed or enabled, `d2_mod::has_global_hooks()` short-circuits via a single
relaxed atomic load so unmodded runs incur zero serialization, zero allocations, and zero gameplay
change.

### Shared Client + Embedded `d2-server` Forwarding

For local Play / TCP/IP sessions hosted through the embedded `d2-server` (`serve-control`),
`d2r-client` keeps the server pointed at the same mods folder automatically:

- When `--mods-dir <PATH>` or `D2R_MODS_DIR` points to an existing directory, or when active mods
  are loaded from `<config_root>/mods`, `d2r-client` resolves any relative path to an absolute path
  and forwards `--mods-dir <PATH>` to the spawned `d2-server`.
- When `--no-mods` (or `D2R_NO_MODS=1`) is set, `d2r-client` forwards `--no-mods` to `d2-server`.
- On unmodded default launches (no explicit flag/env and zero active mods), or if a configured path
  does not exist on disk, `d2r-client` passes no extra mod flags so server startup stays clean.

> **Note on `mods-state.json`:** `d2r-client` persists in-game Mods panel toggles (`enabled`) and
> reordered priorities (`load_order`) atomically to `<mods_dir>/mods-state.json`. Dedicated
> `d2-server` instances read each mod's `mod.toml` directly (`enabled` and `load_order`), so set
> permanent server-wide defaults in `mod.toml`.

Both processes read the same `mods/` tree: each side compiles identical merged Excel `.txt` tables
(`asset.read_raw`, `table.parse_tsv`) across `--data legacy`, `--data d2r`, and `--d2r` and runs
its own hooks over the standard 1.14d wire protocol.

---

## Tier 1: Data-Driven Patches (`mod.toml`)

Whole-file replacements break compatibility whenever two mods edit different rows or columns of
`weapons.txt`, `skills.txt`, or `item-names.json`. Instead, `mod.toml` patches target individual
keys and compose cleanly across mods.

### Complete `mod.toml` Reference

```toml
id = "better-axes"            # Required unique ID: ASCII alphanumeric, '-', '_', '.'; signs and capitals alone do not make it unique
name = "Better Axes"          # Required display name
version = "0.2.0"             # Default: "0.1.0"
author = "Sanctuary Forge"    # Optional display metadata shown in the Mods panel
description = "Buffs Hand Axe damage, adds a Runic Hatchet, and tweaks UI text."
load_order = 100              # Default: 0 (lower runs earlier; higher runs later and wins overrides)
enabled = true                # Default: true
dependencies = []             # Mod IDs that must be enabled first (topologically sorted)
conflicts = []                # Mod IDs that cannot be active at the same time
# permissions = ["world.command"]   # Lets the Wasm module run game commands on the server (default: none)

# Optional Tier 2 / Tier 3 attachments (may be combined freely with Tier 1 patches):
# wasm_module = "mod.wasm"
# builtin_plugin = "example-rust-plugin"

# 1. Keyed TSV Excel table patches (`table.parse_tsv`)
#    ops: "set" | "add" | "mul" | "append" | "remove_row" | "insert_row"
[[data_patches.tables]]
table = "weapons"             # Table name ("weapons", "armor", "misc", "skills", ...) or virtual path
key_column = "code"           # Default: "code"
row_key = "hax"               # Matched case-insensitively in key_column
nth = 1                       # Optional 1-based match index when keys repeat (default: 1)
column = "maxdam"             # Target column header name
op = "mul"                    # Scales current value (use "add" for +/- delta, "mul" for factor)
number = 1.5                  # Numeric operand for "add" / "mul" (string `value` also accepted)
# phase = "before"            # Optional: "before" (default) | "replace" | "after"
# priority = 100              # Optional override (default: manifest load_order)

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "mindam"
op = "add"
number = 2

# Insert a brand-new row without touching existing rows
[[data_patches.tables]]
table = "weapons"
op = "insert_row"
[data_patches.tables.cells]
name = "Runic Hatchet"
code = "rhx"
mindam = "12"
maxdam = "24"

# 2. Keyed JSON patches (`asset.parse_json`)
#    Path mode A: D2R string-array entry matching (resilient to array index shifts)
[[data_patches.json]]
path = "data/local/lng/strings/item-names.json"
match_key = "hax"
match_field = "Key"           # Default: "Key"
field = "enUS"
op = "append"                 # "set" | "merge" | "remove" | "append"
value = " (Modded)"

#    Path mode B: RFC 6901 JSON Pointer for layout/config JSON files
[[data_patches.json]]
path = "data/global/ui/layouts/hud.json"
pointer = "/scale"
op = "set"
value = 1.1

# 3. Declarative localization overrides (`localization.resolve`)
[[localization_overrides]]
key = "hax"
locale = "enUS"               # Optional; omit to apply to every locale
text = "Runic Hand Axe"
# priority = 100              # Optional (default: manifest load_order)

# 4. Raw whole-file asset overrides (`asset.read_raw`, Phase::Replace)
#    file_path must be relative and stay inside the mod directory (no '..')
[[raw_overrides]]
virtual_path = "data/hd/global/ui/panel/custom_banner.sprite"
file_path = "assets/custom_banner.sprite"
# priority = 100

# 5. Custom WGSL shader slot overrides (`shader.resolve_wgsl`, Phase::Replace)
[[shader_overrides]]
slot = "world/terrain"
wgsl_path = "shaders/terrain.wgsl"   # Or inline `wgsl = "..."`
# priority = 100
```

### How Multiple Mods Merge Cleanly (Without Overwriting Whole `.txt` Files)

Suppose two independent mods both patch `weapons.txt`:

- **Mod A (`load_order = 10`)** edits `weapons[code=hax].mindam` (`set = "5"`) and `weapons[code=hax].maxdam` (`set = "10"`).
- **Mod B (`load_order = 20`)** edits `weapons[code=hax].maxdam` (`add = 5`), `weapons[code=hax].mindam` (`set = "9"`), and `weapons[code=axe].maxdam` (`mul = 1.25`).

Resulting merged `weapons.txt`:

- **Disjoint rows or columns** (`axe.maxdam` vs `hax.*`) merge automatically with zero conflicts.
- **Same cell with composing op (`add`, `mul`, `append`)**: `hax.maxdam` starts at `6` -> Mod A sets `10` -> Mod B adds `5` -> final value **`15`**. Logged in `PatchLog` as **`MERGED` (`Composed`)**.
- **Same cell with replacing op (`set`)**: `hax.mindam` starts at `3` -> Mod A sets `5` -> Mod B sets `9` -> final value **`9`** (Mod B wins by higher `load_order`). Logged in `PatchLog` as **`OVERRIDE` (`Override`)**.

`ModManager::patch_log()` records every cross-mod cell interaction and the in-game Mods panel
displays each `MERGED` and `OVERRIDE` entry with the exact table/row/column target and which mod
won by load order.

---

## Tier 2: WebAssembly Plugins (`wasmi`)

Attach a compiled Core Wasm module in `mod.toml`:

```toml
id = "dynamic-loot-rebalance"
name = "Dynamic Loot Rebalance"
version = "0.1.0"
wasm_module = "mod.wasm"
```

Guest modules compile to standard `wasm32-unknown-unknown` (Rust, C, Zig, AssemblyScript, etc.)
with no WASI or JIT assumptions.

### Core Wasm ABI

#### Host Imports (module `"d2r_host"`)

| Import | Signature | Behavior & Return Codes |
| --- | --- | --- |
| `register_hook` | `(name_ptr: i32, name_len: i32, phase: i32, priority: i32, callback_id: u32) -> i64` | Registers `callback_id` on any built-in or custom hook by UTF-8 string ID (`phase`: `0=Before, 1=Replace, 2=After`). Returns positive handle ID on success, or negative error (`-1` invalid memory/UTF-8, `-2` invalid phase). |
| `deregister_hook` | `(handle_id: i64) -> i32` | Removes a handle owned by this mod (`1` removed, `0` not found or not owned). |
| `log` | `(level: i32, ptr: i32, len: i32)` | Emits a UTF-8 log line (`0=Error, 1=Warn, 2=Info, 3=Debug`; max 8192 bytes). Level `0` (`Error`) is also captured in the client Mods panel runtime diagnostics. |
| `read_asset` | `(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32` | Reads base unhooked game asset bytes. Pass `out_cap = 0` to query required byte length; otherwise copies into `out_ptr` and returns bytes written (`-1` missing/unreadable asset, `-2` buffer too small, `-3` invalid memory/UTF-8). |
| `dispatch_hook` | `(name_ptr: i32, name_len: i32, payload_ptr: i32, payload_len: i32, out_ptr: i32, out_cap: i32) -> i32` | Emits a custom inter-mod hook (`"mod:<namespace>.<event>"`) with UTF-8 JSON bytes. Pass `out_cap = 0` to query mutated length; otherwise writes into `out_ptr` and returns bytes written (`-1` invalid memory/UTF-8, `-2` buffer too small, `-3` memory write failed, `-4` invalid non-custom hook ID, `-5` recursion depth > 8). |
| `world_command` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Runs a game command, a UTF-8 JSON object with `op`, for the host of the game. Needs `permissions = ["world.command"]`. Returns `0` queued, `-1` bad memory/length, `-3` second command in this callback, `-5` not permitted. See [Running game commands](#running-game-commands-worldcommand). |

These are the imports for data hooks and game commands. The [Mod Wiki](mod-wiki/api-wasm-abi.md) lists all of them,
including packets, mod messages and world queries.

#### Guest Exports

| Export | Signature | Requirement |
| --- | --- | --- |
| `memory` | Linear memory | Required |
| `d2r_mod_alloc` | `(len: i32) -> i32` | Required; allocates `len` bytes for host-written JSON payloads |
| `d2r_mod_dealloc` | `(ptr: i32, len: i32)` | Optional; called after each invoke to release input and output buffers |
| `d2r_mod_init` | `()` | Required; called once when enabled (register hooks here) |
| `d2r_mod_shutdown` | `()` | Optional; called before disabling and deregistering hooks |
| `d2r_mod_invoke` | `(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64` | Required when registering hooks; receives UTF-8 JSON payload |
| `d2r_mod_on_world_reply` | `(player_id: u32, request_id: u32, payload_ptr: i32, payload_len: i32) -> i32` | Required when using `world_command`; receives the JSON result |

#### `d2r_mod_invoke` Return Value Encoding (`i64`)

- `0`: Payload unchanged, `HookFlow::Continue`.
- `-1`: Payload unchanged, `HookFlow::Cancel` (short-circuits remaining callbacks on this hook).
- `< -1`: Guest error code (isolated to this mod; logged and surfaced in the Mods panel while
  downstream mods still run).
- `> 0`: Mutated UTF-8 JSON buffer in guest memory:
  - Upper 32 bits: `out_ptr` (`u32`)
  - Lower 32 bits: `(cancel_bit << 31) | (out_len & 0x7FFF_FFFF)`

### Running Game Commands (`world.command`)

The server part of a Wasm mod can spawn monsters and items, move, heal and change the hero in a game that the
player hosts:

1. Put `permissions = ["world.command"]` at the top level of `mod.toml`. Each side reads only its own installed file.
2. The client sends the mod a message on its own channel.
3. In `d2r_mod_on_net_message`, the mod calls `world_command` with the sender of the message and, for example,
   `{"op":"heal"}`.
4. The server runs the command after the callback and passes the result to `d2r_mod_on_world_reply`.

Guests, realm games and 1.14d connections are refused. A mod with this permission can change saved characters, so
pass on only the commands your mod needs. Only Wasm modules can use it, not native plugins.

The [Mod Wiki](mod-wiki/api-wasm-abi.md#running-game-commands-world_command) has the rules and the list of commands, the
[SDK guide](modding-sdk.md#4-running-game-commands-world_command) has examples, and [DevTools](devtools.md) is a
complete mod.

### Execution Limits, Fuel Metering & Error Isolation (`WasmLimits`)

`wasmi` is a pure-Rust, MIT/Apache-2.0 WebAssembly interpreter (no LLVM, no JIT W^X pages, portable
flat loop dispatch on Windows, Linux, and macOS). Every guest instance runs under explicit resource
bounds (`WasmLimits::default()`):

| Limit | Default | Purpose |
| --- | --- | --- |
| `init_fuel` | `10_000_000` | Fuel budget for module start + `d2r_mod_init()` |
| `fuel_per_call` | `5_000_000` | Fuel budget per `d2r_mod_invoke(...)`, `d2r_mod_on_net_message(...)`, `d2r_mod_on_packet(...)` or `d2r_mod_on_world_reply(...)` call |
| `cleanup_fuel` | `250_000` | Fuel budget for `d2r_mod_shutdown()` and `d2r_mod_dealloc(...)` |
| `max_memory_bytes` | `16 MiB` (`16 * 1024 * 1024`) | Maximum guest linear memory size |
| `max_table_elements` | `10_000` | Maximum elements in guest function tables |
| Custom dispatch recursion depth | `8` | Caps nested `d2r_host.dispatch_hook` chains |

If a Wasm mod fails validation, traps (`unreachable`), runs out of fuel (`OutOfFuel`), or returns
invalid JSON:

- **During startup / enable**: only that mod fails; any partial hook registrations are rolled back,
  all healthy sibling mods still load, and the exact error appears on the mod in the Mods panel.
- **During runtime hook dispatch**: the error is isolated to that callback, downstream mods still
  execute, and the error is logged to `stderr` **and** recorded in the Mods panel status band and
  per-mod **WASM / RUNTIME ERRORS** inspector.

> **Performance note:** Interpreted Wasm is ~10–30x slower than native Rust. It excels at load-time
> table/JSON transforms, item tooltips, loot evaluation, localization, and server gameplay events.
> Avoid heavy per-frame loops on `lifecycle.frame_tick` (use Tier 3 native Rust or WGSL shaders for
> hot rendering paths).

### Building a Rust or TypeScript / AssemblyScript Wasm Mod

For packet interception (`d2r_mod_on_packet`), packet injection (`send_packet`), world-unit queries
(`query_monsters_and_corpses`), custom `0xEC` mod messages, and automap/pathing overlays, Wasm
plugins use the mandatory canonical **Binary ABI v1 (`MOD_BIN_ABI_VERSION = 1`)** — zero JSON
serialization on the hot path.

Use the auto-generated dual Binary Wasm SDKs (regenerated from `d2-proto` via `tools/gen_mod_sdk.py`):

- **Rust (`no_std` + `alloc`, `wasm32-unknown-unknown`)**: [`mods/sdk/rust/`](../mods/sdk/rust/) (`d2r-mod-sdk`)
- **AssemblyScript / TypeScript**: [`mods/sdk/ts/`](../mods/sdk/ts/) (including `mods/sdk/ts/assemblyscript/d2r_host.ts`)
- **Full SDK & Binary ABI Guide**: [`docs/modding-sdk.md`](modding-sdk.md) and the offline [Mod Wiki](mod-wiki/index.md)

A minimal zero-dependency `wasm32-unknown-unknown` hook template also lives in
`d2-proto/crates/d2-mod/examples/wasm_guest_mod.rs`:

```text
rustc --edition 2024 --target wasm32-unknown-unknown --crate-type cdylib -O \
    crates/d2-mod/examples/wasm_guest_mod.rs -o mod.wasm
```

---

## Tier 3: Native Rust `ModPlugin` Crates

Implement `d2_mod::ModPlugin` for zero-serialization hooks, hot-path gameplay/rendering code, or
compiled-in toggleable plugins registered via `BuiltinPluginRegistry`.

### Table & Gameplay Hook Plugin Example

```rust
use d2_mod::{HookFlow, ModContext, ModPlugin, ModResult, Phase, PluginMetadata, TableParseTsv};

pub struct CustomBalancePlugin;

impl ModPlugin for CustomBalancePlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new("custom-balance", "Custom Balance", "0.1.0")
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        ctx.register_hook::<TableParseTsv, _>(Phase::After, 0, |payload| {
            if payload.table_name == "weapons" {
                if let Some(row) = payload.table.find_row_index("code", "hax") {
                    payload.table.set_cell(row, "maxdam", "12");
                }
            }
            HookFlow::Continue
        });
        Ok(())
    }
}
```

### Custom WGSL Shader / Render Hook Plugin Example

Named engine WGSL shader slots resolve through `d2r_render_core::wgsl_hooks::resolve_wgsl(slot, default_wgsl)`
(which dispatches `shader.resolve_wgsl` behind the `d2_mod::has_global_hooks()` fast path and never
intercepts translated original DXBC/SPIR-V shaders). Native Rust plugins can replace or decorate
WGSL source directly:

```rust
use d2_mod::{
    HookFlow, ModContext, ModPlugin, ModResult, Phase, PluginMetadata, ShaderResolveWgsl,
};

pub struct TerrainTintShaderPlugin;

impl ModPlugin for TerrainTintShaderPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new("terrain-tint-shader", "Terrain Tint Shader", "0.1.0")
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        ctx.register_hook::<ShaderResolveWgsl, _>(Phase::After, 0, |payload| {
            if payload.slot == "world/terrain" {
                payload.wgsl = payload.wgsl.replace(
                    "return final_color;",
                    "return vec4f(final_color.rgb * vec3f(0.92, 0.96, 1.08), final_color.a);",
                );
            }
            HookFlow::Continue
        });
        Ok(())
    }
}
```

Register compiled-in plugin factories on `manager.builtins_mut().register("terrain-tint", || Box::new(TerrainTintShaderPlugin))`
so users can toggle them with `builtin_plugin = "terrain-tint"` in `mod.toml` with zero overhead
when disabled.

### Adding New Typed Hook Points (`define_hooks!`)

Declare new hook points anywhere in the engine, client, or server in one line:

```rust
use d2_mod::define_hooks;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuraTickPayload {
    pub skill_id: u16,
    pub radius_tiles: f32,
}

define_hooks! {
    pub struct AuraTick => "aura.tick" : AuraTickPayload;
}
```

Dispatch at the call site:

```rust
if d2_mod::has_global_hooks() {
    let report = d2_mod::global_hooks().dispatch::<AuraTick>(&mut payload);
    // record or inspect report.errors / report.cancelled
}
```

Both native Rust plugins (`ctx.register_hook::<AuraTick, _>(...)`) and `wasmi` guests
(`register_hook("aura.tick", ...)`) automatically participate on the new hook.

---

## Complete Live Hook Catalog (Client + Server)

### Client & Engine Built-In Hooks (12 Hooks)

| Hook ID | Rust Marker | Wired Seam | Purpose |
| --- | --- | --- | --- |
| `asset.read_raw` | `AssetReadRaw` | `d2r-assets::mod_hooks`, `d2-server-data::mods` | Inspect or replace raw bytes of any loaded `data/...` file |
| `asset.parse_json` | `AssetParseJson` | `d2r-assets::mod_hooks` | Mutate parsed JSON configs, layouts, entities, and strings |
| `table.parse_tsv` | `TableParseTsv` | `d2r-assets::mod_hooks`, `d2-server-data::mods` | Mutate parsed D2 Excel `.txt` tables (`weapons.txt`, `armor.txt`, `misc.txt`, `skills.txt`, etc.) |
| `localization.resolve` | `LocalizationResolve` | `d2r-ui::assets`, `d2r-client::wire::strings`, tooltip lookups | Intercept or override resolved localization strings by key and locale |
| `lifecycle.startup` | `LifecycleStartup` | `d2r-client::mods::initialize`, `d2-server-data::mods` | Fired after mod initialization completes |
| `lifecycle.shutdown` | `LifecycleShutdown` | `d2r-client::mods::shutdown`, `d2-server-data::mods` | Fired before active mods are disabled on exit or reload |
| `lifecycle.world_enter` | `LifecycleWorldEnter` | `d2r-client::mods::WorldLifecycleTracker`, `d2-server-game::mod_hooks` | Fired when entering a game world / area |
| `lifecycle.world_leave` | `LifecycleWorldLeave` | `d2r-client::mods::WorldLifecycleTracker`, `d2-server-game::mod_hooks` | Fired when leaving a game world / area or closing the session |
| `lifecycle.frame_tick` | `LifecycleFrameTick` | `d2r-client::mods::WorldLifecycleTracker`, `d2-server-game::mod_hooks` | Per-frame / per-server-tick hook (prefer native Rust for heavy work) |
| `item.tooltip_build` | `ItemTooltipBuild` | `d2r-client::mods::apply_item_tooltip_hooks` | Inspect, append, or rewrite item tooltip lines (supports inline `ÿc` color codes) |
| `loot.evaluate` | `LootEvaluate` | `d2r-client::loot::Runtime` | Override loot visibility, glow/beam, label, alert, highlight color, and drop sound cue |
| `shader.resolve_wgsl` | `ShaderResolveWgsl` | `d2r-render-core::wgsl_hooks` | Supply or override WGSL source for named WGSL shader slots |

#### Client / Engine JSON Payload Schemas

- `asset.read_raw`: `{"path": "data/...", "bytes": [u8, ...]}`
- `asset.parse_json`: `{"path": "data/...", "value": <any JSON value>}`
- `table.parse_tsv`: `{"path": "data/global/excel/weapons.txt", "table_name": "weapons", "table": {"headers": [...], "rows": [[...], ...]}}`
- `localization.resolve`: `{"key": "hax", "locale": "enUS", "text": "Hand Axe" | null}`
- `lifecycle.startup`: `{"mods_dir": "..." | null, "enabled_mods": ["mod-id", ...]}`
- `lifecycle.shutdown`: `{"reason": "client exit"}`
- `lifecycle.world_enter`: `{"area_id": 1, "act": 0, "difficulty": 0}`
- `lifecycle.world_leave`: `{"area_id": 1}`
- `lifecycle.frame_tick`: `{"frame_index": 42, "dt_seconds": 0.0166}`
- `item.tooltip_build`: `{"item_code": "hax", "item_name": "Hand Axe", "quality": 2, "lines": ["Hand Axe", "One-Hand Damage: 3 to 6", ...]}`
- `loot.evaluate`: `{"item_code": "r30", "item_name": "Ber Rune", "quality": 2, "item_level": 85, "rarity": "normal" | null, "sockets": 0 | null, "visible": true, "glow": false, "label": null | "...", "alert": null | "...", "highlight_color": null | "gold", "sound_cue": null | "item_rune"}`
  - Optional fields (`rarity`, `sockets`, `glow`, `label`, `alert`) default cleanly via `#[serde(default)]` if omitted by compact Wasm writers.
- `shader.resolve_wgsl`: `{"slot": "world/terrain", "wgsl": "..."}`

### Authoritative Server Gameplay Hooks (`d2-server`, 5 Gameplay Hooks + Shared Hooks)

`d2-server` owns authoritative combat, resource balances, drops, experience, skill casts, and
Horadric Cube transmutations. Pass `--mods-dir PATH` (or `--no-mods`) to any `d2-server`
subcommand (`serve-tcpip`, `serve-control`, `serve-realm`, `serve-character`, `check-data`), or
launch a local game through `d2r-client` for automatic forwarding.

In addition to `asset.read_raw`, `table.parse_tsv` (run ahead of `.txt` -> `.bin` compilation), and
lifecycle hooks (`lifecycle.startup`, `lifecycle.shutdown`, `lifecycle.world_enter`,
`lifecycle.world_leave`, `lifecycle.frame_tick`), `d2-server` dispatches five authoritative
gameplay hooks:

| Hook ID | Fired At | Mutable Fields & Cancel Effect |
| --- | --- | --- |
| `server.drop.roll` | Start of treasure-class drop roll | Mutate `magic_find`, `forced_quality`, `max_items`, `extra_picks`; cancel suppresses the drop without drawing seeds |
| `server.combat.hit` | After defensive reduction, before life loss | Mutate `phys`, `fire`, `light`, `cold`, `mag`, `pois`, `dmg_total`; cancel negates the hit before life or leech apply |
| `server.unit.killed` | On monster kill experience award | Mutate `base_experience`; cancel suppresses XP gain |
| `server.skill.cast` | Start of unit skill cast | Mutate `skill_level`; cancel refuses the cast |
| `server.cube.transmute` | After Horadric Cube recipe match, before output spawn | Inspect `recipe_index` and `input_codes`; cancel blocks the transmute cleanly without consuming inputs |

#### Server Hook JSON Payload Schemas

- `server.drop.roll`: `{"treasure_class": u32, "difficulty": u8, "expansion": bool, "magic_find": i32, "forced_quality": i32, "max_items": i32, "extra_picks": i32}`
- `server.combat.hit`: `{"attacker_guid": u32, "attacker_kind": u8, "victim_guid": u32, "victim_kind": u8, "victim_class": i32, "phys": i32, "fire": i32, "light": i32, "cold": i32, "mag": i32, "pois": i32, "dmg_total": i32, "hit_flags": u32}`
- `server.unit.killed`: `{"attacker_guid": u32, "killer_guid": u32, "victim_guid": u32, "victim_class": i32, "victim_level": i32, "base_experience": i32}`
- `server.skill.cast`: `{"caster_guid": u32, "caster_kind": u8, "skill_id": i32, "skill_level": i32}`
- `server.cube.transmute`: `{"player_class": u8, "player_level": i32, "difficulty": u8, "recipe_index": usize, "input_codes": ["...", ...]}`

---

## Custom Inter-Mod Hooks (`"mod:<namespace>.<event>"`)

Mods can define and emit their own hooks so Mod B (Rust or `wasmi` Wasm) can extend Mod A without
touching engine, client, or server code:

- Custom hook IDs must match `"mod:<namespace>.<event>"` (ASCII alphanumeric, `-`, `_`, non-empty
  dot segments; validated by `d2_mod::is_custom_hook_id`).
- **Native Rust plugins** listen via `ctx.register_json_hook("mod:economy.price_calc", Phase::After, 0, |val| { ... })`
  (or `register_serialized_hook` / typed `define_hooks!`) and emit via
  `ctx.dispatch_json("mod:economy.price_calc", &mut value)` or
  `ctx.dispatch_serialized("mod:economy.price_calc", &mut bytes)`.
- **`wasmi` Wasm guests** listen via `d2r_host.register_hook("mod:economy.price_calc", ...)` and
  emit via `d2r_host.dispatch_hook("mod:economy.price_calc", ...)` (sandboxed to valid `"mod:*"`
  IDs with a recursion depth cap of 8 and re-entrancy protection).
- Native typed callbacks, dynamic JSON callbacks, and Wasm callbacks all interoperate on the same
  custom hook ID in deterministic `(Phase, priority, seq)` order.

---

## In-Game Mods Panel & Troubleshooting

Open the Mods overlay from the Pause menu (**Mods** button or **`M`** shortcut):

- **Enable / Disable**: click a mod's checkbox, press **`Enter`/`Space`**, or click **ENABLE / DISABLE**.
  Live hooks toggle immediately; Excel `.txt` table and asset patches take effect on the next
  game/world reload. Overrides persist atomically to `<mods_dir>/mods-state.json`.
- **Reorder Load Order**: select a mod and click **`^ UP`** or **`v DN`** in the list header to
  move it earlier or later in load order. Updated priorities persist to `mods-state.json` and reload
  active hooks immediately (dependency constraints still apply during topological sort).
- **PatchLog Merge & Conflict Inspector**: mods touching the same table cell or JSON target show an
  inline `MRG` or `OVR` pill on their row and full provenance cards in the right-hand inspector
  naming the table/row/column target, earlier vs later values, and which mod won by load order.
- **Wasm & Load Error Diagnostics**: invalid `mod.toml` files, missing `.wasm` binaries, Wasm
  validation/instantiation failures, `d2r_mod_init` traps, runtime `OutOfFuel` traps, and
  `d2r_host.log(0, ...)` errors are isolated per mod and surfaced directly in the status band, row
  status (`Error` / `Wasm Err`), and the right-hand **WASM / RUNTIME ERRORS** callout.
- **Reload Mods**: click **RELOAD MODS** (or press **`R`**) after editing a `mod.toml` or replacing
  a `.wasm` file on disk to tear down and re-initialize mods cleanly without restarting the client.

---

## Hotkeys (`[[hotkeys]]`)

A client mod lists commands that the player starts with a key in its `mod.toml`:

```toml
[[hotkeys]]
id = "reset"                # letters, digits, _ and -
title = "Reset the Count"   # the name in Options > Controls
description = "The number of kills starts at zero"   # optional, shown as a tooltip
key = "Ctrl+F10"            # optional default key; without one the player chooses
on_item = false             # optional; true: the command works on the item under the cursor
```

They appear in **Options > Controls** below the game's commands, under the mod's name, with two keys each like every
other command. Keys can have Ctrl, Shift and Alt, and the extra mouse buttons are `Mouse3` to `Mouse5`. Escape, the left
mouse button, the wheel and modifiers alone are not possible. A mistake in the list is shown on the mod in the
Mods panel.

A command with `on_item = true` works only while the cursor is on an item: in the inventory, worn, in the stash, the cube
or the belt, or worn by the mercenary. Its press has the item's unit id as `item`. Beside an item its key does what it
does without the mod, so such a command can also have the right mouse button: `Mouse2`, `Ctrl+Mouse2`, `Shift+Mouse2`.
A plain right click on an item that it uses, such as a potion, still uses it.

The hook `mod:<mod id>.hotkey`, with dots of the id written as `-`, gets `{"hotkey": "reset", "pressed": true}` and,
when the key goes up, the same with `false`. Every press gets one release, also when the window loses the focus, unless
the mod was switched off in between. Keys do nothing while the player types or while a menu covers the game. With the Rust SDK:

```rust
fn init(app: &mut ModApp) {
    hotkeys::listen("kill-counter");
}

fn key(press: &Press) {
    if press.pressed && press.hotkey == "reset" { /* ... */ }
}

export_wasm_mod!(init);
export_hotkeys!(key);
```

### When two commands want the same key

**Switching a mod on never takes a key away from something that works. Only the player moves keys.**

| Case | What happens |
| --- | --- |
| A mod's default key is used by the game | The game keeps it. The mod's key is red in the list and waits. |
| Two mods have the same default key | The mod that was switched on first keeps it, the other one waits. |
| The mod that has the key is switched off | The waiting command gets the key at once. |
| The first mod is switched on again | The other mod keeps the key, and now the first one waits. |
| The player gives a command a used key | It works at once, and the other command waits. |
| The player gave a mod a key of the game | The game's command works again while that mod is off. |
| A mod is removed and installed again later | The keys that the player chose are still there, unless something else uses them. |

The tooltip of a red key names the command that has it, and the chat names a waiting key once when a game starts. A
plain key with one of Ctrl, Shift or Alt still counts as the game's key, because these are held in play to run, stand
still and show items. Two of them together, as in `Ctrl+Shift+E`, or a key that the game does not use, such as
`Ctrl+F10`, are good defaults.

The keys are stored in `keybindings-mods.json` in the settings folder. The game's own bindings are not changed.

## Clanker Tools & Prompts (`[clanker]`)

With the bundled `clanker` mod, every mod can give Codex or Claude its own tools (served over MCP), prompt
templates and buttons that open a talk with a prepared prompt. Tools are declared in `mod.toml` and carried out by
the hook `mod:<mod id>.clanker`. The `mod:clanker.ask` hook opens a draft for the player to review and send.
See [clanker.md](clanker.md#for-mod-authors)
and the example [`mods/sdk/examples/rust-clanker-tools`](../mods/sdk/examples/rust-clanker-tools/).

---

## Bundled Mod: Theorycrafter (`theorycrafter`)

An item and hero editor with damage numbers and a damage log for private local games. It shows how a native plugin
and a server Wasm module work together, and how a mod gives Clanker tools. See
[theorycrafter.md](theorycrafter.md).

---

## Bundled Showcase Mod: Ragdoll & World Physics (`ragdoll-physics`)

> **Credits & Original Inspiration:** **Author: Idea by 4Spartah**, creator of the original
> [D2R Ragdoll Physics Mod](https://www.nexusmods.com/diablo2resurrected/mods/1402) on Nexus Mods.
> Our bundled `ragdoll-physics` mod brings dynamic corpse ragdolls, knockback recoil, vortex
> forces, and interactive props inspired by 4Spartah's original plugin.

`d2r-client` bundles a Tier 3 presentation showcase mod (`mods/ragdoll-physics/mod.toml`,
version `0.1.0`, `target = "client"`, `client_plugin = "ragdoll-physics"`). It is **off by default**
so unmodded runs keep zero runtime overhead and untouched animations, and can be enabled anytime:

- **In-Game Mods Panel**: press **`Esc` -> Mods** (or **`M`**), select **Ragdoll & World Physics**,
  and click **ENABLE** (persists to `<mods_dir>/mods-state.json`; clicking **DISABLE** immediately
  resets active ragdolls, recoil springs, vortices, and prop offsets and restores normal animations).
- **Environment Override**: set `D2R_RAGDOLL_PHYSICS=1` (or `true` / `yes`) to force-enable at launch,
  `D2R_RAGDOLL_PHYSICS=0` (or `false`) to force-disable, or a numeric scale like
  `D2R_RAGDOLL_PHYSICS=1.5` (`0.1..=3.0`) to tune impulse/recoil intensity.
- **Offline TCP/IP & Online Realm Safe**: 100% client-side visual presentation over the standard
  1.14d wire protocol. Server-authoritative corpse tiles remain intact for Necromancer and Barbarian
  corpse targeting, and `mods/ragdoll-physics/mod.toml` uses `client_plugin` rather than a
  server-required `builtin_plugin` so `d2-server --mods-dir` loads shared `mods/` folders cleanly.

### Reusable Presentation Physics Inter-Mod Hooks

When `ragdoll-physics` is enabled, any other Rust or Wasm mod can drive the client presentation
force-field bus via custom `"mod:*"` hooks:

| Custom Hook ID | JSON Payload Fields | Effect |
| --- | --- | --- |
| `mod:physics.impulse` | `origin: [x,y,z]`, `direction?: [x,y,z]`, `radius`, `strength`, `upward_lift?`, `torque?`, `ttl_s?` | Emits a radial or directional blast that wakes sleeping ragdoll corpses and tilts/scatters nearby props |
| `mod:physics.vortex` | `id?`, `origin: [x,y,z]`, `velocity?: [x,y,z]`, `radius`, `swirl_strength`, `inward_pull?`, `upward_lift?`, `remaining_s`, `owner_unit?` | Spawns or updates a tangential swirl + lift vortex field |
| `mod:physics.config` | Any subset of `gravity`, `impulse_scale`, `air_damping`, `ground_restitution`, `ground_friction`, `wall_restitution`, `max_corpse_drift_hd`, `hit_recoil_scale`, `prop_reaction_scale`, `wind_strength` | Live-patches presentation physics tuning parameters (clamped to safe finite bounds) |
| `mod:physics.corpse_landing` | `unit_id: u64`, `world_x: f32`, `world_y: f32` (or `world_z`) | Smoothly converges an airborne/swirling ragdoll corpse onto the server's authoritative landing coordinates and marks it grounded/targetable |

### Modded Server Corpse-Transport Protocol (`0xEC` Channel)

On modded TCP/IP or 3.4 realms running the `d2-server` `ragdoll-physics` companion, corpses thrown
by blasts or swirled by Whirlwind/Tornado are synchronized with zero per-tick traffic via three
compact sub-opcodes (`CorpseTransportMessage` in `src/mods/ragdoll_physics.rs`):

- `0x01` **S2C `CorpseAirborne`** (8 bytes): `[0x01][unit_id: u32 LE][impulse_kind: u8 (1=WW, 2=Tornado, 3=Blast)][flight_ticks: u16 LE]` — marks the corpse airborne (ignored by client hover/pick while flying).
- `0x02` **S2C `CorpseLanded`** (13 bytes): `[0x02][unit_id: u32 LE][x: i32 LE][y: i32 LE]` — sent once on touch-down; smoothly converges the ragdoll onto the server's authoritative landing tile and restores targeting.
- `0x03` **C2S `RequestCorpseTransport`** (15 bytes): `[0x03][unit_id: u32 LE][target_x: i32 LE][target_y: i32 LE][flight_ticks: u16 LE]` — client transport request envelope.


