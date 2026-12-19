//! Bundled Tier 2 WebAssembly client showcase mod: **Ragdoll & World Physics** (`ragdoll-physics`).
//!
//! Inspired by **4Spartah**'s original **D2R Ragdoll Physics Mod**
//! (<https://www.nexusmods.com/diablo2resurrected/mods/1402>). Full concept credit goes to
//! 4Spartah for the original mod.
//!
//! Runs the compiled Rust WebAssembly module (`mods/ragdoll-physics/client.wasm`) via `d2-mod`'s
//! `wasmi` host and canonical little-endian binary Physics Host ABI (`crate::mods::wasm_host`,
//! zero JSON on hot paths):
//! - Toggles cleanly on/off from the in-game **Mods** panel (`mods-state.json`) or via
//!   `D2R_RAGDOLL_PHYSICS` (`1`/`true`/`yes`, `0`/`false`/`no`, or an intensity scale like `1.5`).
//! - Zero overhead when disabled (`d2r_render::ragdoll::is_enabled()` is a single relaxed atomic
//!   check and zero hooks are registered until enabled).
//! - Moves all skill blast rules, action-frame & Leap touchdown scheduling, Hurricane/Tornado/
//!   Whirlwind vortex tracking, exclusive grab locking, and `0xEC` binary channel handling into
//!   `mods/ragdoll-physics/client.wasm`, while keeping the low-level GR2 rigid-core FK bone solver
//!   in native `d2r-render-actor` for full GPU skinning speed.

use d2_mod::{
    ModContext, ModManifest, ModPlugin, ModResult, OpcodeMask, PacketDirection, PacketVerdict,
    PluginMetadata, WasmLimits, WasmPlugin,
};

use crate::mods::wasm_host::{self, CFG_BIT_INTENSITY_ALL};

/// Stable mod identifier for Ragdoll & World Physics.
pub const MOD_ID: &str = "ragdoll-physics";
/// Environment variable overriding enable state or intensity (`0`/`1`/`true`/`false`/float).
pub const ENV_VAR: &str = "D2R_RAGDOLL_PHYSICS";
/// Custom inter-mod binary hook ID for emitting radial or directional impulses.
pub const HOOK_IMPULSE: &str = "mod:physics.impulse";
/// Custom inter-mod binary hook ID for spawning or updating a vortex field.
pub const HOOK_VORTEX: &str = "mod:physics.vortex";
/// Custom inter-mod binary hook ID for live-patching presentation physics tuning parameters.
pub const HOOK_CONFIG: &str = "mod:physics.config";
/// Custom inter-mod binary hook ID for authoritative server corpse landing updates.
pub const HOOK_CORPSE_LANDING: &str = "mod:physics.corpse_landing";

/// Embedded default manifest matching `mods/ragdoll-physics/mod.toml`.
pub const BUNDLED_MANIFEST_TOML: &str = include_str!("../../mods/ragdoll-physics/mod.toml");

/// Embedded compiled WebAssembly binary (`mods/ragdoll-physics/client.wasm`).
pub const BUNDLED_WASM_BYTES: &[u8] = include_bytes!("../../mods/ragdoll-physics/client.wasm");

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

/// Returns `true` when the `ragdoll-physics` Wasm plugin is currently enabled and active.
#[inline]
pub fn is_active() -> bool {
    wasm_host::is_active()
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
    pub corpse_releases_applied: u64,
}

/// Returns a snapshot of live Wasm physics host metrics.
pub fn metrics() -> PluginMetrics {
    let m = wasm_host::metrics();
    PluginMetrics {
        active: m.active,
        frame_ticks: m.frame_ticks,
        world_resets: m.world_resets,
        impulses_dispatched: m.impulses_dispatched,
        vortices_dispatched: m.vortices_dispatched,
        corpse_grabs_applied: m.corpse_grabs_applied,
        corpse_launches_applied: m.corpse_launches_applied,
        corpse_landings_applied: m.corpse_landings_applied,
        corpse_releases_applied: m.corpse_releases_applied,
    }
}

/// Returns `true` while a ragdoll corpse is airborne or swirled in flight so hover/pick ignores it.
#[inline]
pub fn is_corpse_airborne(unit_id: u64) -> bool {
    if !is_active() {
        return false;
    }
    wasm_host::backend::is_corpse_airborne(unit_id)
}

/// Marks a ragdoll corpse airborne from an authoritative S2C `0xEC` sub-opcode `0x01` notice.
pub fn mark_corpse_airborne(unit_id: u64, impulse_kind: u8, flight_ticks: u16) -> bool {
    if !is_active() {
        return false;
    }
    wasm_host::backend::mark_corpse_airborne(unit_id, impulse_kind, flight_ticks)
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
    wasm_host::backend::apply_server_corpse_grab(corpse_id, caster_id, skill_id, missile_id)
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
    wasm_host::backend::apply_server_corpse_launch(corpse_id, origin_x, origin_y, skill_id)
}

/// Smoothly converges an airborne/swirling ragdoll corpse onto the server's authoritative landing
/// ground coordinates `(world_x, world_y)` and marks it grounded and targetable.
pub fn apply_server_corpse_landing(unit_id: u64, world_x: f32, world_y: f32) -> bool {
    if !is_active() {
        return false;
    }
    wasm_host::backend::apply_server_corpse_landing(unit_id, world_x, world_y)
}

/// Releases exclusive grab ownership on a ragdoll corpse (`0xEC` sub-opcode `0x04` `GrabRelease`).
pub fn release_server_corpse_grab(corpse_id: u64) -> bool {
    if !is_active() {
        return false;
    }
    wasm_host::backend::release_corpse_grab(corpse_id)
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
/// Sub-opcode `0x04` (5-byte or 9-byte S2C form): S2C `GrabRelease` broadcast.
pub const SUBOP_GRAB_RELEASE: u8 = 0x04;
/// Sub-opcode `0x04` (15-byte C2S form): C2S bounded float-coordinate `RequestCorpseTransport`.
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
    /// `0x04` S2C (5 bytes when `caster_id == None`, 9 bytes when `Some(caster_id)`):
    /// `[0x04][corpse_id: u32 LE]([caster_id: u32 LE])`
    GrabRelease {
        corpse_id: u32,
        caster_id: Option<u32>,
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
            Self::GrabRelease {
                corpse_id,
                caster_id,
            } => {
                let mut out = Vec::with_capacity(if caster_id.is_some() { 9 } else { 5 });
                out.push(SUBOP_GRAB_RELEASE);
                out.extend_from_slice(&corpse_id.to_le_bytes());
                if let Some(cid) = caster_id {
                    out.extend_from_slice(&cid.to_le_bytes());
                }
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
            (SUBOP_GRAB_RELEASE, 5) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                Ok(Self::GrabRelease {
                    corpse_id,
                    caster_id: None,
                })
            }
            (SUBOP_GRAB_RELEASE, 9) => {
                let corpse_id = u32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let caster_id = u32::from_le_bytes(bytes[5..9].try_into().unwrap());
                Ok(Self::GrabRelease {
                    corpse_id,
                    caster_id: Some(caster_id),
                })
            }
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
                "sub-opcode 0x04 expects 5/9 bytes (GrabRelease) or 15 bytes (CorpseTransportRequest), got {len}"
            )),
            (other, _) => Err(format!("unknown ragdoll corpse transport sub-opcode 0x{other:02x}")),
        }
    }
}

/// Decodes an incoming S2C `0xEC` `ragdoll-physics` payload and applies it to the active physics
/// backend (retained for direct unit tests; live sessions route `0xEC` through `client.wasm`).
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
        CorpseTransportMessage::GrabRelease { corpse_id, .. } => {
            let _ = release_server_corpse_grab(u64::from(corpse_id));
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
    let manifest = bundled_disk_manifest().ok()?;
    Some(BundledModDisplayMeta {
        author: "Idea by 4Spartah".to_owned(),
        description: manifest.description,
        source_label: "Bundled (mods/ragdoll-physics/client.wasm)".to_owned(),
        layer_summary: "wasm:client.wasm".to_owned(),
    })
}

/// Parses the raw on-disk `mods/ragdoll-physics/mod.toml` manifest verbatim (including
/// `wasm_module = "client.wasm"`, `side = "client"`, `client_only = true`).
pub fn bundled_disk_manifest() -> ModResult<ModManifest> {
    ModManifest::parse_toml(BUNDLED_MANIFEST_TOML)
}

/// Parses the embedded manifest for in-memory registration (without an on-disk mod directory),
/// clearing `wasm_module` so `ModManager::register_manifest(manifest, None)` binds to the
/// embedded [`RagdollPhysicsPlugin`] Wasm host wrapper instead of reading `client.wasm` from CWD.
pub fn bundled_manifest() -> ModResult<ModManifest> {
    let mut manifest = bundled_disk_manifest()?;
    manifest.wasm_module = None;
    Ok(manifest)
}

/// Extracts an optional top-level `client_plugin = "..."` key from raw `mod.toml` text.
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

/// Constructs a standalone [`WasmPlugin`] backed by the embedded `mods/ragdoll-physics/client.wasm`.
pub fn bundled_wasm_plugin(limits: WasmLimits) -> WasmPlugin {
    let meta = bundled_disk_manifest()
        .map(|m| m.to_metadata())
        .unwrap_or_else(|_| {
            let mut m = PluginMetadata::new(MOD_ID, "Ragdoll & World Physics", "0.1.0");
            m.load_order = 50;
            m
        });
    WasmPlugin::from_bytes(meta, BUNDLED_WASM_BYTES.to_vec(), limits)
}

/// Thin Wasm host adapter executing the embedded `mods/ragdoll-physics/client.wasm` inside
/// `wasmi` (`d2_mod::WasmPlugin`) and managing the `"mod:physics.cmd"` binary host service
/// lifecycle so unmodded runs keep `hooks.has_any_hooks() == false`.
pub struct RagdollPhysicsPlugin {
    intensity: f32,
    wasm: WasmPlugin,
}

impl Default for RagdollPhysicsPlugin {
    fn default() -> Self {
        let intensity = match env_override() {
            EnvOverride::ForceEnabled { intensity } => intensity,
            _ => 1.0,
        };
        Self::with_intensity(intensity)
    }
}

impl RagdollPhysicsPlugin {
    /// Creates a bundled Wasm plugin instance with an explicit default intensity multiplier.
    pub fn with_intensity(intensity: f32) -> Self {
        Self::with_intensity_and_limits(intensity, WasmLimits::default())
    }

    /// Creates a bundled Wasm plugin instance with custom intensity and `wasmi` limits.
    pub fn with_intensity_and_limits(intensity: f32, limits: WasmLimits) -> Self {
        Self {
            intensity: intensity.clamp(0.1, 3.0),
            wasm: bundled_wasm_plugin(limits),
        }
    }
}

impl ModPlugin for RagdollPhysicsPlugin {
    fn metadata(&self) -> PluginMetadata {
        self.wasm.metadata()
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        wasm_host::register_host_services(ctx.hooks());
        if let Err(err) = self.wasm.on_enable(ctx) {
            wasm_host::deregister_host_services(ctx.hooks());
            return Err(err);
        }
        if (self.intensity - 1.0).abs() > 1e-4 {
            let patch = wasm_host::encode_config_patch_event(CFG_BIT_INTENSITY_ALL, &[self.intensity]);
            let _ = wasm_host::dispatch_events_and_apply(ctx.hooks(), patch);
        }
        Ok(())
    }

    fn on_disable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let res = self.wasm.on_disable(ctx);
        wasm_host::deregister_host_services(ctx.hooks());
        res
    }

    fn on_net_message(
        &mut self,
        ctx: &mut ModContext,
        sender_id: u32,
        channel_id: u16,
        payload: &[u8],
    ) -> ModResult<()> {
        self.wasm.on_net_message(ctx, sender_id, channel_id, payload)
    }

    fn subscribed_c2s_opcodes(&self) -> OpcodeMask {
        self.wasm.subscribed_c2s_opcodes()
    }

    fn subscribed_s2c_opcodes(&self) -> OpcodeMask {
        self.wasm.subscribed_s2c_opcodes()
    }

    fn on_packet(
        &mut self,
        ctx: &mut ModContext,
        dir: PacketDirection,
        peer_id: u32,
        opcode: u8,
        packet_bin: &mut Vec<u8>,
    ) -> ModResult<PacketVerdict> {
        self.wasm.on_packet(ctx, dir, peer_id, opcode, packet_bin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::wasm_host::{
        self, CMD_CORPSE_GRAB, PhysicsCommand, dispatch_events_collect, encode_frame_tick_event,
        encode_leap_landing_event, encode_mod_config_bin, encode_mod_corpse_landing_bin,
        encode_mod_impulse_bin, encode_mod_vortex_bin, encode_skill_cast_event,
        encode_unit_hit_event,
    };
    use d2_mod::{HookRegistry, ModManager};
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn bundled_manifest_and_wasm_module_are_valid_and_server_compatible() {
        assert!(
            BUNDLED_WASM_BYTES.starts_with(b"\0asm"),
            "mods/ragdoll-physics/client.wasm must be a valid WebAssembly binary"
        );
        let disk_manifest = bundled_disk_manifest().expect("bundled mod.toml parses");
        assert_eq!(disk_manifest.id, MOD_ID);
        assert_eq!(disk_manifest.version, "0.1.0");
        assert!(
            !disk_manifest
                .description
                .to_ascii_lowercase()
                .contains(concat!("clean", "-room")),
            "description must not contain forbidden phrasing: {}",
            disk_manifest.description
        );
        assert!(
            !BUNDLED_MANIFEST_TOML
                .to_ascii_lowercase()
                .contains(concat!("clean", "-room")),
            "mod.toml must not contain forbidden phrasing"
        );
        assert!(BUNDLED_MANIFEST_TOML.contains("author = \"Idea by 4Spartah\""));
        assert!(disk_manifest.description.contains("4Spartah"));
        assert!(
            disk_manifest
                .description
                .contains("https://www.nexusmods.com/diablo2resurrected/mods/1402")
        );
        assert!(!disk_manifest.enabled, "mod defaults to off for zero-overhead unmodded runs");
        assert!(disk_manifest.is_client_only());
        assert!(!disk_manifest.has_server_content());
        assert_eq!(disk_manifest.wasm_module.as_deref(), Some("client.wasm"));
        assert!(disk_manifest.builtin_plugin.is_none());

        let meta = bundled_display_meta(MOD_ID).expect("display meta");
        assert_eq!(meta.author, "Idea by 4Spartah");
        assert_eq!(meta.layer_summary, "wasm:client.wasm");

        let plugin_meta = RagdollPhysicsPlugin::default().metadata();
        assert_eq!(plugin_meta.description, disk_manifest.description);

        // Simulate `d2-server --mods-dir`: server_mode=true cleanly skips client-only Wasm mod.
        let tmp = std::env::temp_dir().join(format!(
            "d2r_server_compat_ragdoll_wasm_{}",
            std::process::id()
        ));
        let mod_dir = tmp.join("ragdoll-physics");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("mod.toml"),
            BUNDLED_MANIFEST_TOML.replace("enabled = false", "enabled = true"),
        )
        .unwrap();
        std::fs::write(mod_dir.join("client.wasm"), BUNDLED_WASM_BYTES).unwrap();

        let server_hooks = Arc::new(HookRegistry::new());
        let mut server_mgr = ModManager::new(Arc::clone(&server_hooks));
        server_mgr.set_server_mode(true);
        let discovered = server_mgr
            .discover_dir(&tmp)
            .expect("d2-server discover_dir skips client-only wasm mod");
        assert!(discovered.is_empty());
        assert!(!server_hooks.has_any_hooks());

        // Client-mode discover_dir loads the real on-disk `client.wasm` directly!
        let client_hooks = Arc::new(HookRegistry::new());
        let client_sink = wasm_host::register_isolated_host_services(&client_hooks);
        let mut client_mgr = ModManager::new(Arc::clone(&client_hooks));
        let client_disc = client_mgr
            .discover_dir(&tmp)
            .expect("client discover_dir loads mods/ragdoll-physics/client.wasm");
        assert_eq!(client_disc.len(), 1);
        client_mgr
            .enable_mod(MOD_ID)
            .expect("enable on-disk client.wasm");
        assert!(client_sink.lock().unwrap().enabled);
        assert!(client_hooks.has_hooks(wasm_host::HOOK_PHYSICS_EVENTS));
        client_mgr
            .disable_mod(MOD_ID)
            .expect("disable on-disk client.wasm");
        wasm_host::deregister_host_services(&client_hooks);
        assert!(!client_sink.lock().unwrap().enabled);
        assert!(!client_hooks.has_any_hooks());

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

    #[test]
    fn wasm_plugin_toggle_on_off_cleanly_resets_and_dispatches_binary_intermod_hooks() {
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

        // Toggle ON: initializes client.wasm inside wasmi and registers binary hooks.
        let sink = wasm_host::register_isolated_host_services(&hooks);
        manager.enable_mod(MOD_ID).expect("enable ragdoll-physics wasm");
        assert!(sink.lock().unwrap().enabled);
        assert!(hooks.has_hooks(wasm_host::HOOK_PHYSICS_EVENTS));
        assert!(hooks.has_hooks(HOOK_IMPULSE));
        assert!(hooks.has_hooks(HOOK_VORTEX));
        assert!(hooks.has_hooks(HOOK_CONFIG));
        assert!(hooks.has_hooks(HOOK_CORPSE_LANDING));

        let mut imp = encode_mod_impulse_bin([12.0, 0.0, 8.0], None, 9.0, 20.0, 10.0, 9.0, 0.0);
        let r1 = hooks.dispatch_serialized(HOOK_IMPULSE, &mut imp);
        assert!(r1.errors.is_empty(), "impulse hook errors: {:?}", r1.errors);
        assert_eq!(r1.invoked, 1);

        let mut vort = encode_mod_vortex_bin(
            0,
            [10.0, 0.0, 10.0],
            [0.0, 0.0, 0.0],
            7.5,
            36.0,
            12.0,
            18.0,
            1.5,
            0,
            250,
            0,
            0,
        );
        let r2 = hooks.dispatch_serialized(HOOK_VORTEX, &mut vort);
        assert!(r2.errors.is_empty(), "vortex hook errors: {:?}", r2.errors);
        assert_eq!(r2.invoked, 1);

        let mut cfg_bin = encode_mod_config_bin(wasm_host::CFG_BIT_IMPULSE_SCALE, &[1.6]);
        let r3 = hooks.dispatch_serialized(HOOK_CONFIG, &mut cfg_bin);
        assert!(r3.errors.is_empty(), "config hook errors: {:?}", r3.errors);

        let mut land_bin = encode_mod_corpse_landing_bin(42, 18.0, 11.5);
        let r4 = hooks.dispatch_serialized(HOOK_CORPSE_LANDING, &mut land_bin);
        assert!(r4.errors.is_empty(), "landing hook errors: {:?}", r4.errors);

        {
            let st = sink.lock().unwrap();
            assert_eq!(st.impulses, 1);
            assert_eq!(st.vortices, 1);
            assert_eq!(st.landings, 1);
        }

        // Toggle OFF: shuts down client.wasm and deregisters every hook immediately.
        let removed = manager.disable_mod(MOD_ID).expect("disable ragdoll-physics wasm");
        assert!(removed >= 7);
        assert!(!sink.lock().unwrap().enabled);
        assert!(!hooks.has_any_hooks());
    }

    #[test]
    fn corpse_transport_0xec_subopcodes_round_trip_including_grab_release() {
        let airborne = CorpseTransportMessage::CorpseAirborne {
            unit_id: 0x1122_3344,
            impulse_kind: CorpseImpulseKind::Tornado,
            flight_ticks: 18,
        };
        let b1 = airborne.encode();
        assert_eq!(b1.len(), 8);
        assert_eq!(CorpseTransportMessage::decode(&b1).unwrap(), airborne);

        let grab = CorpseTransportMessage::CorpseGrab {
            corpse_id: 0x0102_0304,
            caster_id: 0x0506_0708,
            skill_id: 245,
            missile_id: 0x090A_0B0C,
        };
        let b_grab = grab.encode();
        assert_eq!(b_grab.len(), 15);
        assert_eq!(CorpseTransportMessage::decode(&b_grab).unwrap(), grab);

        let landed = CorpseTransportMessage::CorpseLanded {
            unit_id: 0x5566_7788,
            x: 5120,
            y: -4096,
        };
        let b2 = landed.encode();
        assert_eq!(b2.len(), 13);
        assert_eq!(CorpseTransportMessage::decode(&b2).unwrap(), landed);

        let launch = CorpseTransportMessage::CorpseLaunch {
            corpse_id: 42,
            origin_x: 5267.5,
            origin_y: 5732.25,
            skill_id: 74,
        };
        let b_launch = launch.encode();
        assert_eq!(b_launch.len(), 15);
        assert_eq!(CorpseTransportMessage::decode(&b_launch).unwrap(), launch);

        let land = CorpseTransportMessage::CorpseLand {
            corpse_id: 42,
            target_x: 5274.5,
            target_y: 5740.75,
        };
        let b_land = land.encode();
        assert_eq!(b_land.len(), 13);
        assert_eq!(CorpseTransportMessage::decode(&b_land).unwrap(), land);

        let rel_short = CorpseTransportMessage::GrabRelease {
            corpse_id: 42,
            caster_id: None,
        };
        let b_rel_short = rel_short.encode();
        assert_eq!(b_rel_short.len(), 5);
        assert_eq!(b_rel_short[0], SUBOP_GRAB_RELEASE);
        assert_eq!(CorpseTransportMessage::decode(&b_rel_short).unwrap(), rel_short);

        let rel_scoped = CorpseTransportMessage::GrabRelease {
            corpse_id: 42,
            caster_id: Some(77),
        };
        let b_rel_scoped = rel_scoped.encode();
        assert_eq!(b_rel_scoped.len(), 9);
        assert_eq!(CorpseTransportMessage::decode(&b_rel_scoped).unwrap(), rel_scoped);

        let req = CorpseTransportMessage::RequestCorpseTransport {
            unit_id: 42,
            target_x: 5140,
            target_y: 4110,
            flight_ticks: 15,
        };
        let b3 = req.encode();
        assert_eq!(b3.len(), 15);
        assert_eq!(CorpseTransportMessage::decode(&b3).unwrap(), req);

        let req_f32 = CorpseTransportMessage::CorpseTransportRequest {
            corpse_id: 42,
            target_x: 5274.5,
            target_y: 5740.75,
            flight_ticks: 16,
        };
        let b_req_f32 = req_f32.encode();
        assert_eq!(b_req_f32.len(), 15);
        assert_eq!(CorpseTransportMessage::decode(&b_req_f32).unwrap(), req_f32);

        // Malformed lengths, non-finite floats, unknown sub-opcode, and C2S-on-S2C rejection.
        assert!(CorpseTransportMessage::decode(&[]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x01, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x02, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x03, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x04, 0, 0]).is_err());
        assert!(CorpseTransportMessage::decode(&[0x99, 0, 0]).is_err());
        assert!(handle_s2c_corpse_transport(&b3, |x, y| [x, y]).is_err());
        assert!(handle_s2c_corpse_transport(&b_req_f32, |x, y| [x, y]).is_err());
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
    }

    #[test]
    fn wasm_exclusive_grab_lock_release_launch_and_landing_retention_via_0xec() {
        let hooks = Arc::new(HookRegistry::new());
        let sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        // 1. Caster 10 grabs corpse 500 with Hurricane (250).
        let grab_a = CorpseTransportMessage::CorpseGrab {
            corpse_id: 500,
            caster_id: 10,
            skill_id: 250,
            missile_id: 0,
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &grab_a).unwrap());
        assert_eq!(sink.lock().unwrap().grabs, 1);

        // 2. Competing Caster 20 tries to steal corpse 500 with Tornado (245, missile 99):
        //    Wasm enforces exclusive grab ownership and ignores the steal!
        let grab_steal = CorpseTransportMessage::CorpseGrab {
            corpse_id: 500,
            caster_id: 20,
            skill_id: 245,
            missile_id: 99,
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &grab_steal).unwrap());
        assert_eq!(
            sink.lock().unwrap().grabs,
            1,
            "competing grab must not override exclusive grab owner inside Wasm"
        );

        // 3. Wrong caster scoped GrabRelease (caster 20) is ignored.
        let wrong_release = CorpseTransportMessage::GrabRelease {
            corpse_id: 500,
            caster_id: Some(20),
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &wrong_release).unwrap());
        assert_eq!(sink.lock().unwrap().releases, 0);

        // 4. Owning caster (caster 10) GrabRelease succeeds and frees the lock.
        let right_release = CorpseTransportMessage::GrabRelease {
            corpse_id: 500,
            caster_id: Some(10),
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &right_release).unwrap());
        assert_eq!(sink.lock().unwrap().releases, 1);

        // 5. Now Caster 20's Tornado CAN grab corpse 500 cleanly!
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &grab_steal).unwrap());
        assert_eq!(sink.lock().unwrap().grabs, 2);

        // 6. CorpseLaunch (Corpse Explosion 74) releases grab & fires launch with Wasm skill stats.
        let launch = CorpseTransportMessage::CorpseLaunch {
            corpse_id: 500,
            origin_x: 5267.5,
            origin_y: 5732.25,
            skill_id: 74,
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &launch).unwrap());
        assert_eq!(sink.lock().unwrap().launches, 1);

        // 7. CorpseLand settles corpse 500 at authoritative coordinates.
        let land = CorpseTransportMessage::CorpseLand {
            corpse_id: 500,
            target_x: 5274.5,
            target_y: 5740.75,
        }
        .encode();
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &land).unwrap());
        assert_eq!(sink.lock().unwrap().landings, 1);

        // 8. Malformed 0xEC payload logs warning and never traps or aborts the session loop.
        assert!(manager.dispatch_net_message(MOD_ID, 0, 5, &[0xFF, 0x01]).unwrap());

        manager.disable_mod(MOD_ID).unwrap();
        assert_eq!(CMD_CORPSE_GRAB, 0x0A);
    }

    #[test]
    fn wasm_corpse_explosion_delay_directional_blast_leap_and_vortex_tracking() {
        let hooks = Arc::new(HookRegistry::new());
        let _sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        // 1. Corpse Explosion (74): waits 0.32 s action frame, then emits radial blast at target.
        let ce_cast =
            encode_skill_cast_event(74, Some(1), 0, [10.0, 0.0, 10.0], [16.0, 0.0, 14.0], None, false);
        let (cmds0, rep0) = dispatch_events_collect(&hooks, ce_cast).unwrap();
        assert!(rep0.errors.is_empty());
        assert!(
            cmds0.is_empty(),
            "Corpse Explosion must wait 0.32 s action frame before detonating"
        );

        let mut detonated = None;
        for step in 0..22 {
            let tick = encode_frame_tick_event(1.0 / 60.0, None, None, &[], &[], &[], &[]);
            let (cmds, rep) = dispatch_events_collect(&hooks, tick).unwrap();
            assert!(rep.errors.is_empty());
            for c in cmds {
                if let PhysicsCommand::PushImpulse {
                    origin,
                    direction,
                    radius,
                    strength,
                    upward_lift,
                    ..
                } = c
                {
                    detonated = Some((step, origin, direction, radius, strength, upward_lift));
                }
            }
        }
        let (fire_step, origin, dir, radius, strength, lift) =
            detonated.expect("Corpse Explosion must detonate after 0.32 s");
        assert!(
            (18..=20).contains(&fire_step),
            "expected CE detonation around frame 19 (~0.32 s), got frame {fire_step}"
        );
        assert_eq!(origin, [16.0, 0.0, 14.0]);
        assert!(dir.is_none());
        assert!((radius - 18.0).abs() < 1e-4);
        assert!((strength - 38.0).abs() < 1e-4);
        assert!((lift - 20.0).abs() < 1e-4);

        // 2. Directional blast (Shock Wave 243): emits normalized XZ direction vector immediately.
        let sw_cast =
            encode_skill_cast_event(243, Some(2), 0, [0.0, 0.0, 0.0], [3.0, 0.0, 4.0], None, false);
        let (sw_cmds, sw_rep) = dispatch_events_collect(&hooks, sw_cast).unwrap();
        assert!(sw_rep.errors.is_empty());
        assert_eq!(sw_cmds.len(), 1);
        match &sw_cmds[0] {
            PhysicsCommand::PushImpulse {
                direction: Some(d),
                radius,
                strength,
                ..
            } => {
                assert!((d[0] - 0.6).abs() < 1e-3 && (d[2] - 0.8).abs() < 1e-3);
                assert!((*radius - 9.0).abs() < 1e-4);
                assert!((*strength - 19.0).abs() < 1e-4);
            }
            other => panic!("expected directional PushImpulse, got {other:?}"),
        }

        // 3. Leap Attack (143): scheduled fallback is cancelled when exact touchdown fires (no double-fire).
        let leap_cast = encode_skill_cast_event(
            143,
            Some(7),
            0,
            [0.0, 0.0, 0.0],
            [12.0, 0.0, 0.0],
            None,
            true,
        );
        let (l0, _) = dispatch_events_collect(&hooks, leap_cast).unwrap();
        assert!(l0.is_empty());
        let land_ev = encode_leap_landing_event(143, Some(7), [12.0, 0.0, 0.0]);
        let (l_cmds, _) = dispatch_events_collect(&hooks, land_ev).unwrap();
        assert_eq!(l_cmds.len(), 1);
        assert!(matches!(l_cmds[0], PhysicsCommand::PushImpulse { origin, .. } if origin == [12.0, 0.0, 0.0]));
        // Advance 2 seconds: cancelled fallback must NEVER fire a second impulse.
        for _ in 0..120 {
            let tick = encode_frame_tick_event(1.0 / 60.0, None, None, &[], &[], &[], &[]);
            let (cmds, _) = dispatch_events_collect(&hooks, tick).unwrap();
            assert!(
                !cmds.iter().any(|c| matches!(c, PhysicsCommand::PushImpulse { .. })),
                "Leap Attack fallback must not double-fire after exact landing"
            );
        }

        // 4. Hurricane (250) sustained vortex + Tornado (245) moving missile vortex tracking & retirement.
        let tick_a = encode_frame_tick_event(
            1.0 / 60.0,
            Some([10.0, 0.0, 10.0]),
            Some([100.0, 200.0]),
            &[(1, [10.0, 0.0, 10.0])],
            &[(1, 250, [10.0, 0.0, 10.0])],
            &[(5001, 1, 245, [12.0, 0.0, 10.0])],
            &[],
        );
        let (va_cmds, va_rep) = dispatch_events_collect(&hooks, tick_a).unwrap();
        assert!(va_rep.errors.is_empty());
        let hurricane_id = va_cmds
            .iter()
            .find_map(|c| match c {
                PhysicsCommand::UpsertVortex {
                    id,
                    owner_unit: Some(1),
                    skill_id: Some(250),
                    missile_id: None,
                    ..
                } => Some(*id),
                _ => None,
            })
            .expect("Hurricane UpsertVortex emitted");
        let tornado_id = va_cmds
            .iter()
            .find_map(|c| match c {
                PhysicsCommand::UpsertVortex {
                    id,
                    skill_id: Some(245),
                    missile_id: Some(_),
                    ..
                } => Some(*id),
                _ => None,
            })
            .expect("Tornado missile UpsertVortex emitted");
        assert_ne!(hurricane_id, tornado_id);

        // Next tick: Tornado moves +0.25 X in 1/60 s -> Wasm computes ~15.0 HD/s velocity!
        let tick_b = encode_frame_tick_event(
            1.0 / 60.0,
            Some([10.0, 0.0, 10.0]),
            None,
            &[(1, [10.0, 0.0, 10.0])],
            &[(1, 250, [10.0, 0.0, 10.0])],
            &[(5001, 1, 245, [12.25, 0.0, 10.0])],
            &[],
        );
        let (vb_cmds, _) = dispatch_events_collect(&hooks, tick_b).unwrap();
        let tornado_vel_x = vb_cmds
            .iter()
            .find_map(|c| match c {
                PhysicsCommand::UpsertVortex { id, velocity, .. } if *id == tornado_id => {
                    Some(velocity[0])
                }
                _ => None,
            })
            .expect("Tornado velocity update");
        assert!(
            (tornado_vel_x - 15.0).abs() < 0.25,
            "expected Tornado X velocity ~15.0 HD/s, got {tornado_vel_x}"
        );

        // Next tick: both Hurricane and Tornado end -> Wasm immediately emits RemoveVortex for both!
        let tick_c = encode_frame_tick_event(1.0 / 60.0, None, None, &[], &[], &[], &[]);
        let (vc_cmds, _) = dispatch_events_collect(&hooks, tick_c).unwrap();
        assert!(vc_cmds.contains(&PhysicsCommand::RemoveVortex { id: hurricane_id }));
        assert!(vc_cmds.contains(&PhysicsCommand::RemoveVortex { id: tornado_id }));

        manager.disable_mod(MOD_ID).unwrap();
    }

    #[cfg(feature = "world")]
    #[test]
    fn wasm_drives_native_gr2_ragdoll_recoil_vortex_scenery_and_landing_end_to_end() {
        use d2r_assets::skeleton::{Bone, Skeleton, Transform};
        use d2r_render::ragdoll::{
            ClosureTerrain, FlatTerrain, PhysicsConfig, PhysicsWorld, PropClass, build_rest_pose,
            classify_prop_path,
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

        let hooks = Arc::new(HookRegistry::new());
        let _sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        let skel = Skeleton {
            name: "wasm_client_test_humanoid".to_owned(),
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

        let mut world = PhysicsWorld::new(PhysicsConfig::default());
        let flat = FlatTerrain { floor_y: 0.0 };

        // 1. Hit-lean recoil routed through Wasm binary event -> command -> native FK solver.
        let hit_ev = encode_unit_hit_event(100, [10.0, 0.0, 10.0], 0.0, Some([7.0, 0.0, 10.0]), 1.3);
        let (hit_cmds, rep) = dispatch_events_collect(&hooks, hit_ev).unwrap();
        assert!(rep.errors.is_empty());
        wasm_host::apply_commands_to_world(&mut world, &hit_cmds);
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

        // 2. Death ragdoll launches along hit vector, respects walls, settles.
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

        // 3. Corpse Explosion (74) scheduled inside Wasm wakes settled corpse at 0.32 s;
        //    landing command converges cleanly to server coordinates.
        let settled = world.ragdoll(100).unwrap().center_of_mass();
        let ce_ev = encode_skill_cast_event(
            74,
            Some(1),
            0,
            [settled.x - 1.5, 0.0, settled.z],
            [settled.x - 1.0, 0.0, settled.z],
            None,
            false,
        );
        let (ce_cmds, _) = dispatch_events_collect(&hooks, ce_ev).unwrap();
        wasm_host::apply_commands_to_world(&mut world, &ce_cmds);
        assert!(world.ragdoll(100).unwrap().is_sleeping());
        for _ in 0..21 {
            let tick = encode_frame_tick_event(1.0 / 60.0, None, None, &[], &[], &[], &[]);
            let (cmds, _) = dispatch_events_collect(&hooks, tick).unwrap();
            wasm_host::apply_commands_to_world(&mut world, &cmds);
            world.step(1.0 / 60.0, &flat);
        }
        assert!(!world.ragdoll(100).unwrap().is_sleeping());
        assert!(world.is_corpse_airborne(100));
        // Let natural ballistic arc + ground slide complete, then verify walkable-tile snap landing.
        for _ in 0..260 {
            world.step(1.0 / 60.0, &flat);
        }
        let settled_after_ce = world.ragdoll(100).unwrap().center_of_mass();
        assert!(
            (settled_after_ce.x - settled.x).hypot(settled_after_ce.z - settled.z) >= 18.0,
            "Wasm CE blast should carry corpse >= 18 HD outward"
        );
        assert!(!world.is_corpse_airborne(100));
        let snap_x = settled_after_ce.x + 1.5;
        let snap_z = settled_after_ce.z + 1.0;
        assert!(world.apply_server_corpse_landing(100, snap_x, snap_z));
        for _ in 0..60 {
            world.step(1.0 / 60.0, &flat);
        }
        let landed = world.ragdoll(100).unwrap().center_of_mass();
        assert!((landed.x - snap_x).abs() < 0.2 && (landed.z - snap_z).abs() < 0.2);

        // 4. Reactive scenery: Wasm Fire Ball (47) scatters barrels while keeping doors static.
        assert_eq!(classify_prop_path("act1/barrel.model", false), PropClass::Scatterable);
        assert_eq!(classify_prop_path("act1/door.model", false), PropClass::Static);
        let barrel = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 20.0, 0.0, 10.0, 1.0];
        let _ = world.sample_prop_world(55, "act1/barrel.model", false, &barrel);
        let fb_ev = encode_skill_cast_event(47, Some(1), 0, [17.0, 0.0, 10.0], [19.0, 0.0, 10.0], None, false);
        let (fb_cmds, _) = dispatch_events_collect(&hooks, fb_ev).unwrap();
        wasm_host::apply_commands_to_world(&mut world, &fb_cmds);
        for _ in 0..25 {
            world.step(1.0 / 60.0, &flat);
        }
        let moved_barrel = world.sample_prop_world(55, "act1/barrel.model", false, &barrel);
        assert!(moved_barrel[12] > barrel[12] + 0.1);

        manager.disable_mod(MOD_ID).unwrap();
    }

    #[test]
    fn wasm_fuel_and_latency_benchmark_under_64_corpses_and_active_vortices() {
        // Stress fixture: 64 active grabbed corpses + 4 active vortices (Hurricane, Whirlwind,
        // 2 moving Tornadoes) + 4 casters + 2 peer skill casts on every tick.
        let make_stress_tick = |tick_idx: u32| -> Vec<u8> {
            let t = tick_idx as f32 * (1.0 / 60.0);
            let casters = [
                (1u32, [100.0 + t * 4.0, 0.0, 100.0]),
                (2u32, [120.0, 0.0, 100.0 + t * 5.0]),
                (3u32, [110.0 - t * 3.0, 0.0, 115.0]),
                (4u32, [95.0, 0.0, 110.0]),
            ];
            let sustained = [
                (1u32, 250u32, [100.0 + t * 4.0, 0.0, 100.0]),
                (2u32, 151u32, [120.0, 0.0, 100.0 + t * 5.0]),
            ];
            let missiles = [
                (9001u64, 1u32, 245u32, [104.0 + t * 14.0, 0.0, 102.0]),
                (9002u64, 3u32, 245u32, [112.0, 0.0, 116.0 - t * 14.0]),
            ];
            let peer_casts = [
                (3u32, tick_idx + 1, 47u32, [110.0, 0.0, 115.0], [116.0, 0.0, 118.0]),
                (4u32, tick_idx + 1, 74u32, [95.0, 0.0, 110.0], [99.0, 0.0, 112.0]),
            ];
            encode_frame_tick_event(
                1.0 / 60.0,
                Some([100.0 + t * 4.0, 0.0, 100.0]),
                Some([500.0, 600.0]),
                &casters,
                &sustained,
                &missiles,
                &peer_casts,
            )
        };

        // 1. Binary search exact `wasmi` fuel consumed per stress call with 64 grabbed corpses.
        let stress_fuel = {
            let mut lo = 1u64;
            let mut hi = 500_000u64;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let probe_hooks = Arc::new(HookRegistry::new());
                let _probe_sink = wasm_host::register_isolated_host_services(&probe_hooks);
                let mut probe_mgr = ModManager::new(Arc::clone(&probe_hooks));
                let plugin = RagdollPhysicsPlugin::with_intensity_and_limits(
                    1.0,
                    WasmLimits {
                        fuel_per_call: mid,
                        ..WasmLimits::default()
                    },
                );
                probe_mgr.register_plugin(Box::new(plugin)).unwrap();
                probe_mgr.enable_mod(MOD_ID).unwrap();

                // Populate 64 exclusive grabbed corpses via 0xEC CorpseGrab.
                let mut ok = true;
                for cid in 0..64u32 {
                    let grab = CorpseTransportMessage::CorpseGrab {
                        corpse_id: 1000 + cid,
                        caster_id: (cid % 4) + 1,
                        skill_id: if cid % 2 == 0 { 250 } else { 245 },
                        missile_id: if cid % 2 == 0 { 0 } else { 9001 + (cid % 2) },
                    }
                    .encode();
                    if probe_mgr.dispatch_net_message(MOD_ID, 0, 5, &grab).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    for t in 0..2 {
                        let batch = make_stress_tick(t);
                        let (cmds, rep) = dispatch_events_collect(&probe_hooks, batch).unwrap();
                        if !rep.errors.is_empty() || cmds.is_empty() {
                            ok = false;
                            break;
                        }
                    }
                }
                probe_mgr.disable_mod(MOD_ID).unwrap();
                if ok {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            lo
        };

        // 2. Measure wall-clock latency across 200 consecutive stress ticks with 64 grabbed corpses.
        let hooks = Arc::new(HookRegistry::new());
        let _sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();
        for cid in 0..64u32 {
            let grab = CorpseTransportMessage::CorpseGrab {
                corpse_id: 1000 + cid,
                caster_id: (cid % 4) + 1,
                skill_id: if cid % 2 == 0 { 250 } else { 245 },
                missile_id: if cid % 2 == 0 { 0 } else { 9001 + (cid % 2) },
            }
            .encode();
            manager.dispatch_net_message(MOD_ID, 0, 5, &grab).unwrap();
        }
        let ticks = 200u32;
        let t0 = Instant::now();
        let mut total_cmds = 0usize;
        for i in 0..ticks {
            let batch = make_stress_tick(i);
            let (cmds, rep) = dispatch_events_collect(&hooks, batch).unwrap();
            assert!(
                rep.errors.is_empty(),
                "zero fuel exhaustion / errors on stress tick {i}: {:?}",
                rep.errors
            );
            total_cmds += cmds.len();
        }
        let elapsed_us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        let us_per_tick = elapsed_us / f64::from(ticks);
        manager.disable_mod(MOD_ID).unwrap();

        assert!(total_cmds >= ticks as usize * 8);
        eprintln!(
            "ragdoll-physics wasm binary ABI benchmark (wasm={} bytes, 64 corpses + 4 vortices): fuel_per_tick={} (budget=5_000_000), latency={:.1} us/tick",
            BUNDLED_WASM_BYTES.len(),
            stress_fuel,
            us_per_tick
        );
        assert!(
            stress_fuel < 200_000,
            "binary ABI stress tick fuel must stay well under 200k (4% of 5M budget), got {stress_fuel}"
        );
    }

    #[test]
    fn wasm_emits_c2s_0x04_request_corpse_transport_when_corpses_settle_after_ce_or_vortex_release() {
        use crate::play::mod_net::ModNetSessionGuard;
        use d2_mod::ModChannelMap;

        let hooks = Arc::new(HookRegistry::new());
        let _sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        let mut channels = ModChannelMap::new();
        channels.insert_exact(9, MOD_ID).unwrap();
        let (_guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        // Dispatch EVT_CORPSES_SETTLED with two resting corpses in act-subtile coordinates.
        let ev = wasm_host::encode_corpses_settled_event(&[
            (401, 5274.5, 5740.25),
            (702, 5312.75, 5698.5),
        ]);
        let (_cmds, rep) = dispatch_events_collect(&hooks, ev).unwrap();
        assert!(rep.errors.is_empty(), "settled event dispatch errors: {:?}", rep.errors);

        let outbound = sender.drain_outbound();
        assert_eq!(outbound.len(), 2, "must emit one C2S 0x04 0xEC frame per settled corpse");
        assert_eq!(outbound[0].channel_id, 9);
        assert_eq!(outbound[0].payload.len(), 15);
        assert_eq!(
            CorpseTransportMessage::decode(&outbound[0].payload).unwrap(),
            CorpseTransportMessage::CorpseTransportRequest {
                corpse_id: 401,
                target_x: 5274.5,
                target_y: 5740.25,
                flight_ticks: 0,
            }
        );
        assert_eq!(outbound[1].channel_id, 9);
        assert_eq!(outbound[1].payload.len(), 15);
        assert_eq!(
            CorpseTransportMessage::decode(&outbound[1].payload).unwrap(),
            CorpseTransportMessage::CorpseTransportRequest {
                corpse_id: 702,
                target_x: 5312.75,
                target_y: 5698.5,
                flight_ticks: 0,
            }
        );

        manager.disable_mod(MOD_ID).unwrap();
    }

    #[test]
    fn concurrent_physics_events_and_net_messages_serialized_produce_zero_reentrant_wasm_errors() {
        use crate::play::mod_net::ModNetSessionGuard;
        use d2_mod::ModChannelMap;
        use std::sync::{Barrier, Mutex};

        let hooks = Arc::new(HookRegistry::new());
        let _sink = wasm_host::register_isolated_host_services(&hooks);
        let mut manager = ModManager::new(Arc::clone(&hooks));
        let mut channels = ModChannelMap::new();
        channels.insert_exact(9, MOD_ID).unwrap();
        let (_guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        manager
            .register_plugin(Box::new(RagdollPhysicsPlugin::default()))
            .unwrap();
        manager.enable_mod(MOD_ID).unwrap();

        let shared_manager = Arc::new(Mutex::new(manager));
        let barrier = Arc::new(Barrier::new(2));

        // Thread 1 simulates the render thread invoking `physics.events` (`EVT_FRAME_TICK` and
        // `EVT_CORPSES_SETTLED`) serialized through the `ModManager` lock (`with_manager`).
        let mgr_render = Arc::clone(&shared_manager);
        let hooks_render = Arc::clone(&hooks);
        let bar_render = Arc::clone(&barrier);
        let render_thread = std::thread::spawn(move || {
            bar_render.wait();
            for i in 0..100u32 {
                let tick = encode_frame_tick_event(
                    1.0 / 60.0,
                    Some([100.0 + i as f32 * 0.1, 0.0, 100.0]),
                    Some([500.0, 600.0]),
                    &[(1, [100.0, 0.0, 100.0])],
                    &[(1, 250, [100.0, 0.0, 100.0])],
                    &[],
                    &[],
                );
                {
                    let _lock = mgr_render.lock().unwrap_or_else(|e| e.into_inner());
                    let (_cmds, rep) = dispatch_events_collect(&hooks_render, tick).unwrap();
                    assert!(
                        rep.errors.is_empty(),
                        "serialized physics.events tick {i} must have zero re-entrant wasm errors: {:?}",
                        rep.errors
                    );
                }

                let settled = wasm_host::encode_corpses_settled_event(&[(
                    2000 + i,
                    5200.0 + i as f32,
                    5700.0 + i as f32,
                )]);
                {
                    let _lock = mgr_render.lock().unwrap_or_else(|e| e.into_inner());
                    let (_cmds, rep) = dispatch_events_collect(&hooks_render, settled).unwrap();
                    assert!(
                        rep.errors.is_empty(),
                        "serialized EVT_CORPSES_SETTLED {i} must have zero re-entrant wasm errors: {:?}",
                        rep.errors
                    );
                }
            }
        });

        // Thread 2 simulates the network thread dispatching S2C `0xEC` packets (`CorpseGrab`,
        // `GrabRelease`, `CorpseLand`) under the same `ModManager` lock (`with_manager`).
        let mgr_net = Arc::clone(&shared_manager);
        let bar_net = Arc::clone(&barrier);
        let net_thread = std::thread::spawn(move || {
            bar_net.wait();
            for i in 0..100u32 {
                let grab = CorpseTransportMessage::CorpseGrab {
                    corpse_id: 2000 + i,
                    caster_id: 1,
                    skill_id: 250,
                    missile_id: 0,
                }
                .encode();
                let rel = CorpseTransportMessage::GrabRelease {
                    corpse_id: 2000 + i,
                    caster_id: Some(1),
                }
                .encode();
                let land = CorpseTransportMessage::CorpseLand {
                    corpse_id: 2000 + i,
                    target_x: 5200.0 + i as f32,
                    target_y: 5700.0 + i as f32,
                }
                .encode();
                for payload in [grab, rel, land] {
                    let mut mgr = mgr_net.lock().unwrap_or_else(|e| e.into_inner());
                    mgr.dispatch_net_message(MOD_ID, 0, 9, &payload)
                        .expect("serialized 0xEC dispatch must have zero re-entrant wasm errors");
                }
            }
        });

        render_thread.join().expect("render thread completed cleanly");
        net_thread.join().expect("net thread completed cleanly");

        let outbound = sender.drain_outbound();
        assert_eq!(
            outbound.len(),
            100,
            "all 100 settled corpse reports must produce C2S 0x04 frames with zero dropped callbacks"
        );
        for (idx, frame) in outbound.iter().enumerate() {
            assert_eq!(frame.channel_id, 9);
            let msg = CorpseTransportMessage::decode(&frame.payload).unwrap();
            assert_eq!(
                msg,
                CorpseTransportMessage::CorpseTransportRequest {
                    corpse_id: 2000 + idx as u32,
                    target_x: 5200.0 + idx as f32,
                    target_y: 5700.0 + idx as f32,
                    flight_ticks: 0,
                }
            );
        }

        let mut mgr = shared_manager.lock().unwrap_or_else(|e| e.into_inner());
        mgr.disable_mod(MOD_ID).unwrap();
    }
}
