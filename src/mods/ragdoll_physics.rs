//! Bundled Tier 3 showcase client mod: **Ragdoll & World Physics** (`ragdoll-physics`).
//!
//! Clean-room implementation inspired by **4Spartah**'s original **D2R Ragdoll Physics Mod**
//! (<https://www.nexusmods.com/diablo2resurrected/mods/1402>). Full concept credit goes to
//! 4Spartah for the original plugin.
//!
//! Wires the clean-room presentation physics engine (`d2r_render::ragdoll`) into `d2-mod`'s
//! lifecycle and inter-mod hook registry:
//! - Toggles cleanly on/off from the in-game **Mods** panel (`mods-state.json`) or via
//!   `D2R_RAGDOLL_PHYSICS` (`1`/`true`/`yes`, `0`/`false`/`no`, or an intensity scale like `1.5`).
//! - Zero overhead when disabled (engine fast path is a single relaxed atomic check and zero hooks
//!   are registered until the mod is enabled).
//! - Exposes reusable custom inter-mod hooks (`mod:physics.impulse`, `mod:physics.vortex`,
//!   `mod:physics.config`) so other Rust or Wasm mods can emit radial blasts, spinning vortices,
//!   and live tuning changes onto the client presentation force-field bus.
//! - 100% client-side presentation: never alters server simulation, wire packets, or
//!   server-authoritative corpse tiles.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use d2_mod::{
    HookFlow, LifecycleFrameTick, LifecycleWorldEnter, LifecycleWorldLeave, LogLevel, ModContext,
    ModManifest, ModPlugin, ModResult, Phase, PluginMetadata,
};
use serde_json::Value;

/// Stable mod and built-in plugin identifier for Ragdoll & World Physics.
pub const MOD_ID: &str = "ragdoll-physics";
/// Environment variable overriding enable state or intensity (`0`/`1`/`true`/`false`/float).
pub const ENV_VAR: &str = "D2R_RAGDOLL_PHYSICS";
/// Custom inter-mod hook ID for emitting radial or directional [`ImpulseEvent`] blasts.
pub const HOOK_IMPULSE: &str = "mod:physics.impulse";
/// Custom inter-mod hook ID for spawning or updating a [`VortexField`].
pub const HOOK_VORTEX: &str = "mod:physics.vortex";
/// Custom inter-mod hook ID for live-patching presentation physics tuning parameters.
pub const HOOK_CONFIG: &str = "mod:physics.config";
/// Custom inter-mod hook ID for authoritative server corpse landing updates
/// (`{"unit_id": u64, "world_x": f32, "world_y": f32}`).
pub const HOOK_CORPSE_LANDING: &str = "mod:physics.corpse_landing";

/// Embedded default manifest matching `mods/ragdoll-physics/mod.toml`.
pub const BUNDLED_MANIFEST_TOML: &str = include_str!("../../mods/ragdoll-physics/mod.toml");

static PLUGIN_ACTIVE: AtomicBool = AtomicBool::new(false);
static FRAME_TICKS_OBSERVED: AtomicU64 = AtomicU64::new(0);
static WORLD_RESETS_OBSERVED: AtomicU64 = AtomicU64::new(0);
static IMPULSES_DISPATCHED: AtomicU64 = AtomicU64::new(0);
static VORTICES_DISPATCHED: AtomicU64 = AtomicU64::new(0);
static CORPSE_GRABS_APPLIED: AtomicU64 = AtomicU64::new(0);
static CORPSE_LAUNCHES_APPLIED: AtomicU64 = AtomicU64::new(0);
static CORPSE_LANDINGS_APPLIED: AtomicU64 = AtomicU64::new(0);

/// Parsed `D2R_RAGDOLL_PHYSICS` environment variable override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EnvOverride {
    /// Environment variable unset or blank: defer to `mods-state.json` and `mod.toml`.
    Unset,
    /// Explicitly forced off (`0`, `false`, `no`, `off`).
    ForceDisabled,
    /// Explicitly forced on (`1`, `true`, `yes`, `on`, or positive numeric intensity scale).
    ForceEnabled { intensity: f32 },
}

/// Parses a raw `D2R_RAGDOLL_PHYSICS` string into an [`EnvOverride`].
pub fn parse_env_override(raw: Option<&str>) -> EnvOverride {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return EnvOverride::Unset;
    };
    if s == "0"
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("no")
        || s.eq_ignore_ascii_case("off")
    {
        return EnvOverride::ForceDisabled;
    }
    if s == "1"
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("yes")
        || s.eq_ignore_ascii_case("on")
    {
        return EnvOverride::ForceEnabled { intensity: 1.0 };
    }
    if let Ok(val) = s.parse::<f32>()
        && val.is_finite()
    {
        if val <= 0.0 {
            return EnvOverride::ForceDisabled;
        }
        return EnvOverride::ForceEnabled {
            intensity: val.clamp(0.1, 3.0),
        };
    }
    EnvOverride::Unset
}

/// Reads the live process `D2R_RAGDOLL_PHYSICS` environment override.
pub fn env_override() -> EnvOverride {
    let val = std::env::var(ENV_VAR).ok();
    parse_env_override(val.as_deref())
}

/// Returns `true` when the `ragdoll-physics` plugin is currently enabled and active.
#[inline]
pub fn is_active() -> bool {
    PLUGIN_ACTIVE.load(Ordering::Relaxed)
}

/// Diagnostic counters for tests and inspection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PluginMetrics {
    pub active: bool,
    pub frame_ticks: u64,
    pub world_resets: u64,
    pub impulses_dispatched: u64,
    pub vortices_dispatched: u64,
    pub corpse_grabs_applied: u64,
    pub corpse_launches_applied: u64,
    pub corpse_landings_applied: u64,
}

/// Returns a snapshot of live plugin hook metrics.
pub fn metrics() -> PluginMetrics {
    PluginMetrics {
        active: is_active(),
        frame_ticks: FRAME_TICKS_OBSERVED.load(Ordering::Relaxed),
        world_resets: WORLD_RESETS_OBSERVED.load(Ordering::Relaxed),
        impulses_dispatched: IMPULSES_DISPATCHED.load(Ordering::Relaxed),
        vortices_dispatched: VORTICES_DISPATCHED.load(Ordering::Relaxed),
        corpse_grabs_applied: CORPSE_GRABS_APPLIED.load(Ordering::Relaxed),
        corpse_launches_applied: CORPSE_LAUNCHES_APPLIED.load(Ordering::Relaxed),
        corpse_landings_applied: CORPSE_LANDINGS_APPLIED.load(Ordering::Relaxed),
    }
}

/// Returns `true` while a ragdoll corpse is airborne or swirled in flight so hover/pick ignores it.
#[inline]
pub fn is_corpse_airborne(unit_id: u64) -> bool {
    if !is_active() {
        return false;
    }
    engine_bridge::is_corpse_airborne(unit_id)
}

/// Marks a ragdoll corpse airborne from an authoritative S2C `0xEC` sub-opcode `0x01` notice.
pub fn mark_corpse_airborne(unit_id: u64, impulse_kind: u8, flight_ticks: u16) -> bool {
    if !is_active() {
        return false;
    }
    engine_bridge::mark_corpse_airborne(unit_id, impulse_kind, flight_ticks)
}

/// Locks exclusive `GrabOwner` attachment on a ragdoll corpse from an authoritative S2C `0xEC`
/// `CorpseGrab` (`0x01`) broadcast and marks it airborne (unclickable while carried).
pub fn apply_server_corpse_grab(
    corpse_id: u64,
    caster_id: u32,
    skill_id: u16,
    missile_id: u32,
) -> bool {
    if !is_active() {
        return false;
    }
    let applied =
        engine_bridge::apply_server_corpse_grab(corpse_id, caster_id, skill_id, missile_id);
    if applied {
        CORPSE_GRABS_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
    applied
}

/// Triggers a synchronized blast launch on a ragdoll corpse from an authoritative S2C `0xEC`
/// `CorpseLaunch` (`0x02`) broadcast and marks it airborne.
pub fn apply_server_corpse_launch(
    corpse_id: u64,
    origin_x: f32,
    origin_y: f32,
    skill_id: u16,
) -> bool {
    if !is_active() {
        return false;
    }
    let applied = engine_bridge::apply_server_corpse_launch(corpse_id, origin_x, origin_y, skill_id);
    if applied {
        CORPSE_LAUNCHES_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
    applied
}

/// Smoothly converges an airborne/swirling ragdoll corpse onto the server's authoritative landing
/// ground coordinates `(world_x, world_y)` and marks it grounded and targetable.
pub fn apply_server_corpse_landing(unit_id: u64, world_x: f32, world_y: f32) -> bool {
    if !is_active() {
        return false;
    }
    let applied = engine_bridge::apply_server_corpse_landing(unit_id, world_x, world_y);
    if applied {
        CORPSE_LANDINGS_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
    applied
}

// ---------------------------------------------------------------------------
// Dynamic 0xEC Mod-Channel Wire Codec (Matches `d2-server-data::ragdoll_mod`)
// ---------------------------------------------------------------------------

/// Sub-opcode `0x01`: S2C corpse became airborne (8 bytes) or exclusive `CorpseGrab` (15 bytes).
pub const SUBOP_CORPSE_AIRBORNE: u8 = 0x01;
/// Sub-opcode `0x01` (15-byte form): S2C exclusive `CorpseGrab` broadcast.
pub const SUBOP_CORPSE_GRAB: u8 = 0x01;
/// Sub-opcode `0x02`: S2C corpse touched down at integer tile (13 bytes) or `CorpseLaunch` (15 bytes).
pub const SUBOP_CORPSE_LANDED: u8 = 0x02;
/// Sub-opcode `0x02` (15-byte form): S2C directional/radial `CorpseLaunch` broadcast.
pub const SUBOP_CORPSE_LAUNCH: u8 = 0x02;
/// Sub-opcode `0x03`: C2S client transport request (15 bytes) or S2C `CorpseLand` (13 bytes).
pub const SUBOP_REQUEST_CORPSE_TRANSPORT: u8 = 0x03;
/// Sub-opcode `0x03` (13-byte form): S2C authoritative `CorpseLand` release & landing target.
pub const SUBOP_CORPSE_LAND: u8 = 0x03;
/// Sub-opcode `0x04` (15-byte form): C2S bounded float-coordinate `RequestCorpseTransport`.
pub const SUBOP_REQUEST_CORPSE_TRANSPORT_F32: u8 = 0x04;

/// Wire impulse classification byte carried by [`CorpseTransportMessage::CorpseAirborne`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CorpseImpulseKind {
    Whirlwind = 1,
    Tornado = 2,
    Blast = 3,
}

impl CorpseImpulseKind {
    pub fn from_wire(raw: u8) -> Result<Self, String> {
        match raw {
            1 => Ok(Self::Whirlwind),
            2 => Ok(Self::Tornado),
            3 => Ok(Self::Blast),
            other => Err(format!("unknown corpse impulse kind {other}")),
        }
    }

    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

/// Exact payload framing for `ragdoll-physics` dynamic `0xEC` mod-channel messages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CorpseTransportMessage {
    /// `0x01` S2C (8 bytes): `[0x01][unit_id: u32 LE][impulse_kind: u8][flight_ticks: u16 LE]`
    CorpseAirborne {
        unit_id: u32,
        impulse_kind: CorpseImpulseKind,
        flight_ticks: u16,
    },
    /// `0x01` S2C (15 bytes): `[0x01][corpse_id: u32 LE][caster_id: u32 LE][skill_id: u16 LE][missile_id: u32 LE]`
    CorpseGrab {
        corpse_id: u32,
        caster_id: u32,
        skill_id: u16,
        missile_id: u32,
    },
    /// `0x02` S2C (13 bytes): `[0x02][unit_id: u32 LE][x: i32 LE][y: i32 LE]`
    CorpseLanded { unit_id: u32, x: i32, y: i32 },
    /// `0x02` S2C (15 bytes): `[0x02][corpse_id: u32 LE][origin_x: f32 LE][origin_y: f32 LE][skill_id: u16 LE]`
    CorpseLaunch {
        corpse_id: u32,
        origin_x: f32,
        origin_y: f32,
        skill_id: u16,
    },
    /// `0x03` S2C (13 bytes): `[0x03][corpse_id: u32 LE][target_x: f32 LE][target_y: f32 LE]`
    CorpseLand {
        corpse_id: u32,
        target_x: f32,
        target_y: f32,
    },
    /// `0x03` C2S (15 bytes): `[0x03][unit_id: u32 LE][target_x: i32 LE][target_y: i32 LE][flight_ticks: u16 LE]`
    RequestCorpseTransport {
        unit_id: u32,
        target_x: i32,
        target_y: i32,
        flight_ticks: u16,
    },
    /// `0x04` C2S (15 bytes): `[0x04][corpse_id: u32 LE][target_x: f32 LE][target_y: f32 LE][flight_ticks: u16 LE]`
    CorpseTransportRequest {
        corpse_id: u32,
        target_x: f32,
        target_y: f32,
        flight_ticks: u16,
    },
}

impl CorpseTransportMessage {
    /// Encodes this message into its exact little-endian wire payload bytes.
    pub fn encode(&self) -> Vec<u8> {
        match *self {
            Self::CorpseAirborne {
                unit_id,
                impulse_kind,
                flight_ticks,
            } => {
                let mut out = Vec::with_capacity(8);
                out.push(SUBOP_CORPSE_AIRBORNE);
                out.extend_from_slice(&unit_id.to_le_bytes());
                out.push(impulse_kind.to_wire());
                out.extend_from_slice(&flight_ticks.to_le_bytes());
                out
            }
            Self::CorpseGrab {
                corpse_id,
                caster_id,
                skill_id,
                missile_id,
            } => {
                let mut out = Vec::with_capacity(15);
                out.push(SUBOP_CORPSE_GRAB);
                out.extend_from_slice(&corpse_id.to_le_bytes());
                out.extend_from_slice(&caster_id.to_le_bytes());
                out.extend_from_slice(&skill_id.to_le_bytes());
                out.extend_from_slice(&missile_id.to_le_bytes());
                out
            }
            Self::CorpseLanded { unit_id, x, y } => {
                let mut out = Vec::with_capacity(13);
                out.push(SUBOP_CORPSE_LANDED);
                out.extend_from_slice(&unit_id.to_le_bytes());
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
                out
            }
            Self::CorpseLaunch {
                corpse_id,
                origin_x,
                origin_y,
                skill_id,
            } => {
                let mut out = Vec::with_capacity(15);
                out.push(SUBOP_CORPSE_LAUNCH);
                out.extend_from_slice(&corpse_id.to_le_bytes());
                out.extend_from_slice(&origin_x.to_le_bytes());
                out.extend_from_slice(&origin_y.to_le_bytes());
                out.extend_from_slice(&skill_id.to_le_bytes());
                out
            }
            Self::CorpseLand {
                corpse_id,
                target_x,
                target_y,
            } => {
                let mut out = Vec::with_capacity(13);
                out.push(SUBOP_CORPSE_LAND);
                out.extend_from_slice(&corpse_id.to_le_bytes());
                out.extend_from_slice(&target_x.to_le_bytes());
                out.extend_from_slice(&target_y.to_le_bytes());
                out
            }
            Self::RequestCorpseTransport {
                unit_id,
                target_x,
                target_y,
                flight_ticks,
            } => {
                let mut out = Vec::with_capacity(15);
                out.push(SUBOP_REQUEST_CORPSE_TRANSPORT);
                out.extend_from_slice(&unit_id.to_le_bytes());
                out.extend_from_slice(&target_x.to_le_bytes());
                out.extend_from_slice(&target_y.to_le_bytes());
                out.extend_from_slice(&flight_ticks.to_le_bytes());
                out
            }
            Self::CorpseTransportRequest {
                corpse_id,
                target_x,
                target_y,
                flight_ticks,
            } => {
                let mut out = Vec::with_capacity(15);
                out.push(SUBOP_REQUEST_CORPSE_TRANSPORT_F32);
                out.extend_from_slice(&corpse_id.to_le_bytes());
                out.extend_from_slice(&target_x.to_le_bytes());
                out.extend_from_slice(&target_y.to_le_bytes());
                out.extend_from_slice(&flight_ticks.to_le_bytes());
                out
            }
        }
    }

    /// Decodes a little-endian `0xEC` `ragdoll-physics` mod-channel payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let Some(&subop) = bytes.first() else {
            return Err("empty ragdoll corpse transport payload".to_owned());
        };
        match (subop, bytes.len()) {
            (SUBOP_CORPSE_AIRBORNE, 8) => {
                let unit_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let impulse_kind = CorpseImpulseKind::from_wire(bytes[5])?;
                let flight_ticks = u16::from_le_bytes(bytes[6..8].try_into().unwrap());
                Ok(Self::CorpseAirborne {
                    unit_id,
                    impulse_kind,
                    flight_ticks,
                })
            }
            (SUBOP_CORPSE_GRAB, 15) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let caster_id = u32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let skill_id = u16::from_le_bytes(bytes[9..11].try_into().unwrap());
                let missile_id = u32::from_le_bytes(bytes[11..15].try_into().unwrap());
                Ok(Self::CorpseGrab {
                    corpse_id,
                    caster_id,
                    skill_id,
                    missile_id,
                })
            }
            (SUBOP_CORPSE_AIRBORNE, len) => Err(format!(
                "sub-opcode 0x01 expects 8 bytes (CorpseAirborne) or 15 bytes (CorpseGrab), got {len}"
            )),
            (SUBOP_CORPSE_LANDED, 13) => {
                let unit_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let x = i32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let y = i32::from_le_bytes(bytes[9..13].try_into().unwrap());
                Ok(Self::CorpseLanded { unit_id, x, y })
            }
            (SUBOP_CORPSE_LAUNCH, 15) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let origin_x = f32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let origin_y = f32::from_le_bytes(bytes[9..13].try_into().unwrap());
                let skill_id = u16::from_le_bytes(bytes[13..15].try_into().unwrap());
                if !origin_x.is_finite() || !origin_y.is_finite() {
                    return Err("CorpseLaunch contains non-finite origin coordinates".to_owned());
                }
                Ok(Self::CorpseLaunch {
                    corpse_id,
                    origin_x,
                    origin_y,
                    skill_id,
                })
            }
            (SUBOP_CORPSE_LANDED, len) => Err(format!(
                "sub-opcode 0x02 expects 13 bytes (CorpseLanded) or 15 bytes (CorpseLaunch), got {len}"
            )),
            (SUBOP_CORPSE_LAND, 13) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let target_x = f32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let target_y = f32::from_le_bytes(bytes[9..13].try_into().unwrap());
                if !target_x.is_finite() || !target_y.is_finite() {
                    return Err("CorpseLand contains non-finite target coordinates".to_owned());
                }
                Ok(Self::CorpseLand {
                    corpse_id,
                    target_x,
                    target_y,
                })
            }
            (SUBOP_REQUEST_CORPSE_TRANSPORT, 15) => {
                let unit_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let target_x = i32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let target_y = i32::from_le_bytes(bytes[9..13].try_into().unwrap());
                let flight_ticks = u16::from_le_bytes(bytes[13..15].try_into().unwrap());
                Ok(Self::RequestCorpseTransport {
                    unit_id,
                    target_x,
                    target_y,
                    flight_ticks,
                })
            }
            (SUBOP_REQUEST_CORPSE_TRANSPORT, len) => Err(format!(
                "sub-opcode 0x03 expects 13 bytes (CorpseLand) or 15 bytes (RequestCorpseTransport), got {len}"
            )),
            (SUBOP_REQUEST_CORPSE_TRANSPORT_F32, 15) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let target_x = f32::from_le_bytes(bytes[5..9].try_into().unwrap());
                let target_y = f32::from_le_bytes(bytes[9..13].try_into().unwrap());
                let flight_ticks = u16::from_le_bytes(bytes[13..15].try_into().unwrap());
                if !target_x.is_finite() || !target_y.is_finite() {
                    return Err("CorpseTransportRequest contains non-finite coordinates".to_owned());
                }
                Ok(Self::CorpseTransportRequest {
                    corpse_id,
                    target_x,
                    target_y,
                    flight_ticks,
                })
            }
            (SUBOP_REQUEST_CORPSE_TRANSPORT_F32, len) => Err(format!(
                "sub-opcode 0x04 expects 15 bytes (CorpseTransportRequest), got {len}"
            )),
            (other, _) => Err(format!("unknown ragdoll corpse transport sub-opcode 0x{other:02x}")),
        }
    }
}

/// Decodes an incoming S2C `0xEC` `ragdoll-physics` payload (`CorpseAirborne`, `CorpseGrab`,
/// `CorpseLanded`, `CorpseLaunch`, or `CorpseLand`) and wires it directly into the active client
/// presentation `RagdollWorld`.
pub fn handle_s2c_corpse_transport(
    payload: &[u8],
    subtile_to_world_xz: impl FnOnce(f32, f32) -> [f32; 2],
) -> Result<CorpseTransportMessage, String> {
    let msg = CorpseTransportMessage::decode(payload)?;
    match msg {
        CorpseTransportMessage::CorpseAirborne {
            unit_id,
            impulse_kind,
            flight_ticks,
        } => {
            let _ = mark_corpse_airborne(u64::from(unit_id), impulse_kind.to_wire(), flight_ticks);
        }
        CorpseTransportMessage::CorpseGrab {
            corpse_id,
            caster_id,
            skill_id,
            missile_id,
        } => {
            let _ = apply_server_corpse_grab(
                u64::from(corpse_id),
                caster_id,
                skill_id,
                missile_id,
            );
        }
        CorpseTransportMessage::CorpseLanded { unit_id, x, y } => {
            let [wx, wz] = subtile_to_world_xz(x as f32, y as f32);
            let _ = apply_server_corpse_landing(u64::from(unit_id), wx, wz);
        }
        CorpseTransportMessage::CorpseLaunch {
            corpse_id,
            origin_x,
            origin_y,
            skill_id,
        } => {
            let [wx, wz] = subtile_to_world_xz(origin_x, origin_y);
            let _ = apply_server_corpse_launch(u64::from(corpse_id), wx, wz, skill_id);
        }
        CorpseTransportMessage::CorpseLand {
            corpse_id,
            target_x,
            target_y,
        } => {
            let [wx, wz] = subtile_to_world_xz(target_x, target_y);
            let _ = apply_server_corpse_landing(u64::from(corpse_id), wx, wz);
        }
        CorpseTransportMessage::RequestCorpseTransport { .. }
        | CorpseTransportMessage::CorpseTransportRequest { .. } => {
            return Err("unexpected C2S RequestCorpseTransport on S2C handler".to_owned());
        }
    }
    Ok(msg)
}

/// Display metadata surfaced by the Mods panel when the bundled showcase mod is registered
/// without an on-disk override folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundledModDisplayMeta {
    pub author: String,
    pub description: String,
    pub source_label: String,
    pub layer_summary: String,
}

/// Returns Mods-panel display metadata for known bundled client showcase mods.
pub fn bundled_display_meta(id: &str) -> Option<BundledModDisplayMeta> {
    if id != MOD_ID {
        return None;
    }
    let manifest = bundled_manifest().ok()?;
    Some(BundledModDisplayMeta {
        author: "Idea by 4Spartah".to_owned(),
        description: manifest.description,
        source_label: "Bundled (mods/ragdoll-physics/mod.toml)".to_owned(),
        layer_summary: "client:ragdoll-physics".to_owned(),
    })
}

/// Parses the embedded default `mods/ragdoll-physics/mod.toml` manifest.
pub fn bundled_manifest() -> ModResult<ModManifest> {
    ModManifest::parse_toml(BUNDLED_MANIFEST_TOML)
}

/// Extracts an optional top-level `client_plugin = "..."` key from raw `mod.toml` text
/// (client-only companion to `builtin_plugin` that `d2-server --mods-dir` safely ignores).
pub fn extract_toml_client_plugin(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, rest)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "client_plugin" {
            continue;
        }
        let val = rest.trim();
        if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            let unescaped = inner.replace("\\\"", "\"").replace("\\\\", "\\");
            if !unescaped.trim().is_empty() {
                return Some(unescaped);
            }
        } else if let Some(inner) = val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            if !inner.trim().is_empty() {
                return Some(inner.to_owned());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Engine Bridge (world feature vs lightweight headless/core-test fallback)
// ---------------------------------------------------------------------------

#[cfg(feature = "world")]
mod engine_bridge {
    use d2r_render::ragdoll::{self, ImpulseEvent, PhysicsConfig, VortexField};
    use serde_json::Value;

    pub fn enable(intensity: f32) {
        let mut cfg = PhysicsConfig::default();
        if (intensity - 1.0).abs() > 1e-4 {
            cfg.impulse_scale = intensity;
            cfg.hit_recoil_scale = intensity;
            cfg.prop_reaction_scale = intensity;
        }
        ragdoll::set_global_config(cfg);
        ragdoll::set_enabled(true);
    }

    pub fn disable_and_reset() {
        ragdoll::set_enabled(false);
    }

    pub fn reset_scene() {
        ragdoll::reset_global();
    }

    pub fn handle_impulse_json(val: &Value) -> bool {
        let Ok(event) = serde_json::from_value::<ImpulseEvent>(val.clone()) else {
            return false;
        };
        ragdoll::push_global_impulse(event);
        true
    }

    pub fn handle_vortex_json(val: &Value) -> bool {
        let Ok(field) = serde_json::from_value::<VortexField>(val.clone()) else {
            return false;
        };
        ragdoll::push_global_vortex(field);
        true
    }

    pub fn is_corpse_airborne(unit_id: u64) -> bool {
        ragdoll::is_corpse_airborne(unit_id)
    }

    pub fn mark_corpse_airborne(unit_id: u64, impulse_kind: u8, flight_ticks: u16) -> bool {
        ragdoll::mark_corpse_airborne(unit_id, impulse_kind, flight_ticks)
    }

    pub fn apply_server_corpse_grab(
        corpse_id: u64,
        caster_id: u32,
        skill_id: u16,
        missile_id: u32,
    ) -> bool {
        ragdoll::apply_server_corpse_grab(corpse_id, caster_id, skill_id, missile_id)
    }

    pub fn apply_server_corpse_launch(
        corpse_id: u64,
        origin_x: f32,
        origin_y: f32,
        skill_id: u16,
    ) -> bool {
        ragdoll::apply_server_corpse_launch(corpse_id, origin_x, origin_y, skill_id)
    }

    pub fn apply_server_corpse_landing(unit_id: u64, world_x: f32, world_y: f32) -> bool {
        ragdoll::apply_server_corpse_landing(unit_id, world_x, world_y)
    }

    pub fn act_hd_to_plan_hd(act_hd: [f32; 2]) -> [f32; 2] {
        ragdoll::act_hd_to_plan_hd(act_hd)
    }

    pub fn handle_corpse_landing_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        let Some(unit_id) = obj.get("unit_id").and_then(Value::as_u64) else {
            return false;
        };
        let Some(world_x) = obj.get("world_x").and_then(Value::as_f64).map(|v| v as f32) else {
            return false;
        };
        let Some(world_y) = obj
            .get("world_y")
            .or_else(|| obj.get("world_z"))
            .and_then(Value::as_f64)
            .map(|v| v as f32)
        else {
            return false;
        };
        ragdoll::apply_server_corpse_landing(unit_id, world_x, world_y)
    }

    pub fn handle_config_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        let mut cfg = ragdoll::global_config();
        let mut changed = false;
        let f = |key: &str| obj.get(key).and_then(Value::as_f64).map(|v| v as f32);
        if let Some(v) = f("gravity") {
            cfg.gravity = v;
            changed = true;
        }
        if let Some(v) = f("impulse_scale") {
            cfg.impulse_scale = v;
            changed = true;
        }
        if let Some(v) = f("air_damping") {
            cfg.air_damping = v;
            changed = true;
        }
        if let Some(v) = f("ground_restitution") {
            cfg.ground_restitution = v;
            changed = true;
        }
        if let Some(v) = f("ground_friction") {
            cfg.ground_friction = v;
            changed = true;
        }
        if let Some(v) = f("wall_restitution") {
            cfg.wall_restitution = v;
            changed = true;
        }
        if let Some(v) = f("max_corpse_drift_hd") {
            cfg.max_corpse_drift_hd = v;
            changed = true;
        }
        if let Some(v) = f("hit_recoil_scale") {
            cfg.hit_recoil_scale = v;
            changed = true;
        }
        if let Some(v) = f("prop_reaction_scale") {
            cfg.prop_reaction_scale = v;
            changed = true;
        }
        if let Some(v) = f("wind_strength") {
            cfg.wind_strength = v;
            changed = true;
        }
        if changed {
            ragdoll::set_global_config(cfg);
        }
        changed
    }
}

#[cfg(not(feature = "world"))]
mod engine_bridge {
    use serde_json::Value;
    use std::sync::Mutex;

    #[derive(Default)]
    struct StubState {
        enabled: bool,
        intensity: f32,
        last_impulse: Option<Value>,
        last_vortex: Option<Value>,
    }

    static STUB: Mutex<StubState> = Mutex::new(StubState {
        enabled: false,
        intensity: 1.0,
        last_impulse: None,
        last_vortex: None,
    });

    pub fn enable(intensity: f32) {
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        s.enabled = true;
        s.intensity = intensity;
    }

    pub fn disable_and_reset() {
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        s.enabled = false;
        s.last_impulse = None;
        s.last_vortex = None;
    }

    pub fn reset_scene() {
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        s.last_impulse = None;
        s.last_vortex = None;
    }

    pub fn handle_impulse_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        if !obj.contains_key("origin") || !obj.contains_key("radius") || !obj.contains_key("strength") {
            return false;
        }
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        s.last_impulse = Some(val.clone());
        true
    }

    pub fn handle_vortex_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        if !obj.contains_key("origin") || !obj.contains_key("radius") || !obj.contains_key("swirl_strength") {
            return false;
        }
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        s.last_vortex = Some(val.clone());
        true
    }

    pub fn is_corpse_airborne(_unit_id: u64) -> bool {
        false
    }

    pub fn mark_corpse_airborne(_unit_id: u64, impulse_kind: u8, _flight_ticks: u16) -> bool {
        (1..=3).contains(&impulse_kind)
    }

    pub fn apply_server_corpse_grab(
        _corpse_id: u64,
        _caster_id: u32,
        skill_id: u16,
        _missile_id: u32,
    ) -> bool {
        skill_id > 0
    }

    pub fn apply_server_corpse_launch(
        _corpse_id: u64,
        origin_x: f32,
        origin_y: f32,
        _skill_id: u16,
    ) -> bool {
        origin_x.is_finite() && origin_y.is_finite()
    }

    pub fn apply_server_corpse_landing(_unit_id: u64, world_x: f32, world_y: f32) -> bool {
        world_x.is_finite() && world_y.is_finite()
    }

    pub fn act_hd_to_plan_hd(act_hd: [f32; 2]) -> [f32; 2] {
        act_hd
    }

    pub fn handle_corpse_landing_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        obj.get("unit_id").and_then(Value::as_u64).is_some()
            && obj.get("world_x").and_then(Value::as_f64).is_some()
            && obj
                .get("world_y")
                .or_else(|| obj.get("world_z"))
                .and_then(Value::as_f64)
                .is_some()
    }

    pub fn handle_config_json(val: &Value) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        if let Some(v) = obj.get("impulse_scale").and_then(Value::as_f64) {
            let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
            s.intensity = (v as f32).clamp(0.0, 4.0);
            return true;
        }
        !obj.is_empty()
    }
}

/// Native Tier 3 `d2-mod` plugin for Ragdoll & World Physics.
pub struct RagdollPhysicsPlugin {
    intensity: f32,
}

impl Default for RagdollPhysicsPlugin {
    fn default() -> Self {
        let intensity = match env_override() {
            EnvOverride::ForceEnabled { intensity } => intensity,
            _ => 1.0,
        };
        Self { intensity }
    }
}

impl RagdollPhysicsPlugin {
    /// Creates a plugin instance with an explicit default intensity multiplier.
    pub fn with_intensity(intensity: f32) -> Self {
        Self {
            intensity: intensity.clamp(0.1, 3.0),
        }
    }
}

impl ModPlugin for RagdollPhysicsPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(MOD_ID, "Ragdoll & World Physics", "0.1.0");
        meta.description = "Articulated skeleton death ragdolls, directional hit-lean recoil, spell blast and vortex physics, and reactive world scenery. Inspired by 4Spartah's D2R Ragdoll Physics Mod (https://www.nexusmods.com/diablo2resurrected/mods/1402).".to_owned();
        meta.load_order = 50;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        engine_bridge::enable(self.intensity);
        PLUGIN_ACTIVE.store(true, Ordering::Relaxed);

        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, |_payload| {
            engine_bridge::reset_scene();
            WORLD_RESETS_OBSERVED.fetch_add(1, Ordering::Relaxed);
            HookFlow::Continue
        });

        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, |_payload| {
            engine_bridge::reset_scene();
            WORLD_RESETS_OBSERVED.fetch_add(1, Ordering::Relaxed);
            HookFlow::Continue
        });

        ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, |_payload| {
            FRAME_TICKS_OBSERVED.fetch_add(1, Ordering::Relaxed);
            HookFlow::Continue
        });

        ctx.register_json_hook(HOOK_IMPULSE, Phase::After, 0, |payload: &mut Value| {
            if engine_bridge::handle_impulse_json(payload) {
                IMPULSES_DISPATCHED.fetch_add(1, Ordering::Relaxed);
            }
            HookFlow::Continue
        });

        ctx.register_json_hook(HOOK_VORTEX, Phase::After, 0, |payload: &mut Value| {
            if engine_bridge::handle_vortex_json(payload) {
                VORTICES_DISPATCHED.fetch_add(1, Ordering::Relaxed);
            }
            HookFlow::Continue
        });

        ctx.register_json_hook(HOOK_CONFIG, Phase::After, 0, |payload: &mut Value| {
            let _ = engine_bridge::handle_config_json(payload);
            HookFlow::Continue
        });

        ctx.register_json_hook(HOOK_CORPSE_LANDING, Phase::After, 0, |payload: &mut Value| {
            if engine_bridge::handle_corpse_landing_json(payload) {
                CORPSE_LANDINGS_APPLIED.fetch_add(1, Ordering::Relaxed);
            }
            HookFlow::Continue
        });

        ctx.log(
            LogLevel::Info,
            &format!(
                "enabled presentation ragdoll & world physics (intensity={:.2})",
                self.intensity
            ),
        );
        Ok(())
    }

    fn on_disable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        PLUGIN_ACTIVE.store(false, Ordering::Relaxed);
        engine_bridge::disable_and_reset();
        ctx.log(
            LogLevel::Info,
            "disabled presentation ragdoll & world physics and restored default animations",
        );
        Ok(())
    }

    fn on_net_message(
        &mut self,
        ctx: &mut ModContext,
        _sender_id: u32,
        _channel_id: u16,
        payload: &[u8],
    ) -> ModResult<()> {
        if let Err(err) = handle_s2c_corpse_transport(payload, |x, y| {
            engine_bridge::act_hd_to_plan_hd(crate::world_feed::ground_hd([x, y]))
        }) {
            ctx.log(
                LogLevel::Warn,
                &format!("ignored invalid 0xEC corpse transport payload: {err}"),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookRegistry, ModManager};
    use std::sync::Arc;

    #[test]
    fn bundled_manifest_parses_cleanly_with_valid_semver_and_server_compatibility() {
        let manifest = bundled_manifest().expect("bundled mod.toml parses");
        assert_eq!(manifest.id, MOD_ID);
        assert_eq!(manifest.version, "0.1.0");
        assert!(
            !manifest.description.to_ascii_lowercase().contains("clean-room"),
            "player-facing description must not contain clean-room jargon: {}",
            manifest.description
        );
        assert!(manifest.description.contains("4Spartah"));
        assert!(manifest.description.contains("https://www.nexusmods.com/diablo2resurrected/mods/1402"));
        let plugin_meta = RagdollPhysicsPlugin::default().metadata();
        assert_eq!(plugin_meta.description, manifest.description);
        assert!(!manifest.enabled, "showcase mod defaults to off for zero-overhead unmodded runs");
        assert!(
            manifest.builtin_plugin.is_none(),
            "mod.toml must not declare server-incompatible builtin_plugin; use client_plugin instead"
        );
        assert!(manifest.wasm_module.is_none());
        assert!(!manifest.has_data_layer());
        assert_eq!(
            extract_toml_client_plugin(BUNDLED_MANIFEST_TOML).as_deref(),
            Some(MOD_ID)
        );

        // Simulate embedded `d2-server --mods-dir`: a bare ModManager with NO client builtins
        // registered must discover and enable this manifest cleanly without failing!
        let tmp = std::env::temp_dir().join(format!(
            "d2r_server_compat_ragdoll_{}",
            std::process::id()
        ));
        let mod_dir = tmp.join("ragdoll-physics");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&mod_dir).unwrap();

        // Test both default (enabled = false) and user-edited (enabled = true) on server side.
        let enabled_copy = BUNDLED_MANIFEST_TOML.replace("enabled = false", "enabled = true");
        std::fs::write(mod_dir.join("mod.toml"), enabled_copy).unwrap();

        let server_hooks = Arc::new(HookRegistry::new());
        let mut server_mgr = ModManager::new(Arc::clone(&server_hooks));
        let discovered = server_mgr
            .discover_dir(&tmp)
            .expect("d2-server discover_dir must accept client-only ragdoll-physics manifest");
        assert_eq!(discovered.len(), 1);
        let enabled = server_mgr
            .enable_all()
            .expect("d2-server enable_all must succeed without client builtins");
        assert_eq!(enabled.len(), 1);
        assert!(
            !server_hooks.has_any_hooks(),
            "client-only ragdoll mod must register zero hooks on d2-server"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn env_override_parses_booleans_and_numeric_intensity() {
        assert_eq!(parse_env_override(None), EnvOverride::Unset);
        assert_eq!(parse_env_override(Some("")), EnvOverride::Unset);
        assert_eq!(parse_env_override(Some("0")), EnvOverride::ForceDisabled);
        assert_eq!(parse_env_override(Some("false")), EnvOverride::ForceDisabled);
        assert_eq!(parse_env_override(Some("OFF")), EnvOverride::ForceDisabled);
        assert_eq!(
            parse_env_override(Some("1")),
            EnvOverride::ForceEnabled { intensity: 1.0 }
        );
        assert_eq!(
            parse_env_override(Some("true")),
            EnvOverride::ForceEnabled { intensity: 1.0 }
        );
        assert_eq!(
            parse_env_override(Some("1.75")),
            EnvOverride::ForceEnabled { intensity: 1.75 }
        );
        assert_eq!(
            parse_env_override(Some("99.0")),
            EnvOverride::ForceEnabled { intensity: 3.0 }
        );
    }

    static GLOBAL_RAGDOLL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn plugin_toggle_on_off_cleanly_resets_and_dispatches_intermod_physics_hooks() {
        let _guard = GLOBAL_RAGDOLL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .builtins_mut()
            .register(MOD_ID, || Box::new(RagdollPhysicsPlugin::with_intensity(1.25)));

        let mut manifest = bundled_manifest().unwrap();
        manifest.builtin_plugin = Some(MOD_ID.to_owned());
        manager.register_manifest(manifest, None).unwrap();

        // Disabled by default: zero hooks registered and plugin inactive.
        let initial = manager.enable_all().unwrap();
        assert!(initial.is_empty());
        assert!(!hooks.has_any_hooks());

        // Toggle ON: activates plugin and registers lifecycle + custom physics hooks.
        manager.enable_mod(MOD_ID).expect("enable ragdoll-physics");
        assert!(is_active());
        assert!(hooks.has_hooks(HOOK_IMPULSE));
        assert!(hooks.has_hooks(HOOK_VORTEX));
        assert!(hooks.has_hooks(HOOK_CONFIG));
        assert!(hooks.has_hooks(HOOK_CORPSE_LANDING));

        let before = metrics();
        let mut imp = serde_json::json!({
            "origin": [12.0, 0.0, 8.0],
            "radius": 9.0,
            "strength": 20.0,
            "upward_lift": 10.0
        });
        let r1 = hooks.dispatch_json(HOOK_IMPULSE, &mut imp);
        assert!(r1.errors.is_empty());
        assert_eq!(r1.invoked, 1);

        let mut vort = serde_json::json!({
            "origin": [10.0, 0.0, 10.0],
            "radius": 7.5,
            "swirl_strength": 36.0,
            "inward_pull": 12.0,
            "upward_lift": 18.0,
            "remaining_s": 1.5
        });
        let r2 = hooks.dispatch_json(HOOK_VORTEX, &mut vort);
        assert!(r2.errors.is_empty());
        assert_eq!(r2.invoked, 1);

        let after = metrics();
        assert_eq!(after.impulses_dispatched, before.impulses_dispatched + 1);
        assert_eq!(after.vortices_dispatched, before.vortices_dispatched + 1);

        // Toggle OFF: deregisters every hook immediately and resets physics to zero overhead.
        let removed = manager.disable_mod(MOD_ID).expect("disable ragdoll-physics");
        assert!(removed >= 6);
        assert!(!is_active());
        assert!(!hooks.has_any_hooks());
    }

    #[test]
    fn corpse_transport_0xec_subopcodes_round_trip_exact_wire_bytes() {
        let airborne = CorpseTransportMessage::CorpseAirborne {
            unit_id: 0x1122_3344,
            impulse_kind: CorpseImpulseKind::Tornado,
            flight_ticks: 18,
        };
        let b1 = airborne.encode();
        assert_eq!(b1.len(), 8);
        assert_eq!(b1[0], SUBOP_CORPSE_AIRBORNE);
        assert_eq!(b1[5], 2);
        assert_eq!(CorpseTransportMessage::decode(&b1).unwrap(), airborne);

        let landed = CorpseTransportMessage::CorpseLanded {
            unit_id: 0x5566_7788,
            x: 5120,
            y: -4096,
        };
        let b2 = landed.encode();
        assert_eq!(b2.len(), 13);
        assert_eq!(b2[0], SUBOP_CORPSE_LANDED);
        assert_eq!(CorpseTransportMessage::decode(&b2).unwrap(), landed);

        let req = CorpseTransportMessage::RequestCorpseTransport {
            unit_id: 42,
            target_x: 5140,
            target_y: 4110,
            flight_ticks: 15,
        };
        let b3 = req.encode();
        assert_eq!(b3.len(), 15);
        assert_eq!(b3[0], SUBOP_REQUEST_CORPSE_TRANSPORT);
        assert_eq!(CorpseTransportMessage::decode(&b3).unwrap(), req);

        // Malformed lengths, unknown sub-opcode, and C2S-on-S2C rejection.
        assert!(CorpseTransportMessage::decode(&[]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x01, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x02, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x03, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x99, 0, 0]).is_err());
        assert!(handle_s2c_corpse_transport(&b3, |x, y| [x as f32, y as f32]).is_err());
    }

    #[cfg(feature = "world")]
    #[test]
    fn world_engine_ragdoll_recoil_vortex_scenery_and_server_landing_end_to_end() {
        use d2r_assets::skeleton::{Bone, Skeleton, Transform};
        use d2r_render::ragdoll::{
            self, ClosureTerrain, FlatTerrain, PhysicsConfig, PhysicsWorld, PropClass,
            build_rest_pose, classify_prop_path,
        };

        fn mk_bone(name: &str, parent: i32, lt: [f32; 3], wp: [f32; 3]) -> Bone {
            Bone {
                name: name.to_owned(),
                parent,
                local: Transform {
                    flags: 1,
                    translation: lt,
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                },
                inverse: [
                    1.0, 0.0, 0.0, 0.0,
                    0.0, 1.0, 0.0, 0.0,
                    0.0, 0.0, 1.0, 0.0,
                    -wp[0], -wp[1], -wp[2], 1.0,
                ],
            }
        }

        let skel = Skeleton {
            name: "client_test_humanoid".to_owned(),
            bones: vec![
                mk_bone("root", -1, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
                mk_bone("pelvis", 0, [0.0, 1.8, 0.0], [0.0, 1.8, 0.0]),
                mk_bone("spine", 1, [0.0, 0.8, 0.0], [0.0, 2.6, 0.0]),
                mk_bone("chest", 2, [0.0, 0.8, 0.0], [0.0, 3.4, 0.0]),
                mk_bone("head", 3, [0.0, 0.7, 0.0], [0.0, 4.1, 0.0]),
                mk_bone("left_arm", 3, [-0.9, -0.1, 0.0], [-0.9, 3.3, 0.0]),
                mk_bone("right_arm", 3, [0.9, -0.1, 0.0], [0.9, 3.3, 0.0]),
                mk_bone("left_leg", 1, [-0.4, -1.6, 0.0], [-0.4, 0.2, 0.0]),
            ],
        };
        let rest_pose = build_rest_pose(&skel);
        let actor_world = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            10.0, 0.0, 10.0, 1.0,
        ];

        // 1. Living hit-lean recoil leans away from incoming blow and recovers elastically.
        let mut world = PhysicsWorld::new(PhysicsConfig::default());
        let flat = FlatTerrain { floor_y: 0.0 };
        world.record_unit_hit(100, [10.0, 0.0, 10.0], 0.0, Some([7.0, 0.0, 10.0]), 1.3);
        assert!(world.has_active_recoil(100));
        let mut peak_head_dx = 0.0f32;
        for _ in 0..10 {
            world.step(1.0 / 60.0, &flat);
            if let Some(rp) = world.sample_living_recoil(100, &skel, &rest_pose, &actor_world) {
                assert!(rp.skin.iter().flatten().all(|v| v.is_finite()));
                peak_head_dx = peak_head_dx.max(rp.world[4][12] - rest_pose.world[4][12]);
            }
        }
        assert!(peak_head_dx > 0.2, "expected upper-body lean away (+X), got {peak_head_dx}");

        // 2. Death ragdoll starts with zero pop, launches along hit vector, bounces off wall, settles.
        let _ = world.sample_death_ragdoll(100, &skel, &rest_pose, &actor_world, [10.0, 0.0, 10.0], 0.0);
        assert!(world.is_corpse_airborne(100));
        let wall_terrain = ClosureTerrain {
            height_fn: |_x, _z| 0.0,
            walkable_fn: |x, _z| x < 14.0,
        };
        for _ in 0..240 {
            world.step(1.0 / 60.0, &wall_terrain);
            let r = world.ragdoll(100).unwrap();
            assert!(r.max_bone_length_error() < 0.08);
            assert!(r.center_of_mass().x <= 14.2);
        }
        assert!(world.ragdoll(100).unwrap().is_sleeping());

        // 3. Radial Corpse Explosion detonates at its 0.32 s cast action frame to wake the
        //    settled corpse; authoritative server landing converges cleanly.
        let settled = world.ragdoll(100).unwrap().center_of_mass();
        world.emit_skill_cast(74, [settled.x - 1.5, 0.0, settled.z], [settled.x - 1.0, 0.0, settled.z], Some(1));
        assert!(world.ragdoll(100).unwrap().is_sleeping());
        for _ in 0..21 {
            world.step(1.0 / 60.0, &flat);
        }
        assert!(!world.ragdoll(100).unwrap().is_sleeping());
        assert!(world.is_corpse_airborne(100));
        for _ in 0..6 {
            world.step(1.0 / 60.0, &flat);
        }
        assert!(world.apply_server_corpse_landing(100, 18.0, 11.5));
        assert!(!world.is_corpse_airborne(100));
        for _ in 0..50 {
            world.step(1.0 / 60.0, &flat);
        }
        let landed = world.ragdoll(100).unwrap().center_of_mass();
        assert!((landed.x - 18.0).abs() < 0.2 && (landed.z - 11.5).abs() < 0.2);

        // 3b. Mark settled corpse airborne via S2C 0x01 helper, then land via S2C 0x02 landing.
        for _ in 0..240 {
            world.step(1.0 / 60.0, &flat);
        }
        assert!(!world.is_corpse_airborne(100));
        assert!(world.mark_corpse_airborne(100, CorpseImpulseKind::Tornado.to_wire(), 15));
        assert!(world.is_corpse_airborne(100));
        world.step(1.0 / 60.0, &flat);
        assert!(world.is_corpse_airborne(100));
        assert!(world.apply_server_corpse_landing(100, 19.0, 12.0));
        assert!(!world.is_corpse_airborne(100));

        // 4. Reactive scenery classifies & scatters barrels while keeping doors static.
        assert_eq!(classify_prop_path("act1/barrel.model", false), PropClass::Scatterable);
        assert_eq!(classify_prop_path("act1/door.model", false), PropClass::Static);
        let barrel = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 20.0, 0.0, 10.0, 1.0];
        let _ = world.sample_prop_world(55, "act1/barrel.model", false, &barrel);
        world.emit_skill_cast(47, [17.0, 0.0, 10.0], [19.0, 0.0, 10.0], Some(1));
        for _ in 0..25 {
            world.step(1.0 / 60.0, &flat);
        }
        let moved_barrel = world.sample_prop_world(55, "act1/barrel.model", false, &barrel);
        assert!(moved_barrel[12] > barrel[12] + 0.1);

        // 5. Global disable restores zero-overhead bypass immediately.
        let _guard = GLOBAL_RAGDOLL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ragdoll::set_enabled(true);
        assert!(ragdoll::is_enabled());
        ragdoll::set_enabled(false);
        assert!(!ragdoll::is_enabled());
        assert_eq!(ragdoll::global_stats().active_ragdolls, 0);
    }

    #[test]
    fn on_net_message_routes_s2c_corpse_transport_into_ragdoll_plugin() {
        let _guard = GLOBAL_RAGDOLL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        let airborne = CorpseTransportMessage::CorpseAirborne {
            unit_id: 77,
            impulse_kind: CorpseImpulseKind::Whirlwind,
            flight_ticks: 18,
        }
        .encode();
        assert!(
            manager
                .dispatch_net_message(MOD_ID, 0, 5, &airborne)
                .unwrap()
        );

        let landed = CorpseTransportMessage::CorpseLanded {
            unit_id: 77,
            x: 5110,
            y: 5025,
        }
        .encode();
        assert!(
            manager
                .dispatch_net_message(MOD_ID, 0, 5, &landed)
                .unwrap()
        );

        // Malformed payload is logged and never aborts the session loop.
        assert!(
            manager
                .dispatch_net_message(MOD_ID, 0, 5, &[0xFF, 0x01])
                .unwrap()
        );

        manager.disable_mod(MOD_ID).unwrap();
    }

    #[test]
    fn corpse_grab_launch_and_land_0xec_round_trip_exact_wire_bytes() {
        let grab = CorpseTransportMessage::CorpseGrab {
            corpse_id: 0x0102_0304,
            caster_id: 0x0506_0708,
            skill_id: 245,
            missile_id: 0x090A_0B0C,
        };
        let b_grab = grab.encode();
        assert_eq!(b_grab.len(), 15);
        assert_eq!(b_grab[0], SUBOP_CORPSE_GRAB);
        assert_eq!(CorpseTransportMessage::decode(&b_grab).unwrap(), grab);

        let launch = CorpseTransportMessage::CorpseLaunch {
            corpse_id: 42,
            origin_x: 5267.5,
            origin_y: 5732.25,
            skill_id: 74,
        };
        let b_launch = launch.encode();
        assert_eq!(b_launch.len(), 15);
        assert_eq!(b_launch[0], SUBOP_CORPSE_LAUNCH);
        assert_eq!(CorpseTransportMessage::decode(&b_launch).unwrap(), launch);

        let land = CorpseTransportMessage::CorpseLand {
            corpse_id: 42,
            target_x: 5274.5,
            target_y: 5740.75,
        };
        let b_land = land.encode();
        assert_eq!(b_land.len(), 13);
        assert_eq!(b_land[0], SUBOP_CORPSE_LAND);
        assert_eq!(CorpseTransportMessage::decode(&b_land).unwrap(), land);

        let req_f32 = CorpseTransportMessage::CorpseTransportRequest {
            corpse_id: 42,
            target_x: 5274.5,
            target_y: 5740.75,
            flight_ticks: 16,
        };
        let b_req_f32 = req_f32.encode();
        assert_eq!(b_req_f32.len(), 15);
        assert_eq!(b_req_f32[0], SUBOP_REQUEST_CORPSE_TRANSPORT_F32);
        assert_eq!(CorpseTransportMessage::decode(&b_req_f32).unwrap(), req_f32);
        assert!(handle_s2c_corpse_transport(&b_req_f32, |x, y| [x, y]).is_err());

        // Non-finite float payloads must be rejected cleanly.
        let bad_launch = CorpseTransportMessage::CorpseLaunch {
            corpse_id: 1,
            origin_x: f32::NAN,
            origin_y: 0.0,
            skill_id: 74,
        }
        .encode();
        assert!(CorpseTransportMessage::decode(&bad_launch).is_err());

        let bad_land = CorpseTransportMessage::CorpseLand {
            corpse_id: 1,
            target_x: f32::INFINITY,
            target_y: 0.0,
        }
        .encode();
        assert!(CorpseTransportMessage::decode(&bad_land).is_err());

        // Dispatch CorpseGrab -> CorpseLaunch -> CorpseLand through the live plugin!
        let _guard = GLOBAL_RAGDOLL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &b_grab).unwrap());
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &b_launch).unwrap());
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &b_land).unwrap());
        manager.disable_mod(MOD_ID).unwrap();
    }
}
