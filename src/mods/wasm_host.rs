//! Canonical little-endian binary WebAssembly Physics Host ABI bridge (`ABI_VER = 1`).
//!
//! Zero JSON on hot paths: encodes gameplay events (`physics.events`) and decodes physics command
//! batches (`mod:physics.cmd`) between `mods/ragdoll-physics/client.wasm` and the native GR2
//! skeleton bone solver (`d2r_render::ragdoll`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(feature = "world")]
use std::sync::Weak;

use d2_mod::{HookFlow, HookRegistry, Phase, SerializedHookOutcome};

/// Canonical little-endian binary ABI version byte written at offset 0 of every physics payload.
pub const PHYSICS_BIN_ABI_VERSION: u8 = 1;

/// Inbound hook ID dispatched by the host with a binary event batch (`physics.events`).
pub const HOOK_PHYSICS_EVENTS: &str = "physics.events";

/// Outbound synchronous host service hook called by Wasm mods (`mod:physics.cmd`).
pub const SERVICE_PHYSICS_CMD: &str = "mod:physics.cmd";

const HOST_SERVICE_PLUGIN_ID: &str = "d2r-client.physics-host";

// Inbound binary event tags (`physics.events`)
pub const EVT_SCENE_RESET: u8 = 0x01;
pub const EVT_FRAME_TICK: u8 = 0x02;
pub const EVT_SKILL_CAST: u8 = 0x03;
pub const EVT_LEAP_LANDING: u8 = 0x04;
pub const EVT_UNIT_HIT: u8 = 0x05;
pub const EVT_CONFIG_PATCH: u8 = 0x06;
pub const EVT_CLEAR_SUSTAINED_VORTEX: u8 = 0x07;
pub const EVT_CORPSES_SETTLED: u8 = 0x08;

// Outbound binary command tags (`mod:physics.cmd` and `physics.events` return buffer)
pub const CMD_SET_ENABLED: u8 = 0x01;
pub const CMD_RESET_SCENE: u8 = 0x02;
pub const CMD_PUSH_IMPULSE: u8 = 0x03;
pub const CMD_UPSERT_VORTEX: u8 = 0x04;
pub const CMD_REMOVE_VORTEX: u8 = 0x05;
pub const CMD_RECORD_UNIT_HIT: u8 = 0x06;
pub const CMD_UPDATE_HERO_MOTION: u8 = 0x07;
pub const CMD_UPDATE_CASTER_POS: u8 = 0x08;
pub const CMD_CORPSE_AIRBORNE: u8 = 0x09;
pub const CMD_CORPSE_GRAB: u8 = 0x0A;
pub const CMD_CORPSE_LAUNCH: u8 = 0x0B;
pub const CMD_CORPSE_LAND: u8 = 0x0C;
pub const CMD_CORPSE_GRAB_RELEASE: u8 = 0x0D;
pub const CMD_PATCH_CONFIG: u8 = 0x0E;
pub const CMD_SET_PLAN_ORIGIN: u8 = 0x0F;
pub const CMD_REMOVE_RAGDOLL: u8 = 0x10;

pub const COORD_SPACE_PLAN_HD: u8 = 0;
pub const COORD_SPACE_ACT_SUBTILE: u8 = 1;

// Config patch field bitmask bits (`EVT_CONFIG_PATCH` / `CMD_PATCH_CONFIG`)
pub const CFG_BIT_GRAVITY: u16 = 1 << 0;
pub const CFG_BIT_IMPULSE_SCALE: u16 = 1 << 1;
pub const CFG_BIT_AIR_DAMPING: u16 = 1 << 2;
pub const CFG_BIT_GROUND_RESTITUTION: u16 = 1 << 3;
pub const CFG_BIT_GROUND_FRICTION: u16 = 1 << 4;
pub const CFG_BIT_WALL_RESTITUTION: u16 = 1 << 5;
pub const CFG_BIT_MAX_CORPSE_DRIFT_HD: u16 = 1 << 6;
pub const CFG_BIT_HIT_RECOIL_SCALE: u16 = 1 << 7;
pub const CFG_BIT_PROP_REACTION_SCALE: u16 = 1 << 8;
pub const CFG_BIT_WIND_STRENGTH: u16 = 1 << 9;
pub const CFG_BIT_INTENSITY_ALL: u16 = 1 << 10;

static PLUGIN_ACTIVE: AtomicBool = AtomicBool::new(false);
static FRAME_TICKS_OBSERVED: AtomicU64 = AtomicU64::new(0);
static WORLD_RESETS_OBSERVED: AtomicU64 = AtomicU64::new(0);
static IMPULSES_DISPATCHED: AtomicU64 = AtomicU64::new(0);
static VORTICES_DISPATCHED: AtomicU64 = AtomicU64::new(0);
static CORPSE_GRABS_APPLIED: AtomicU64 = AtomicU64::new(0);
static CORPSE_LAUNCHES_APPLIED: AtomicU64 = AtomicU64::new(0);
static CORPSE_LANDINGS_APPLIED: AtomicU64 = AtomicU64::new(0);
static CORPSE_RELEASES_APPLIED: AtomicU64 = AtomicU64::new(0);
static COMMANDS_EXECUTED: AtomicU64 = AtomicU64::new(0);

/// Returns `true` while the Wasm `ragdoll-physics` mod has enabled presentation physics.
#[inline]
pub fn is_active() -> bool {
    PLUGIN_ACTIVE.load(Ordering::Relaxed)
}

/// Diagnostic counters for tests and live inspection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostMetrics {
    pub active: bool,
    pub frame_ticks: u64,
    pub world_resets: u64,
    pub impulses_dispatched: u64,
    pub vortices_dispatched: u64,
    pub corpse_grabs_applied: u64,
    pub corpse_launches_applied: u64,
    pub corpse_landings_applied: u64,
    pub corpse_releases_applied: u64,
    pub commands_executed: u64,
}

/// Returns a snapshot of live binary physics host metrics.
pub fn metrics() -> HostMetrics {
    HostMetrics {
        active: is_active(),
        frame_ticks: FRAME_TICKS_OBSERVED.load(Ordering::Relaxed),
        world_resets: WORLD_RESETS_OBSERVED.load(Ordering::Relaxed),
        impulses_dispatched: IMPULSES_DISPATCHED.load(Ordering::Relaxed),
        vortices_dispatched: VORTICES_DISPATCHED.load(Ordering::Relaxed),
        corpse_grabs_applied: CORPSE_GRABS_APPLIED.load(Ordering::Relaxed),
        corpse_launches_applied: CORPSE_LAUNCHES_APPLIED.load(Ordering::Relaxed),
        corpse_landings_applied: CORPSE_LANDINGS_APPLIED.load(Ordering::Relaxed),
        corpse_releases_applied: CORPSE_RELEASES_APPLIED.load(Ordering::Relaxed),
        commands_executed: COMMANDS_EXECUTED.load(Ordering::Relaxed),
    }
}

/// Decoded binary command emitted by a Wasm physics mod.
#[derive(Clone, Debug, PartialEq)]
pub enum PhysicsCommand {
    SetEnabled {
        enabled: bool,
        intensity: f32,
    },
    ResetScene,
    PushImpulse {
        origin: [f32; 3],
        direction: Option<[f32; 3]>,
        radius: f32,
        strength: f32,
        upward_lift: f32,
        torque: f32,
        ttl_s: f32,
    },
    UpsertVortex {
        id: u64,
        origin: [f32; 3],
        velocity: [f32; 3],
        radius: f32,
        swirl_strength: f32,
        inward_pull: f32,
        upward_lift: f32,
        remaining_s: f32,
        owner_unit: Option<u32>,
        skill_id: Option<u32>,
        missile_id: Option<u32>,
        server_missile_id: Option<u32>,
    },
    RemoveVortex {
        id: u64,
    },
    RecordUnitHit {
        unit_id: u64,
        unit_pos: [f32; 3],
        unit_facing: f32,
        attacker_pos: Option<[f32; 3]>,
        strength: f32,
    },
    UpdateHeroMotion {
        pos: [f32; 3],
        dt: f32,
    },
    UpdateCasterPos {
        caster_id: u32,
        pos: [f32; 3],
        dt: f32,
    },
    CorpseAirborne {
        unit_id: u64,
        impulse_kind: u8,
        flight_ticks: u16,
    },
    CorpseGrab {
        corpse_id: u64,
        caster_id: u32,
        skill_id: u16,
        missile_id: u32,
    },
    CorpseLaunch {
        corpse_id: u64,
        coord_space: u8,
        origin_x: f32,
        origin_y: f32,
        skill_id: u16,
        radius: f32,
        strength: f32,
        upward_lift: f32,
    },
    CorpseLand {
        corpse_id: u64,
        coord_space: u8,
        world_x: f32,
        world_y: f32,
    },
    CorpseGrabRelease {
        corpse_id: u64,
    },
    PatchConfig {
        field_mask: u16,
        values: Vec<f32>,
    },
    SetPlanOrigin {
        origin_x: f32,
        origin_z: f32,
    },
    RemoveRagdoll {
        unit_id: u64,
    },
}

// ---------------------------------------------------------------------------
// Compact LE Binary Readers & Event Encoders (Host -> Wasm)
// ---------------------------------------------------------------------------

struct BinCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinCursor<'a> {
    #[inline]
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    fn read_raw(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| {
                format!(
                    "truncated physics binary buffer: need {len} bytes at {} (len {})",
                    self.pos,
                    self.buf.len()
                )
            })?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_raw(1)?[0])
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16, String> {
        let b = self.read_raw(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_raw(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64, String> {
        let b = self.read_raw(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn read_f32(&mut self) -> Result<f32, String> {
        let b = self.read_raw(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_vec3(&mut self) -> Result<[f32; 3], String> {
        Ok([self.read_f32()?, self.read_f32()?, self.read_f32()?])
    }
}

#[inline]
fn push_vec3(out: &mut Vec<u8>, v: [f32; 3]) {
    out.extend_from_slice(&v[0].to_le_bytes());
    out.extend_from_slice(&v[1].to_le_bytes());
    out.extend_from_slice(&v[2].to_le_bytes());
}

/// Encodes a single-event `EVT_SCENE_RESET` binary batch.
pub fn encode_scene_reset_event() -> Vec<u8> {
    vec![PHYSICS_BIN_ABI_VERSION, 1, 0, EVT_SCENE_RESET]
}

/// Encodes a single-event `EVT_UNIT_HIT` binary batch.
pub fn encode_unit_hit_event(
    unit_id: u64,
    unit_pos: [f32; 3],
    unit_facing: f32,
    attacker_pos: Option<[f32; 3]>,
    strength: f32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(45);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_UNIT_HIT);
    out.extend_from_slice(&unit_id.to_le_bytes());
    push_vec3(&mut out, unit_pos);
    out.extend_from_slice(&unit_facing.to_le_bytes());
    match attacker_pos {
        Some(a) => {
            out.push(1);
            push_vec3(&mut out, a);
        }
        None => {
            out.push(0);
            push_vec3(&mut out, [0.0, 0.0, 0.0]);
        }
    }
    out.extend_from_slice(&strength.to_le_bytes());
    out
}

/// Encodes a single-event `EVT_SKILL_CAST` binary batch.
#[allow(clippy::too_many_arguments)]
pub fn encode_skill_cast_event(
    skill_id: u32,
    caster_unit: Option<u32>,
    peer_serial: u32,
    caster_pos: [f32; 3],
    target_pos: [f32; 3],
    delay_override_s: Option<f32>,
    leap_grace: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_SKILL_CAST);
    out.extend_from_slice(&skill_id.to_le_bytes());
    out.extend_from_slice(&caster_unit.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&peer_serial.to_le_bytes());
    push_vec3(&mut out, caster_pos);
    push_vec3(&mut out, target_pos);
    let raw_delay = match delay_override_s {
        Some(d) => d,
        None if leap_grace => -2.0,
        None => -1.0,
    };
    out.extend_from_slice(&raw_delay.to_le_bytes());
    out
}

/// Encodes a single-event `EVT_LEAP_LANDING` binary batch.
pub fn encode_leap_landing_event(
    skill_id: u32,
    caster_unit: Option<u32>,
    landing_pos: [f32; 3],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_LEAP_LANDING);
    out.extend_from_slice(&skill_id.to_le_bytes());
    out.extend_from_slice(&caster_unit.unwrap_or(0).to_le_bytes());
    push_vec3(&mut out, landing_pos);
    out
}

/// Encodes a single-event `EVT_CLEAR_SUSTAINED_VORTEX` binary batch.
pub fn encode_clear_sustained_vortex_event(owner_unit: u32, skill_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_CLEAR_SUSTAINED_VORTEX);
    out.extend_from_slice(&owner_unit.to_le_bytes());
    out.extend_from_slice(&skill_id.to_le_bytes());
    out
}

/// Encodes a single-event `EVT_CORPSES_SETTLED` binary batch carrying
/// `(corpse_id, act_subtile_x, act_subtile_y)` triples for C2S `0x04 RequestCorpseTransport`.
pub fn encode_corpses_settled_event(settled: &[(u32, f32, f32)]) -> Vec<u8> {
    let n = settled.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(6 + n * 12);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_CORPSES_SETTLED);
    out.extend_from_slice(&(n as u16).to_le_bytes());
    for &(corpse_id, ax, ay) in settled.iter().take(n) {
        out.extend_from_slice(&corpse_id.to_le_bytes());
        out.extend_from_slice(&ax.to_le_bytes());
        out.extend_from_slice(&ay.to_le_bytes());
    }
    out
}

/// Encodes a single-event `EVT_CONFIG_PATCH` binary batch.
pub fn encode_config_patch_event(field_mask: u16, values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + values.len() * 4);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_CONFIG_PATCH);
    out.extend_from_slice(&field_mask.to_le_bytes());
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Encodes a full `EVT_FRAME_TICK` binary batch carrying hero motion, casters, sustained vortices,
/// travelling missile vortices, and peer skill casts in one contiguous buffer.
#[allow(clippy::too_many_arguments)]
pub fn encode_frame_tick_event(
    dt: f32,
    hero_pos: Option<[f32; 3]>,
    plan_origin_hd: Option<[f32; 2]>,
    casters: &[(u32, [f32; 3])],
    sustained_vortices: &[(u32, u32, [f32; 3])],
    missile_vortices: &[(u64, u32, u32, [f32; 3])],
    peer_casts: &[(u32, u32, u32, [f32; 3], [f32; 3])],
) -> Vec<u8> {
    let est = 32
        + casters.len() * 16
        + sustained_vortices.len() * 20
        + missile_vortices.len() * 28
        + peer_casts.len() * 36;
    let mut out = Vec::with_capacity(est);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(EVT_FRAME_TICK);
    out.extend_from_slice(&dt.to_le_bytes());
    let mut flags = 0u8;
    if hero_pos.is_some() {
        flags |= 1;
    }
    if plan_origin_hd.is_some() {
        flags |= 2;
    }
    out.push(flags);
    if let Some(hp) = hero_pos {
        push_vec3(&mut out, hp);
    }
    if let Some([ox, oz]) = plan_origin_hd {
        out.extend_from_slice(&ox.to_le_bytes());
        out.extend_from_slice(&oz.to_le_bytes());
    }

    let c_len = casters.len().min(u16::MAX as usize);
    out.extend_from_slice(&(c_len as u16).to_le_bytes());
    for &(cid, pos) in casters.iter().take(c_len) {
        out.extend_from_slice(&cid.to_le_bytes());
        push_vec3(&mut out, pos);
    }

    let s_len = sustained_vortices.len().min(u16::MAX as usize);
    out.extend_from_slice(&(s_len as u16).to_le_bytes());
    for &(cid, skill_id, pos) in sustained_vortices.iter().take(s_len) {
        out.extend_from_slice(&cid.to_le_bytes());
        out.extend_from_slice(&skill_id.to_le_bytes());
        push_vec3(&mut out, pos);
    }

    let m_len = missile_vortices.len().min(u16::MAX as usize);
    out.extend_from_slice(&(m_len as u16).to_le_bytes());
    for &(serial, cid, skill_id, pos) in missile_vortices.iter().take(m_len) {
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&cid.to_le_bytes());
        out.extend_from_slice(&skill_id.to_le_bytes());
        push_vec3(&mut out, pos);
    }

    let p_len = peer_casts.len().min(u16::MAX as usize);
    out.extend_from_slice(&(p_len as u16).to_le_bytes());
    for &(cid, serial, skill_id, cpos, tpos) in peer_casts.iter().take(p_len) {
        out.extend_from_slice(&cid.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&skill_id.to_le_bytes());
        push_vec3(&mut out, cpos);
        push_vec3(&mut out, tpos);
    }
    out
}

/// Encodes a binary payload for inter-mod hook `"mod:physics.impulse"`.
pub fn encode_mod_impulse_bin(
    origin: [f32; 3],
    direction: Option<[f32; 3]>,
    radius: f32,
    strength: f32,
    upward_lift: f32,
    torque: f32,
    ttl_s: f32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(46);
    out.push(PHYSICS_BIN_ABI_VERSION);
    push_vec3(&mut out, origin);
    match direction {
        Some(d) => {
            out.push(1);
            push_vec3(&mut out, d);
        }
        None => {
            out.push(0);
            push_vec3(&mut out, [0.0, 0.0, 0.0]);
        }
    }
    out.extend_from_slice(&radius.to_le_bytes());
    out.extend_from_slice(&strength.to_le_bytes());
    out.extend_from_slice(&upward_lift.to_le_bytes());
    out.extend_from_slice(&torque.to_le_bytes());
    out.extend_from_slice(&ttl_s.to_le_bytes());
    out
}

/// Encodes a binary payload for inter-mod hook `"mod:physics.vortex"`.
#[allow(clippy::too_many_arguments)]
pub fn encode_mod_vortex_bin(
    id: u64,
    origin: [f32; 3],
    velocity: [f32; 3],
    radius: f32,
    swirl_strength: f32,
    inward_pull: f32,
    upward_lift: f32,
    remaining_s: f32,
    owner_unit: u32,
    skill_id: u32,
    missile_id: u32,
    server_missile_id: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(69);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&id.to_le_bytes());
    push_vec3(&mut out, origin);
    push_vec3(&mut out, velocity);
    out.extend_from_slice(&radius.to_le_bytes());
    out.extend_from_slice(&swirl_strength.to_le_bytes());
    out.extend_from_slice(&inward_pull.to_le_bytes());
    out.extend_from_slice(&upward_lift.to_le_bytes());
    out.extend_from_slice(&remaining_s.to_le_bytes());
    out.extend_from_slice(&owner_unit.to_le_bytes());
    out.extend_from_slice(&skill_id.to_le_bytes());
    out.extend_from_slice(&missile_id.to_le_bytes());
    out.extend_from_slice(&server_missile_id.to_le_bytes());
    out
}

/// Encodes a binary payload for inter-mod hook `"mod:physics.config"`.
pub fn encode_mod_config_bin(field_mask: u16, values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + values.len() * 4);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&field_mask.to_le_bytes());
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Encodes a binary payload for inter-mod hook `"mod:physics.corpse_landing"`.
pub fn encode_mod_corpse_landing_bin(unit_id: u64, world_x: f32, world_y: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(17);
    out.push(PHYSICS_BIN_ABI_VERSION);
    out.extend_from_slice(&unit_id.to_le_bytes());
    out.extend_from_slice(&world_x.to_le_bytes());
    out.extend_from_slice(&world_y.to_le_bytes());
    out
}

/// Decodes a canonical LE binary physics command batch returned by Wasm.
pub fn decode_command_batch(bytes: &[u8]) -> Result<Vec<PhysicsCommand>, String> {
    let mut r = BinCursor::new(bytes);
    let ver = r.read_u8()?;
    if ver != PHYSICS_BIN_ABI_VERSION {
        return Err(format!(
            "unsupported physics command ABI version {ver} (expected {PHYSICS_BIN_ABI_VERSION})"
        ));
    }
    let count = usize::from(r.read_u16()?);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let tag = r.read_u8()?;
        let cmd = match tag {
            CMD_SET_ENABLED => {
                let enabled = r.read_u8()? != 0;
                let intensity = r.read_f32()?;
                PhysicsCommand::SetEnabled { enabled, intensity }
            }
            CMD_RESET_SCENE => PhysicsCommand::ResetScene,
            CMD_PUSH_IMPULSE => {
                let origin = r.read_vec3()?;
                let has_dir = r.read_u8()? != 0;
                let dir = r.read_vec3()?;
                let radius = r.read_f32()?;
                let strength = r.read_f32()?;
                let upward_lift = r.read_f32()?;
                let torque = r.read_f32()?;
                let ttl_s = r.read_f32()?;
                PhysicsCommand::PushImpulse {
                    origin,
                    direction: has_dir.then_some(dir),
                    radius,
                    strength,
                    upward_lift,
                    torque,
                    ttl_s,
                }
            }
            CMD_UPSERT_VORTEX => {
                let id = r.read_u64()?;
                let origin = r.read_vec3()?;
                let velocity = r.read_vec3()?;
                let radius = r.read_f32()?;
                let swirl_strength = r.read_f32()?;
                let inward_pull = r.read_f32()?;
                let upward_lift = r.read_f32()?;
                let remaining_s = r.read_f32()?;
                let owner_unit = r.read_u32()?;
                let skill_id = r.read_u32()?;
                let missile_id = r.read_u32()?;
                let server_missile_id = r.read_u32()?;
                PhysicsCommand::UpsertVortex {
                    id,
                    origin,
                    velocity,
                    radius,
                    swirl_strength,
                    inward_pull,
                    upward_lift,
                    remaining_s,
                    owner_unit: (owner_unit != 0).then_some(owner_unit),
                    skill_id: (skill_id != 0).then_some(skill_id),
                    missile_id: (missile_id != 0).then_some(missile_id),
                    server_missile_id: (server_missile_id != 0).then_some(server_missile_id),
                }
            }
            CMD_REMOVE_VORTEX => PhysicsCommand::RemoveVortex { id: r.read_u64()? },
            CMD_RECORD_UNIT_HIT => {
                let unit_id = r.read_u64()?;
                let unit_pos = r.read_vec3()?;
                let unit_facing = r.read_f32()?;
                let has_att = r.read_u8()? != 0;
                let att = r.read_vec3()?;
                let strength = r.read_f32()?;
                PhysicsCommand::RecordUnitHit {
                    unit_id,
                    unit_pos,
                    unit_facing,
                    attacker_pos: has_att.then_some(att),
                    strength,
                }
            }
            CMD_UPDATE_HERO_MOTION => PhysicsCommand::UpdateHeroMotion {
                pos: r.read_vec3()?,
                dt: r.read_f32()?,
            },
            CMD_UPDATE_CASTER_POS => PhysicsCommand::UpdateCasterPos {
                caster_id: r.read_u32()?,
                pos: r.read_vec3()?,
                dt: r.read_f32()?,
            },
            CMD_CORPSE_AIRBORNE => PhysicsCommand::CorpseAirborne {
                unit_id: r.read_u64()?,
                impulse_kind: r.read_u8()?,
                flight_ticks: r.read_u16()?,
            },
            CMD_CORPSE_GRAB => PhysicsCommand::CorpseGrab {
                corpse_id: r.read_u64()?,
                caster_id: r.read_u32()?,
                skill_id: r.read_u16()?,
                missile_id: r.read_u32()?,
            },
            CMD_CORPSE_LAUNCH => PhysicsCommand::CorpseLaunch {
                corpse_id: r.read_u64()?,
                coord_space: r.read_u8()?,
                origin_x: r.read_f32()?,
                origin_y: r.read_f32()?,
                skill_id: r.read_u16()?,
                radius: r.read_f32()?,
                strength: r.read_f32()?,
                upward_lift: r.read_f32()?,
            },
            CMD_CORPSE_LAND => PhysicsCommand::CorpseLand {
                corpse_id: r.read_u64()?,
                coord_space: r.read_u8()?,
                world_x: r.read_f32()?,
                world_y: r.read_f32()?,
            },
            CMD_CORPSE_GRAB_RELEASE => PhysicsCommand::CorpseGrabRelease {
                corpse_id: r.read_u64()?,
            },
            CMD_PATCH_CONFIG => {
                let field_mask = r.read_u16()?;
                let n = (field_mask & 0x07FF).count_ones() as usize;
                let mut values = Vec::with_capacity(n);
                for _ in 0..n {
                    values.push(r.read_f32()?);
                }
                PhysicsCommand::PatchConfig { field_mask, values }
            }
            CMD_SET_PLAN_ORIGIN => PhysicsCommand::SetPlanOrigin {
                origin_x: r.read_f32()?,
                origin_z: r.read_f32()?,
            },
            CMD_REMOVE_RAGDOLL => PhysicsCommand::RemoveRagdoll {
                unit_id: r.read_u64()?,
            },
            other => {
                return Err(format!("unknown physics binary command tag 0x{other:02X}"));
            }
        };
        out.push(cmd);
    }
    if r.pos != bytes.len() {
        return Err(format!(
            "trailing {} byte(s) in physics command batch",
            bytes.len() - r.pos
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Engine Execution Backend (`world` feature vs headless core-test stub)
// ---------------------------------------------------------------------------

#[cfg(feature = "world")]
pub(crate) mod backend {
    use super::*;
    use d2r_render::ragdoll::{
        self, ImpulseEvent, PhysicsConfig, PhysicsWorld, PhysicsWorldEvent, VortexField,
    };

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

    pub fn release_corpse_grab(corpse_id: u64) -> bool {
        ragdoll::release_global_corpse_grab(corpse_id)
    }

    pub fn act_hd_to_plan_hd(act_hd: [f32; 2]) -> [f32; 2] {
        ragdoll::act_hd_to_plan_hd(act_hd)
    }

    fn apply_config_patch(cfg: &mut PhysicsConfig, mask: u16, values: &[f32]) {
        let mut idx = 0usize;
        let mut next = || {
            let v = values.get(idx).copied();
            idx += 1;
            v
        };
        if (mask & CFG_BIT_GRAVITY) != 0
            && let Some(v) = next()
        {
            cfg.gravity = v;
        }
        if (mask & CFG_BIT_IMPULSE_SCALE) != 0
            && let Some(v) = next()
        {
            cfg.impulse_scale = v;
        }
        if (mask & CFG_BIT_AIR_DAMPING) != 0
            && let Some(v) = next()
        {
            cfg.air_damping = v;
        }
        if (mask & CFG_BIT_GROUND_RESTITUTION) != 0
            && let Some(v) = next()
        {
            cfg.ground_restitution = v;
        }
        if (mask & CFG_BIT_GROUND_FRICTION) != 0
            && let Some(v) = next()
        {
            cfg.ground_friction = v;
        }
        if (mask & CFG_BIT_WALL_RESTITUTION) != 0
            && let Some(v) = next()
        {
            cfg.wall_restitution = v;
        }
        if (mask & CFG_BIT_MAX_CORPSE_DRIFT_HD) != 0
            && let Some(v) = next()
        {
            cfg.max_corpse_drift_hd = v;
        }
        if (mask & CFG_BIT_HIT_RECOIL_SCALE) != 0
            && let Some(v) = next()
        {
            cfg.hit_recoil_scale = v;
        }
        if (mask & CFG_BIT_PROP_REACTION_SCALE) != 0
            && let Some(v) = next()
        {
            cfg.prop_reaction_scale = v;
        }
        if (mask & CFG_BIT_WIND_STRENGTH) != 0
            && let Some(v) = next()
        {
            cfg.wind_strength = v;
        }
        if (mask & CFG_BIT_INTENSITY_ALL) != 0
            && let Some(v) = next()
            && v.is_finite()
        {
            let clamped = v.clamp(0.1, 3.0);
            cfg.impulse_scale = clamped;
            cfg.hit_recoil_scale = clamped;
            cfg.prop_reaction_scale = clamped;
        }
    }

    fn resolve_xz(world: &PhysicsWorld, coord_space: u8, x: f32, y: f32) -> [f32; 2] {
        if coord_space == COORD_SPACE_ACT_SUBTILE {
            world.act_hd_to_plan_hd(crate::world_feed::ground_hd([x, y]))
        } else {
            [x, y]
        }
    }

    /// Applies a decoded command slice directly onto an explicit [`PhysicsWorld`] (for isolated tests).
    pub fn apply_commands_to_world(world: &mut PhysicsWorld, commands: &[PhysicsCommand]) -> u16 {
        let mut applied = 0u16;
        for cmd in commands {
            match cmd {
                PhysicsCommand::SetEnabled { enabled, intensity } => {
                    if *enabled {
                        let mut cfg = world.config().clone();
                        if intensity.is_finite() && (*intensity - 1.0).abs() > 1e-4 {
                            let s = intensity.clamp(0.1, 3.0);
                            cfg.impulse_scale = s;
                            cfg.hit_recoil_scale = s;
                            cfg.prop_reaction_scale = s;
                        }
                        world.set_config(cfg);
                    } else {
                        world.clear_scene();
                    }
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::ResetScene => {
                    world.clear_scene();
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::PushImpulse {
                    origin,
                    direction,
                    radius,
                    strength,
                    upward_lift,
                    torque,
                    ttl_s,
                } => {
                    world.push_impulse(ImpulseEvent {
                        origin: *origin,
                        direction: *direction,
                        radius: *radius,
                        strength: *strength,
                        upward_lift: *upward_lift,
                        torque: *torque,
                        ttl_s: *ttl_s,
                    });
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::UpsertVortex {
                    id,
                    origin,
                    velocity,
                    radius,
                    swirl_strength,
                    inward_pull,
                    upward_lift,
                    remaining_s,
                    owner_unit,
                    skill_id,
                    missile_id,
                    server_missile_id,
                } => {
                    world.push_vortex(VortexField {
                        id: *id,
                        origin: *origin,
                        velocity: *velocity,
                        radius: *radius,
                        swirl_strength: *swirl_strength,
                        inward_pull: *inward_pull,
                        upward_lift: *upward_lift,
                        remaining_s: *remaining_s,
                        owner_unit: *owner_unit,
                        skill_id: *skill_id,
                        missile_id: *missile_id,
                        server_missile_id: *server_missile_id,
                    });
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::RemoveVortex { id } => {
                    let _ = world.remove_vortex(*id);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::RecordUnitHit {
                    unit_id,
                    unit_pos,
                    unit_facing,
                    attacker_pos,
                    strength,
                } => {
                    world.record_unit_hit(
                        *unit_id,
                        *unit_pos,
                        *unit_facing,
                        *attacker_pos,
                        *strength,
                    );
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::UpdateHeroMotion { pos, dt } => {
                    world.update_hero_motion(*pos, *dt);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::UpdateCasterPos { caster_id, pos, dt } => {
                    world.update_caster_position_with_dt(*caster_id, *pos, *dt);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::CorpseAirborne {
                    unit_id,
                    impulse_kind,
                    flight_ticks,
                } => {
                    let _ = world.mark_corpse_airborne(*unit_id, *impulse_kind, *flight_ticks);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::CorpseGrab {
                    corpse_id,
                    caster_id,
                    skill_id,
                    missile_id,
                } => {
                    let _ = world.apply_server_corpse_grab(
                        *corpse_id,
                        *caster_id,
                        *skill_id,
                        *missile_id,
                    );
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::CorpseLaunch {
                    corpse_id,
                    coord_space,
                    origin_x,
                    origin_y,
                    radius,
                    strength,
                    upward_lift,
                    ..
                } => {
                    let [wx, wz] = resolve_xz(world, *coord_space, *origin_x, *origin_y);
                    let _ = world.apply_server_corpse_launch_with_params(
                        *corpse_id,
                        wx,
                        wz,
                        *radius,
                        *strength,
                        *upward_lift,
                    );
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::CorpseLand {
                    corpse_id,
                    coord_space,
                    world_x,
                    world_y,
                } => {
                    let [wx, wz] = resolve_xz(world, *coord_space, *world_x, *world_y);
                    let _ = world.apply_server_corpse_landing(*corpse_id, wx, wz);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::CorpseGrabRelease { corpse_id } => {
                    let _ = world.release_corpse_grab(*corpse_id);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::PatchConfig { field_mask, values } => {
                    let mut cfg = world.config().clone();
                    apply_config_patch(&mut cfg, *field_mask, values);
                    world.set_config(cfg);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::SetPlanOrigin { origin_x, origin_z } => {
                    world.set_plan_origin_hd([*origin_x, *origin_z]);
                    applied = applied.saturating_add(1);
                }
                PhysicsCommand::RemoveRagdoll { unit_id } => {
                    world.remove_ragdoll(*unit_id);
                    applied = applied.saturating_add(1);
                }
            }
        }
        applied
    }

    pub fn install_world_event_callback(hooks_weak: Weak<HookRegistry>) {
        ragdoll::set_event_callback(Some(Arc::new(move |ev: &PhysicsWorldEvent<'_>| {
            let Some(hooks) = hooks_weak.upgrade() else {
                return;
            };
            if !hooks.has_hooks(HOOK_PHYSICS_EVENTS) {
                return;
            }
            let encoded = match ev {
                PhysicsWorldEvent::Reset => encode_scene_reset_event(),
                PhysicsWorldEvent::UnitHit {
                    unit_id,
                    unit_pos,
                    unit_facing,
                    attacker_pos,
                    strength,
                } => encode_unit_hit_event(
                    *unit_id,
                    *unit_pos,
                    *unit_facing,
                    *attacker_pos,
                    *strength,
                ),
                PhysicsWorldEvent::SkillCast {
                    skill_id,
                    caster_pos,
                    target_pos,
                    caster_unit,
                    peer_serial,
                    delay_override_s,
                    leap_grace,
                } => encode_skill_cast_event(
                    *skill_id,
                    *caster_unit,
                    *peer_serial,
                    *caster_pos,
                    *target_pos,
                    *delay_override_s,
                    *leap_grace,
                ),
                PhysicsWorldEvent::LeapLanding {
                    skill_id,
                    landing_pos,
                    caster_unit,
                } => encode_leap_landing_event(*skill_id, *caster_unit, *landing_pos),
                PhysicsWorldEvent::ClearSustainedVortex {
                    owner_unit,
                    skill_id,
                } => encode_clear_sustained_vortex_event(*owner_unit, *skill_id),
                PhysicsWorldEvent::CorpsesSettled { settled } => {
                    encode_corpses_settled_event(settled)
                }
                PhysicsWorldEvent::FrameTick {
                    dt,
                    hero_pos,
                    plan_origin_hd,
                    casters,
                    sustained_vortices,
                    missile_vortices,
                    peer_casts,
                } => {
                    FRAME_TICKS_OBSERVED.fetch_add(1, Ordering::Relaxed);
                    encode_frame_tick_event(
                        *dt,
                        *hero_pos,
                        *plan_origin_hd,
                        casters,
                        sustained_vortices,
                        missile_vortices,
                        peer_casts,
                    )
                }
            };
            let mut pending = Some(encoded);
            let _ = crate::mods::with_manager(|_| {
                if let Some(batch) = pending.take() {
                    let _ = dispatch_events_and_apply(&hooks, batch);
                }
            });
            if let Some(batch) = pending.take() {
                let _ = dispatch_events_and_apply(&hooks, batch);
            }
        })));
    }

    pub fn clear_world_event_callback() {
        ragdoll::set_event_callback(None);
    }

    pub fn apply_commands_global(
        commands: &[PhysicsCommand],
        hooks_for_callback: Option<&Arc<HookRegistry>>,
    ) -> u16 {
        let mut set_enabled_change = None;
        for cmd in commands {
            if let PhysicsCommand::SetEnabled { enabled, intensity } = cmd {
                set_enabled_change = Some((*enabled, *intensity));
            }
        }
        if let Some((enabled, intensity)) = set_enabled_change {
            if enabled {
                let mut cfg = PhysicsConfig::default();
                if intensity.is_finite() && (intensity - 1.0).abs() > 1e-4 {
                    let s = intensity.clamp(0.1, 3.0);
                    cfg.impulse_scale = s;
                    cfg.hit_recoil_scale = s;
                    cfg.prop_reaction_scale = s;
                }
                ragdoll::set_global_config(cfg);
                ragdoll::set_enabled(true);
                PLUGIN_ACTIVE.store(true, Ordering::Relaxed);
                if let Some(h) = hooks_for_callback {
                    install_world_event_callback(Arc::downgrade(h));
                }
            } else {
                PLUGIN_ACTIVE.store(false, Ordering::Relaxed);
                clear_world_event_callback();
                ragdoll::set_enabled(false);
            }
        }

        let applied = ragdoll::with_global_world_mut(|pw| apply_commands_to_world(pw, commands));
        record_command_metrics(commands);
        applied
    }
}

#[cfg(not(feature = "world"))]
pub(crate) mod backend {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default, Clone, Debug)]
    pub struct StubState {
        pub enabled: bool,
        pub intensity: f32,
        pub last_commands: Vec<PhysicsCommand>,
    }

    static STUB: Mutex<StubState> = Mutex::new(StubState {
        enabled: false,
        intensity: 1.0,
        last_commands: Vec::new(),
    });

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

    pub fn release_corpse_grab(_corpse_id: u64) -> bool {
        true
    }

    pub fn act_hd_to_plan_hd(act_hd: [f32; 2]) -> [f32; 2] {
        act_hd
    }

    pub fn apply_commands_global(
        commands: &[PhysicsCommand],
        _hooks_for_callback: Option<&Arc<HookRegistry>>,
    ) -> u16 {
        let mut s = STUB.lock().unwrap_or_else(|e| e.into_inner());
        for cmd in commands {
            match cmd {
                PhysicsCommand::SetEnabled { enabled, intensity } => {
                    s.enabled = *enabled;
                    s.intensity = if *enabled { *intensity } else { 1.0 };
                    PLUGIN_ACTIVE.store(*enabled, Ordering::Relaxed);
                }
                PhysicsCommand::ResetScene => {
                    s.last_commands.clear();
                }
                PhysicsCommand::PatchConfig { field_mask, values } => {
                    if (*field_mask & (CFG_BIT_IMPULSE_SCALE | CFG_BIT_INTENSITY_ALL)) != 0
                        && let Some(&v) = values.last()
                    {
                        s.intensity = v.clamp(0.0, 4.0);
                    }
                }
                _ => {}
            }
        }
        s.last_commands = commands.to_vec();
        drop(s);
        record_command_metrics(commands);
        commands.len().min(u16::MAX as usize) as u16
    }

    #[cfg(test)]
    pub fn stub_snapshot() -> StubState {
        STUB.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn record_command_metrics(commands: &[PhysicsCommand]) {
    COMMANDS_EXECUTED.fetch_add(commands.len() as u64, Ordering::Relaxed);
    for cmd in commands {
        match cmd {
            PhysicsCommand::ResetScene => {
                WORLD_RESETS_OBSERVED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::PushImpulse { .. } => {
                IMPULSES_DISPATCHED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::UpsertVortex { .. } => {
                VORTICES_DISPATCHED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::CorpseGrab { .. } => {
                CORPSE_GRABS_APPLIED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::CorpseLaunch { .. } => {
                CORPSE_LAUNCHES_APPLIED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::CorpseLand { .. } => {
                CORPSE_LANDINGS_APPLIED.fetch_add(1, Ordering::Relaxed);
            }
            PhysicsCommand::CorpseGrabRelease { .. } => {
                CORPSE_RELEASES_APPLIED.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

/// Registers the canonical binary `"mod:physics.cmd"` host service on `hooks` (idempotent).
pub fn register_host_services(hooks: &Arc<HookRegistry>) {
    if hooks.plugin_hook_count(HOST_SERVICE_PLUGIN_ID) > 0 {
        return;
    }
    let hooks_weak = Arc::downgrade(hooks);
    hooks.register_serialized(
        SERVICE_PHYSICS_CMD,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            let cmds = decode_command_batch(bytes)?;
            let upgraded = hooks_weak.upgrade();
            let applied = backend::apply_commands_global(&cmds, upgraded.as_ref());
            let mut resp = Vec::with_capacity(3);
            resp.push(PHYSICS_BIN_ABI_VERSION);
            resp.extend_from_slice(&applied.to_le_bytes());
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );
}

/// Removes the `"mod:physics.cmd"` host service from `hooks` so unmodded runs keep
/// `hooks.has_any_hooks() == false`.
pub fn deregister_host_services(hooks: &HookRegistry) {
    let _ = hooks.deregister_plugin(HOST_SERVICE_PLUGIN_ID);
}

/// Isolated command sink for parallel unit tests and benchmarks (never mutates process-wide
/// `PLUGIN_ACTIVE` or global engine state).
#[cfg(test)]
#[derive(Default, Clone, Debug)]
pub struct IsolatedPhysicsHost {
    pub enabled: bool,
    pub intensity: f32,
    pub commands: Vec<PhysicsCommand>,
    pub impulses: u64,
    pub vortices: u64,
    pub grabs: u64,
    pub launches: u64,
    pub landings: u64,
    pub releases: u64,
}

/// Registers an isolated `"mod:physics.cmd"` host service on `hooks` backed by a private
/// [`IsolatedPhysicsHost`] sink so tests run concurrently without touching global state.
#[cfg(test)]
pub fn register_isolated_host_services(
    hooks: &Arc<HookRegistry>,
) -> Arc<std::sync::Mutex<IsolatedPhysicsHost>> {
    let sink = Arc::new(std::sync::Mutex::new(IsolatedPhysicsHost {
        enabled: false,
        intensity: 1.0,
        ..IsolatedPhysicsHost::default()
    }));
    let sink_ref = Arc::clone(&sink);
    let _ = hooks.deregister_plugin(HOST_SERVICE_PLUGIN_ID);
    hooks.register_serialized(
        SERVICE_PHYSICS_CMD,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            let cmds = decode_command_batch(bytes)?;
            let applied = cmds.len().min(u16::MAX as usize) as u16;
            let mut st = sink_ref.lock().unwrap_or_else(|e| e.into_inner());
            for cmd in &cmds {
                match cmd {
                    PhysicsCommand::SetEnabled { enabled, intensity } => {
                        st.enabled = *enabled;
                        st.intensity = if *enabled { *intensity } else { 1.0 };
                    }
                    PhysicsCommand::PushImpulse { .. } => st.impulses += 1,
                    PhysicsCommand::UpsertVortex { .. } => st.vortices += 1,
                    PhysicsCommand::CorpseGrab { .. } => st.grabs += 1,
                    PhysicsCommand::CorpseLaunch { .. } => st.launches += 1,
                    PhysicsCommand::CorpseLand { .. } => st.landings += 1,
                    PhysicsCommand::CorpseGrabRelease { .. } => st.releases += 1,
                    _ => {}
                }
            }
            st.commands.extend(cmds);
            let mut resp = Vec::with_capacity(3);
            resp.push(PHYSICS_BIN_ABI_VERSION);
            resp.extend_from_slice(&applied.to_le_bytes());
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );
    sink
}

/// Dispatches an encoded binary event batch onto `"physics.events"`, decodes the returned binary
/// command batch from the Wasm mod, and applies every command to the global physics backend.
pub fn dispatch_events_and_apply(
    hooks: &HookRegistry,
    mut event_batch: Vec<u8>,
) -> Result<Vec<PhysicsCommand>, String> {
    if !hooks.has_hooks(HOOK_PHYSICS_EVENTS) {
        return Ok(Vec::new());
    }
    let report = hooks.dispatch_serialized(HOOK_PHYSICS_EVENTS, &mut event_batch);
    if !report.errors.is_empty() {
        crate::mods::record_dispatch_errors(&report);
        return Err(report
            .errors
            .iter()
            .map(|e| format!("{}: {}", e.plugin_id, e.message))
            .collect::<Vec<_>>()
            .join("; "));
    }
    if report.invoked == 0 {
        return Ok(Vec::new());
    }
    let cmds = decode_command_batch(&event_batch)?;
    if !cmds.is_empty() {
        let _ = backend::apply_commands_global(&cmds, None);
    }
    Ok(cmds)
}

/// Dispatches an encoded binary event batch onto `"physics.events"` and returns the decoded
/// command list without touching the global engine world (for isolated tests and benchmarks).
pub fn dispatch_events_collect(
    hooks: &HookRegistry,
    mut event_batch: Vec<u8>,
) -> Result<(Vec<PhysicsCommand>, d2_mod::DispatchReport), String> {
    let report = hooks.dispatch_serialized(HOOK_PHYSICS_EVENTS, &mut event_batch);
    if !report.errors.is_empty() {
        return Ok((Vec::new(), report));
    }
    if report.invoked == 0 {
        return Ok((Vec::new(), report));
    }
    let cmds = decode_command_batch(&event_batch)?;
    Ok((cmds, report))
}

/// Applies decoded binary physics commands directly onto an explicit `PhysicsWorld` (for tests).
#[cfg(feature = "world")]
pub fn apply_commands_to_world(
    world: &mut d2r_render::ragdoll::PhysicsWorld,
    commands: &[PhysicsCommand],
) -> u16 {
    backend::apply_commands_to_world(world, commands)
}

#[cfg(feature = "world")]
pub fn clear_world_event_callback() {
    backend::clear_world_event_callback();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_corpses_settled_event_packs_exact_le_binary_layout() {
        let bytes = encode_corpses_settled_event(&[(42, 5120.5, 4980.25), (99, 5140.0, 4990.75)]);
        assert_eq!(bytes.len(), 6 + 2 * 12);
        assert_eq!(bytes[0], PHYSICS_BIN_ABI_VERSION);
        assert_eq!(u16::from_le_bytes([bytes[1], bytes[2]]), 1);
        assert_eq!(bytes[3], EVT_CORPSES_SETTLED);
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
        assert_eq!(u32::from_le_bytes(bytes[6..10].try_into().unwrap()), 42);
        assert_eq!(f32::from_le_bytes(bytes[10..14].try_into().unwrap()), 5120.5);
        assert_eq!(f32::from_le_bytes(bytes[14..18].try_into().unwrap()), 4980.25);
        assert_eq!(u32::from_le_bytes(bytes[18..22].try_into().unwrap()), 99);
        assert_eq!(f32::from_le_bytes(bytes[22..26].try_into().unwrap()), 5140.0);
        assert_eq!(f32::from_le_bytes(bytes[26..30].try_into().unwrap()), 4990.75);
    }
}
