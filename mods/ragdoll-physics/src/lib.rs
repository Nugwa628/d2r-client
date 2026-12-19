//! Tier 2 WebAssembly Ragdoll & World Physics Mod (`mods/ragdoll-physics/client.wasm`).
//!
//! Inspired by **4Spartah**'s original **D2R Ragdoll Physics Mod**
//! (<https://www.nexusmods.com/diablo2resurrected/mods/1402>).
//!
//! Built on `d2r-mod-sdk` and the canonical little-endian binary Physics Host ABI (`ABI_VER = 1`,
//! zero JSON on hot paths). Keeps low-level GR2 rigid-core FK skeleton bone solving and GPU
//! skinning in native engine code while driving all mod logic inside WebAssembly:
//! - Skill cast radial and directional blast rules across classic D2 and Warlock skills
//! - Action-frame delay scheduling (Corpse Explosion, War Cry) and distance-scaled Leap / Leap
//!   Attack touchdown scheduling with exact touchdown cancellation
//! - Sustained caster-anchored vortex tracking (Hurricane, Whirlwind) and travelling live missile
//!   vortex tracking (Tornado, Twister) with velocity smoothing
//! - Exclusive grab ownership and dynamic `0xEC` binary channel decoding (`0x01` CorpseAirborne /
//!   CorpseGrab, `0x02` CorpseLanded / CorpseLaunch, `0x03` CorpseLand, `0x04` GrabRelease)
//! - Server-synced corpse landing retention and unit-removal cleanup via S2C `0x0A` packet hook

#![allow(dead_code)]

use d2r_mod_sdk::{
    BinWriter, HookPhase, ModApp, ModNetTarget, PacketVerdict, export_wasm_mod,
    host_register_hook, log_info, log_warn, send_mod_message,
};

const ABI_VER: u8 = 1;

// Hook IDs
const HOOK_PHYSICS_EVENTS: &str = "physics.events";
const HOOK_WORLD_ENTER: &str = "lifecycle.world_enter";
const HOOK_WORLD_LEAVE: &str = "lifecycle.world_leave";
const HOOK_MOD_IMPULSE: &str = "mod:physics.impulse";
const HOOK_MOD_VORTEX: &str = "mod:physics.vortex";
const HOOK_MOD_CONFIG: &str = "mod:physics.config";
const HOOK_MOD_CORPSE_LANDING: &str = "mod:physics.corpse_landing";
const SERVICE_PHYSICS_CMD: &str = "mod:physics.cmd";

// Callback IDs passed to `d2r_mod_invoke`
const CB_PHYSICS_EVENTS: u32 = 1;
const CB_WORLD_ENTER: u32 = 2;
const CB_WORLD_LEAVE: u32 = 3;
const CB_MOD_IMPULSE: u32 = 4;
const CB_MOD_VORTEX: u32 = 5;
const CB_MOD_CONFIG: u32 = 6;
const CB_MOD_CORPSE_LANDING: u32 = 7;

// Inbound binary event tags (`physics.events`)
const EVT_SCENE_RESET: u8 = 0x01;
const EVT_FRAME_TICK: u8 = 0x02;
const EVT_SKILL_CAST: u8 = 0x03;
const EVT_LEAP_LANDING: u8 = 0x04;
const EVT_UNIT_HIT: u8 = 0x05;
const EVT_CONFIG_PATCH: u8 = 0x06;
const EVT_CLEAR_SUSTAINED_VORTEX: u8 = 0x07;
const EVT_CORPSES_SETTLED: u8 = 0x08;

// Outbound binary command tags (`mod:physics.cmd` and `physics.events` return buffer)
const CMD_SET_ENABLED: u8 = 0x01;
const CMD_RESET_SCENE: u8 = 0x02;
const CMD_PUSH_IMPULSE: u8 = 0x03;
const CMD_UPSERT_VORTEX: u8 = 0x04;
const CMD_REMOVE_VORTEX: u8 = 0x05;
const CMD_RECORD_UNIT_HIT: u8 = 0x06;
const CMD_UPDATE_HERO_MOTION: u8 = 0x07;
const CMD_UPDATE_CASTER_POS: u8 = 0x08;
const CMD_CORPSE_AIRBORNE: u8 = 0x09;
const CMD_CORPSE_GRAB: u8 = 0x0A;
const CMD_CORPSE_LAUNCH: u8 = 0x0B;
const CMD_CORPSE_LAND: u8 = 0x0C;
const CMD_CORPSE_GRAB_RELEASE: u8 = 0x0D;
const CMD_PATCH_CONFIG: u8 = 0x0E;
const CMD_SET_PLAN_ORIGIN: u8 = 0x0F;
const CMD_REMOVE_RAGDOLL: u8 = 0x10;

const COORD_SPACE_PLAN_HD: u8 = 0;
const COORD_SPACE_ACT_SUBTILE: u8 = 1;

// Dynamic 0xEC binary channel sub-opcodes
const SUBOP_CORPSE_AIRBORNE_OR_GRAB: u8 = 0x01;
const SUBOP_CORPSE_LANDED_OR_LAUNCH: u8 = 0x02;
const SUBOP_CORPSE_LAND_OR_REQ: u8 = 0x03;
const SUBOP_GRAB_RELEASE_OR_REQ_F32: u8 = 0x04;

// Physics constants matching D2R HD coordinates (+Y up, 2.0 HD units per subtile)
const LEAP_PATH_VELOCITY_HD_S: f32 = 2304.0 / 4096.0 * 25.0 * 2.0;
const SUSTAINED_VORTEX_KEEPALIVE_S: f32 = 0.5;
const MAX_GRAB_ENTRIES: usize = 128;
const MAX_LANDED_ENTRIES: usize = 256;
const MAX_VORTICES: usize = 64;
const MAX_SCHEDULED: usize = 64;
const MAX_CASTERS: usize = 32;

// Single-call binary `dispatch_hook` import so side-effecting `"mod:physics.cmd"` flushes
// execute exactly once per invocation without extra allocation.
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "d2r_host")]
unsafe extern "C" {
    #[link_name = "dispatch_hook"]
    fn raw_dispatch_hook(
        name_ptr: i32,
        name_len: i32,
        payload_ptr: i32,
        payload_len: i32,
        out_ptr: i32,
        out_cap: i32,
    ) -> i32;
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn raw_dispatch_hook(_: i32, _: i32, _: i32, _: i32, _: i32, _: i32) -> i32 {
    0
}

static mut CMD_RESP_BUF: [u8; 64] = [0u8; 64];

fn flush_host_commands(cmd_bytes: &[u8]) {
    if cmd_bytes.len() <= 3 {
        return;
    }
    unsafe {
        let out_ptr = (&raw mut CMD_RESP_BUF) as *mut u8;
        let _ = raw_dispatch_hook(
            SERVICE_PHYSICS_CMD.as_ptr() as i32,
            SERVICE_PHYSICS_CMD.len() as i32,
            cmd_bytes.as_ptr() as i32,
            cmd_bytes.len() as i32,
            out_ptr as i32,
            64,
        );
    }
}

// ---------------------------------------------------------------------------
// Skill Physics Rules Table (Classic D2 + Warlock)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SkillSpec {
    RadialBlast {
        radius: f32,
        strength: f32,
        upward_lift: f32,
        at_caster: bool,
    },
    DirectionalBlast {
        radius: f32,
        strength: f32,
        upward_lift: f32,
    },
    Vortex {
        radius: f32,
        swirl_strength: f32,
        inward_pull: f32,
        upward_lift: f32,
        duration_s: f32,
        travel_speed: f32,
    },
}

fn skill_physics_spec(skill_id: u32) -> Option<SkillSpec> {
    use SkillSpec::*;
    match skill_id {
        // Amazon: Exploding Arrow, Immolation Arrow, Lightning Fury, Plague Javelin
        16 => Some(RadialBlast { radius: 6.5, strength: 13.0, upward_lift: 7.0, at_caster: false }),
        25 => Some(RadialBlast { radius: 6.0, strength: 10.0, upward_lift: 4.5, at_caster: false }),
        27 => Some(RadialBlast { radius: 7.5, strength: 15.0, upward_lift: 8.5, at_caster: false }),
        35 => Some(RadialBlast { radius: 9.0, strength: 16.0, upward_lift: 7.5, at_caster: false }),

        // Sorceress: Telekinesis, Frost Nova, Fire Ball, Nova, Glacial Spike, Meteor, Blizzard, Frozen Orb
        43 => Some(DirectionalBlast { radius: 5.5, strength: 14.0, upward_lift: 5.5 }),
        44 => Some(RadialBlast { radius: 9.0, strength: 14.0, upward_lift: 6.5, at_caster: true }),
        47 => Some(RadialBlast { radius: 7.5, strength: 18.0, upward_lift: 9.5, at_caster: false }),
        48 => Some(RadialBlast { radius: 9.5, strength: 16.5, upward_lift: 7.5, at_caster: true }),
        55 => Some(RadialBlast { radius: 6.0, strength: 14.5, upward_lift: 7.0, at_caster: false }),
        56 => Some(RadialBlast { radius: 11.0, strength: 26.0, upward_lift: 14.0, at_caster: false }),
        59 => Some(RadialBlast { radius: 10.0, strength: 15.0, upward_lift: 6.0, at_caster: false }),
        64 => Some(RadialBlast { radius: 8.0, strength: 13.5, upward_lift: 6.5, at_caster: false }),

        // Necromancer: Corpse Explosion, Bone Spear, Poison Nova, Bone Spirit
        74 => Some(RadialBlast { radius: 18.0, strength: 38.0, upward_lift: 20.0, at_caster: false }),
        84 => Some(DirectionalBlast { radius: 7.0, strength: 12.0, upward_lift: 4.5 }),
        92 => Some(RadialBlast { radius: 10.0, strength: 13.0, upward_lift: 5.5, at_caster: true }),
        93 => Some(RadialBlast { radius: 6.5, strength: 17.0, upward_lift: 9.0, at_caster: false }),

        // Paladin: Smite, Charge, Blessed Hammer, Fist of the Heavens
        97 => Some(DirectionalBlast { radius: 4.5, strength: 15.0, upward_lift: 6.0 }),
        107 => Some(DirectionalBlast { radius: 6.5, strength: 22.0, upward_lift: 9.5 }),
        112 => Some(Vortex {
            radius: 7.5,
            swirl_strength: 24.0,
            inward_pull: -6.0,
            upward_lift: 10.0,
            duration_s: 1.4,
            travel_speed: 0.0,
        }),
        121 => Some(RadialBlast { radius: 9.5, strength: 19.0, upward_lift: 10.0, at_caster: false }),

        // Barbarian: Bash, Warcries, Leap, Stun, Leap Attack, Whirlwind, War Cry
        126 => Some(DirectionalBlast { radius: 5.0, strength: 16.5, upward_lift: 7.0 }),
        130 | 138 | 146 | 149 | 155 => {
            Some(RadialBlast { radius: 9.0, strength: 12.0, upward_lift: 4.5, at_caster: true })
        }
        132 => Some(RadialBlast { radius: 11.0, strength: 22.0, upward_lift: 12.0, at_caster: false }),
        139 => Some(DirectionalBlast { radius: 5.0, strength: 13.0, upward_lift: 5.0 }),
        143 => Some(RadialBlast { radius: 13.0, strength: 28.0, upward_lift: 15.0, at_caster: false }),
        151 => Some(Vortex {
            radius: 9.0,
            swirl_strength: 46.0,
            inward_pull: 26.0,
            upward_lift: 28.0,
            duration_s: 0.85,
            travel_speed: 0.0,
        }),
        154 => Some(RadialBlast { radius: 12.5, strength: 26.0, upward_lift: 13.0, at_caster: true }),

        // Druid: Firestorm, Molten Boulder, Fissure, Twister, Shock Wave, Volcano, Tornado, Armageddon, Hurricane
        225 => Some(DirectionalBlast { radius: 7.0, strength: 13.0, upward_lift: 6.0 }),
        229 => Some(DirectionalBlast { radius: 8.0, strength: 23.0, upward_lift: 11.5 }),
        234 => Some(RadialBlast { radius: 9.5, strength: 17.5, upward_lift: 12.0, at_caster: false }),
        240 => Some(Vortex {
            radius: 8.0,
            swirl_strength: 42.0,
            inward_pull: 26.0,
            upward_lift: 32.0,
            duration_s: 1.6,
            travel_speed: 13.0,
        }),
        243 => Some(DirectionalBlast { radius: 9.0, strength: 19.0, upward_lift: 8.0 }),
        244 => Some(RadialBlast { radius: 9.5, strength: 21.0, upward_lift: 15.0, at_caster: false }),
        245 => Some(Vortex {
            radius: 10.5,
            swirl_strength: 54.0,
            inward_pull: 34.0,
            upward_lift: 42.0,
            duration_s: 2.2,
            travel_speed: 15.0,
        }),
        249 => Some(RadialBlast { radius: 10.0, strength: 20.0, upward_lift: 11.0, at_caster: false }),
        250 => Some(Vortex {
            radius: 12.5,
            swirl_strength: 38.0,
            inward_pull: 20.0,
            upward_lift: 24.0,
            duration_s: 2.5,
            travel_speed: 0.0,
        }),

        // Assassin: Fire Blast, Psychic Hammer, Dragon Talon, Traps, Mind Blast, Death Sentry, Phoenix Strike
        251 => Some(RadialBlast { radius: 6.5, strength: 16.0, upward_lift: 9.0, at_caster: false }),
        253 => Some(DirectionalBlast { radius: 5.5, strength: 14.0, upward_lift: 5.0 }),
        255 => Some(DirectionalBlast { radius: 5.0, strength: 16.0, upward_lift: 6.5 }),
        261 | 262 | 271 | 272 => {
            Some(RadialBlast { radius: 6.5, strength: 13.0, upward_lift: 6.0, at_caster: false })
        }
        273 => Some(RadialBlast { radius: 8.5, strength: 19.5, upward_lift: 9.0, at_caster: false }),
        275 => Some(RadialBlast { radius: 7.0, strength: 17.0, upward_lift: 8.5, at_caster: false }),
        276 => Some(RadialBlast { radius: 12.0, strength: 26.0, upward_lift: 14.0, at_caster: false }),
        280 => Some(RadialBlast { radius: 9.0, strength: 19.0, upward_lift: 10.0, at_caster: false }),

        // Warlock skills
        380 => Some(RadialBlast { radius: 10.0, strength: 24.0, upward_lift: 13.0, at_caster: false }),
        388 | 390 | 391 | 392 => {
            Some(DirectionalBlast { radius: 6.5, strength: 15.0, upward_lift: 6.5 })
        }
        393 | 396 | 400 => {
            Some(RadialBlast { radius: 8.5, strength: 18.5, upward_lift: 10.0, at_caster: false })
        }
        394 => Some(RadialBlast { radius: 9.5, strength: 20.0, upward_lift: 10.5, at_caster: true }),
        398 => Some(DirectionalBlast { radius: 9.0, strength: 19.0, upward_lift: 8.5 }),
        399 => Some(RadialBlast { radius: 8.0, strength: 16.5, upward_lift: 8.0, at_caster: false }),
        401 => Some(RadialBlast { radius: 13.0, strength: 29.0, upward_lift: 15.5, at_caster: false }),
        402 => Some(Vortex {
            radius: 10.0,
            swirl_strength: 38.0,
            inward_pull: 28.0,
            upward_lift: 20.0,
            duration_s: 2.2,
            travel_speed: 0.0,
        }),

        _ => None,
    }
}

#[inline]
fn default_skill_impact_delay_s(skill_id: u32) -> f32 {
    match skill_id {
        74 => 0.32,
        132 | 143 => 0.52,
        _ => 0.0,
    }
}

#[inline]
fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        0.0
    } else {
        x.sqrt()
    }
}

#[inline]
fn hypot_xz(dx: f32, dz: f32) -> f32 {
    sqrt_f32(dx * dx + dz * dz)
}

#[inline]
fn safe_normalize_xz(dx: f32, dz: f32) -> [f32; 3] {
    let len_sq = dx * dx + dz * dz;
    if len_sq > 1e-6 && len_sq.is_finite() {
        let inv = 1.0 / sqrt_f32(len_sq);
        [dx * inv, 0.0, dz * inv]
    } else {
        [1.0, 0.0, 0.0]
    }
}

#[inline]
fn leap_flight_land_delay_s(caster_pos: [f32; 3], target_pos: [f32; 3]) -> f32 {
    const WINDUP_S: f32 = 0.20;
    const MIN_AIR_S: f32 = 8.0 / 25.0;
    let dist = hypot_xz(target_pos[0] - caster_pos[0], target_pos[2] - caster_pos[2]);
    let flight = if dist.is_finite() {
        (dist / LEAP_PATH_VELOCITY_HD_S).max(MIN_AIR_S)
    } else {
        MIN_AIR_S
    };
    (WINDUP_S + flight).clamp(WINDUP_S + MIN_AIR_S, 2.0)
}

#[inline]
fn all_finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

// ---------------------------------------------------------------------------
// Fast inline little-endian binary reader (zero Result<String> overhead on hot paths)
// ---------------------------------------------------------------------------

struct FastReader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> FastReader<'a> {
    #[inline(always)]
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }

    #[inline(always)]
    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.i)
    }

    #[inline(always)]
    fn read_u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }

    #[inline(always)]
    fn read_u16(&mut self) -> Option<u16> {
        let end = self.i.checked_add(2)?;
        if end > self.b.len() {
            return None;
        }
        let v = unsafe {
            u16::from_le(core::ptr::read_unaligned(
                self.b.as_ptr().add(self.i) as *const u16
            ))
        };
        self.i = end;
        Some(v)
    }

    #[inline(always)]
    fn read_u32(&mut self) -> Option<u32> {
        let end = self.i.checked_add(4)?;
        if end > self.b.len() {
            return None;
        }
        let v = unsafe {
            u32::from_le(core::ptr::read_unaligned(
                self.b.as_ptr().add(self.i) as *const u32
            ))
        };
        self.i = end;
        Some(v)
    }

    #[inline(always)]
    fn read_u64(&mut self) -> Option<u64> {
        let end = self.i.checked_add(8)?;
        if end > self.b.len() {
            return None;
        }
        let v = unsafe {
            u64::from_le(core::ptr::read_unaligned(
                self.b.as_ptr().add(self.i) as *const u64
            ))
        };
        self.i = end;
        Some(v)
    }

    #[inline(always)]
    fn read_f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.read_u32()?))
    }

    #[inline(always)]
    fn read_raw(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.i.checked_add(len)?;
        if end > self.b.len() {
            return None;
        }
        let s = &self.b[self.i..end];
        self.i = end;
        Some(s)
    }
}

// ---------------------------------------------------------------------------
// Binary Command Batch Writer (reused per tick -> zero heap churn)
// ---------------------------------------------------------------------------

struct CmdBatch {
    buf: Vec<u8>,
    count: u16,
}

#[inline(always)]
unsafe fn write_u16_le(p: *mut u8, v: u16) {
    unsafe { core::ptr::write_unaligned(p as *mut u16, v.to_le()) };
}
#[inline(always)]
unsafe fn write_u32_le(p: *mut u8, v: u32) {
    unsafe { core::ptr::write_unaligned(p as *mut u32, v.to_le()) };
}
#[inline(always)]
unsafe fn write_u64_le(p: *mut u8, v: u64) {
    unsafe { core::ptr::write_unaligned(p as *mut u64, v.to_le()) };
}
#[inline(always)]
unsafe fn write_f32_le(p: *mut u8, v: f32) {
    unsafe { core::ptr::write_unaligned(p as *mut u32, v.to_bits().to_le()) };
}

impl CmdBatch {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(2048);
        buf.push(ABI_VER);
        buf.push(0);
        buf.push(0);
        Self { buf, count: 0 }
    }

    #[inline(always)]
    fn clear(&mut self) {
        self.buf.clear();
        self.buf.push(ABI_VER);
        self.buf.push(0);
        self.buf.push(0);
        self.count = 0;
    }

    #[inline(always)]
    fn finish(&mut self) -> &[u8] {
        let c = self.count.to_le_bytes();
        self.buf[1] = c[0];
        self.buf[2] = c[1];
        &self.buf
    }

    #[inline(always)]
    fn begin_fixed(&mut self, tag: u8, payload_len: usize) -> Option<*mut u8> {
        if self.count == u16::MAX {
            return None;
        }
        self.count += 1;
        let len = self.buf.len();
        self.buf.reserve(1 + payload_len);
        unsafe {
            let p = self.buf.as_mut_ptr().add(len);
            *p = tag;
            self.buf.set_len(len + 1 + payload_len);
            Some(p.add(1))
        }
    }

    fn cmd_set_enabled(&mut self, enabled: bool, intensity: f32) {
        if let Some(p) = self.begin_fixed(CMD_SET_ENABLED, 5) {
            unsafe {
                *p = u8::from(enabled);
                write_f32_le(p.add(1), intensity);
            }
        }
    }

    fn cmd_reset_scene(&mut self) {
        let _ = self.begin_fixed(CMD_RESET_SCENE, 0);
    }

    fn cmd_push_impulse(
        &mut self,
        origin: [f32; 3],
        dir: Option<[f32; 3]>,
        radius: f32,
        strength: f32,
        upward_lift: f32,
        torque: f32,
        ttl_s: f32,
    ) {
        if !all_finite3(origin) || !radius.is_finite() || radius <= 0.0 {
            return;
        }
        if let Some(p) = self.begin_fixed(CMD_PUSH_IMPULSE, 45) {
            let (has_dir, d) = match dir {
                Some(v) => (1u8, v),
                None => (0u8, [0.0, 0.0, 0.0]),
            };
            unsafe {
                write_f32_le(p, origin[0]);
                write_f32_le(p.add(4), origin[1]);
                write_f32_le(p.add(8), origin[2]);
                *p.add(12) = has_dir;
                write_f32_le(p.add(13), d[0]);
                write_f32_le(p.add(17), d[1]);
                write_f32_le(p.add(21), d[2]);
                write_f32_le(p.add(25), radius);
                write_f32_le(p.add(29), strength);
                write_f32_le(p.add(33), upward_lift);
                write_f32_le(p.add(37), torque);
                write_f32_le(p.add(41), ttl_s);
            }
        }
    }

    fn cmd_upsert_vortex(&mut self, v: &TrackedVortex) {
        if let Some(p) = self.begin_fixed(CMD_UPSERT_VORTEX, 68) {
            unsafe {
                write_u64_le(p, v.id);
                write_f32_le(p.add(8), v.origin[0]);
                write_f32_le(p.add(12), v.origin[1]);
                write_f32_le(p.add(16), v.origin[2]);
                write_f32_le(p.add(20), v.velocity[0]);
                write_f32_le(p.add(24), v.velocity[1]);
                write_f32_le(p.add(28), v.velocity[2]);
                write_f32_le(p.add(32), v.radius);
                write_f32_le(p.add(36), v.swirl_strength);
                write_f32_le(p.add(40), v.inward_pull);
                write_f32_le(p.add(44), v.upward_lift);
                write_f32_le(p.add(48), v.remaining_s);
                write_u32_le(p.add(52), v.owner_unit);
                write_u32_le(p.add(56), v.skill_id);
                write_u32_le(p.add(60), v.missile_id);
                write_u32_le(p.add(64), v.server_missile_id);
            }
        }
    }

    fn cmd_remove_vortex(&mut self, id: u64) {
        if let Some(p) = self.begin_fixed(CMD_REMOVE_VORTEX, 8) {
            unsafe { write_u64_le(p, id) };
        }
    }

    fn cmd_record_unit_hit(
        &mut self,
        unit_id: u64,
        unit_pos: [f32; 3],
        unit_facing: f32,
        attacker_pos: Option<[f32; 3]>,
        strength: f32,
    ) {
        if let Some(p) = self.begin_fixed(CMD_RECORD_UNIT_HIT, 41) {
            let (has_att, a) = match attacker_pos {
                Some(v) => (1u8, v),
                None => (0u8, [0.0, 0.0, 0.0]),
            };
            unsafe {
                write_u64_le(p, unit_id);
                write_f32_le(p.add(8), unit_pos[0]);
                write_f32_le(p.add(12), unit_pos[1]);
                write_f32_le(p.add(16), unit_pos[2]);
                write_f32_le(p.add(20), unit_facing);
                *p.add(24) = has_att;
                write_f32_le(p.add(25), a[0]);
                write_f32_le(p.add(29), a[1]);
                write_f32_le(p.add(33), a[2]);
                write_f32_le(p.add(37), strength);
            }
        }
    }

    fn cmd_update_hero_motion(&mut self, pos: [f32; 3], dt: f32) {
        if let Some(p) = self.begin_fixed(CMD_UPDATE_HERO_MOTION, 16) {
            unsafe {
                write_f32_le(p, pos[0]);
                write_f32_le(p.add(4), pos[1]);
                write_f32_le(p.add(8), pos[2]);
                write_f32_le(p.add(12), dt);
            }
        }
    }

    fn cmd_update_caster_pos(&mut self, caster_id: u32, pos: [f32; 3], dt: f32) {
        if let Some(p) = self.begin_fixed(CMD_UPDATE_CASTER_POS, 20) {
            unsafe {
                write_u32_le(p, caster_id);
                write_f32_le(p.add(4), pos[0]);
                write_f32_le(p.add(8), pos[1]);
                write_f32_le(p.add(12), pos[2]);
                write_f32_le(p.add(16), dt);
            }
        }
    }

    fn cmd_corpse_airborne(&mut self, unit_id: u64, impulse_kind: u8, flight_ticks: u16) {
        if let Some(p) = self.begin_fixed(CMD_CORPSE_AIRBORNE, 11) {
            unsafe {
                write_u64_le(p, unit_id);
                *p.add(8) = impulse_kind;
                write_u16_le(p.add(9), flight_ticks);
            }
        }
    }

    fn cmd_corpse_grab(&mut self, corpse_id: u64, caster_id: u32, skill_id: u16, missile_id: u32) {
        if let Some(p) = self.begin_fixed(CMD_CORPSE_GRAB, 18) {
            unsafe {
                write_u64_le(p, corpse_id);
                write_u32_le(p.add(8), caster_id);
                write_u16_le(p.add(12), skill_id);
                write_u32_le(p.add(14), missile_id);
            }
        }
    }

    fn cmd_corpse_launch(
        &mut self,
        corpse_id: u64,
        coord_space: u8,
        origin_x: f32,
        origin_y: f32,
        skill_id: u16,
        radius: f32,
        strength: f32,
        upward_lift: f32,
    ) {
        if let Some(p) = self.begin_fixed(CMD_CORPSE_LAUNCH, 31) {
            unsafe {
                write_u64_le(p, corpse_id);
                *p.add(8) = coord_space;
                write_f32_le(p.add(9), origin_x);
                write_f32_le(p.add(13), origin_y);
                write_u16_le(p.add(17), skill_id);
                write_f32_le(p.add(19), radius);
                write_f32_le(p.add(23), strength);
                write_f32_le(p.add(27), upward_lift);
            }
        }
    }

    fn cmd_corpse_land(&mut self, corpse_id: u64, coord_space: u8, world_x: f32, world_y: f32) {
        if let Some(p) = self.begin_fixed(CMD_CORPSE_LAND, 17) {
            unsafe {
                write_u64_le(p, corpse_id);
                *p.add(8) = coord_space;
                write_f32_le(p.add(9), world_x);
                write_f32_le(p.add(13), world_y);
            }
        }
    }

    fn cmd_corpse_grab_release(&mut self, corpse_id: u64) {
        if let Some(p) = self.begin_fixed(CMD_CORPSE_GRAB_RELEASE, 8) {
            unsafe { write_u64_le(p, corpse_id) };
        }
    }

    fn cmd_patch_config_raw(&mut self, mask: u16, raw_values: &[u8]) {
        if let Some(p) = self.begin_fixed(CMD_PATCH_CONFIG, 2 + raw_values.len()) {
            unsafe {
                write_u16_le(p, mask);
                if !raw_values.is_empty() {
                    core::ptr::copy_nonoverlapping(raw_values.as_ptr(), p.add(2), raw_values.len());
                }
            }
        }
    }

    fn cmd_set_plan_origin(&mut self, ox: f32, oz: f32) {
        if let Some(p) = self.begin_fixed(CMD_SET_PLAN_ORIGIN, 8) {
            unsafe {
                write_f32_le(p, ox);
                write_f32_le(p.add(4), oz);
            }
        }
    }

    fn cmd_remove_ragdoll(&mut self, unit_id: u64) {
        if let Some(p) = self.begin_fixed(CMD_REMOVE_RAGDOLL, 8) {
            unsafe { write_u64_le(p, unit_id) };
        }
    }
}

// ---------------------------------------------------------------------------
// Wasm Mod State (Skill Scheduler, Vortex Tracking, Exclusive Grab & Landing)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ScheduledImpulse {
    remaining_s: f32,
    caster_unit: u32,
    skill_id: u32,
    origin: [f32; 3],
    has_dir: bool,
    dir: [f32; 3],
    radius: f32,
    strength: f32,
    upward_lift: f32,
    torque: f32,
}

#[derive(Clone, Copy)]
struct TrackedVortex {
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
    missile_serial: u64,
    sustained: bool,
    seen_this_tick: bool,
}

#[derive(Clone, Copy)]
struct CasterTrack {
    caster_id: u32,
    pos: [f32; 3],
    vel: [f32; 3],
    last_peer_serial: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GrabOwnerKey {
    caster_id: u32,
    skill_id: u16,
    missile_id: u32,
}

#[derive(Clone, Copy)]
struct GrabEntry {
    corpse_id: u32,
    owner: GrabOwnerKey,
}

#[derive(Clone, Copy)]
struct LandedCorpse {
    corpse_id: u32,
    x: f32,
    y: f32,
}

struct RagdollModState {
    next_vortex_id: u64,
    scheduled: Vec<ScheduledImpulse>,
    vortices: Vec<TrackedVortex>,
    casters: Vec<CasterTrack>,
    grabs: Vec<GrabEntry>,
    landed: Vec<LandedCorpse>,
    cmd: CmdBatch,
    scratch_cmd: CmdBatch,
}

impl RagdollModState {
    fn new() -> Self {
        Self {
            next_vortex_id: 1,
            scheduled: Vec::with_capacity(16),
            vortices: Vec::with_capacity(16),
            casters: Vec::with_capacity(8),
            grabs: Vec::with_capacity(64),
            landed: Vec::with_capacity(64),
            cmd: CmdBatch::new(),
            scratch_cmd: CmdBatch::new(),
        }
    }

    fn reset_scene(&mut self) {
        self.scheduled.clear();
        self.vortices.clear();
        self.casters.clear();
        self.grabs.clear();
        self.landed.clear();
    }

    fn alloc_vortex_id(&mut self) -> u64 {
        let id = self.next_vortex_id;
        self.next_vortex_id = self.next_vortex_id.wrapping_add(1).max(1);
        id
    }

    fn find_caster(&self, caster_id: u32) -> Option<&CasterTrack> {
        self.casters.iter().find(|c| c.caster_id == caster_id)
    }

    fn update_caster(&mut self, caster_id: u32, pos: [f32; 3], dt_safe: f32) -> [f32; 3] {
        if !all_finite3(pos) {
            return [0.0, 0.0, 0.0];
        }
        if let Some(c) = self.casters.iter_mut().find(|c| c.caster_id == caster_id) {
            let rx = (pos[0] - c.pos[0]) / dt_safe;
            let ry = (pos[1] - c.pos[1]) / dt_safe;
            let rz = (pos[2] - c.pos[2]) / dt_safe;
            let speed = sqrt_f32(rx * rx + ry * ry + rz * rz);
            let next_vel = if speed.is_finite() && speed < 45.0 {
                [
                    c.vel[0] + (rx - c.vel[0]) * 0.55,
                    0.0,
                    c.vel[2] + (rz - c.vel[2]) * 0.55,
                ]
            } else {
                [0.0, 0.0, 0.0]
            };
            c.pos = pos;
            c.vel = next_vel;
            next_vel
        } else {
            if self.casters.len() >= MAX_CASTERS {
                self.casters.remove(0);
            }
            self.casters.push(CasterTrack {
                caster_id,
                pos,
                vel: [0.0, 0.0, 0.0],
                last_peer_serial: 0,
            });
            [0.0, 0.0, 0.0]
        }
    }

    fn check_peer_cast_dedup(&mut self, caster_id: u32, serial: u32) -> bool {
        if serial == 0 {
            return true;
        }
        if let Some(c) = self.casters.iter_mut().find(|c| c.caster_id == caster_id) {
            if c.last_peer_serial == serial {
                return false;
            }
            c.last_peer_serial = serial;
            return true;
        }
        if self.casters.len() >= MAX_CASTERS {
            self.casters.remove(0);
        }
        self.casters.push(CasterTrack {
            caster_id,
            pos: [0.0, 0.0, 0.0],
            vel: [0.0, 0.0, 0.0],
            last_peer_serial: serial,
        });
        true
    }

    fn handle_skill_cast(
        &mut self,
        skill_id: u32,
        caster_unit: u32,
        peer_serial: u32,
        caster_pos: [f32; 3],
        target_pos: [f32; 3],
        delay_override_s: f32,
    ) {
        if !all_finite3(caster_pos) || !all_finite3(target_pos) {
            return;
        }
        if peer_serial != 0 && !self.check_peer_cast_dedup(caster_unit, peer_serial) {
            return;
        }
        if caster_unit != 0 {
            if let Some(c) = self.casters.iter_mut().find(|c| c.caster_id == caster_unit) {
                c.pos = caster_pos;
            } else if self.casters.len() < MAX_CASTERS {
                self.casters.push(CasterTrack {
                    caster_id: caster_unit,
                    pos: caster_pos,
                    vel: [0.0, 0.0, 0.0],
                    last_peer_serial: peer_serial,
                });
            }
        }
        let Some(spec) = skill_physics_spec(skill_id) else {
            return;
        };
        let delay_s = if delay_override_s.is_finite() && delay_override_s >= 0.0 {
            delay_override_s
        } else if matches!(skill_id, 132 | 143) {
            let base = leap_flight_land_delay_s(caster_pos, target_pos);
            if delay_override_s < -1.5 {
                base + 0.08
            } else {
                base
            }
        } else {
            default_skill_impact_delay_s(skill_id)
        };

        match spec {
            SkillSpec::RadialBlast {
                radius,
                strength,
                upward_lift,
                at_caster,
            } => {
                let origin = if at_caster { caster_pos } else { target_pos };
                let torque = strength * 0.45;
                if delay_s > 0.0 {
                    if matches!(skill_id, 132 | 143) && caster_unit != 0 {
                        self.scheduled.retain(|s| {
                            !(s.caster_unit == caster_unit && matches!(s.skill_id, 132 | 143))
                        });
                    }
                    if self.scheduled.len() < MAX_SCHEDULED {
                        self.scheduled.push(ScheduledImpulse {
                            remaining_s: delay_s,
                            caster_unit,
                            skill_id,
                            origin,
                            has_dir: false,
                            dir: [0.0, 0.0, 0.0],
                            radius,
                            strength,
                            upward_lift,
                            torque,
                        });
                    }
                } else {
                    self.cmd.cmd_push_impulse(
                        origin,
                        None,
                        radius,
                        strength,
                        upward_lift,
                        torque,
                        0.0,
                    );
                }
            }
            SkillSpec::DirectionalBlast {
                radius,
                strength,
                upward_lift,
            } => {
                let dir = safe_normalize_xz(
                    target_pos[0] - caster_pos[0],
                    target_pos[2] - caster_pos[2],
                );
                let torque = strength * 0.5;
                if delay_s > 0.0 {
                    if self.scheduled.len() < MAX_SCHEDULED {
                        self.scheduled.push(ScheduledImpulse {
                            remaining_s: delay_s,
                            caster_unit,
                            skill_id,
                            origin: target_pos,
                            has_dir: true,
                            dir,
                            radius,
                            strength,
                            upward_lift,
                            torque,
                        });
                    }
                } else {
                    self.cmd.cmd_push_impulse(
                        target_pos,
                        Some(dir),
                        radius,
                        strength,
                        upward_lift,
                        torque,
                        0.0,
                    );
                }
            }
            SkillSpec::Vortex {
                radius,
                swirl_strength,
                inward_pull,
                upward_lift,
                duration_s,
                travel_speed,
            } => {
                let dir = safe_normalize_xz(
                    target_pos[0] - caster_pos[0],
                    target_pos[2] - caster_pos[2],
                );
                let vel = if travel_speed > 0.0 {
                    [dir[0] * travel_speed, 0.0, dir[2] * travel_speed]
                } else {
                    [0.0, 0.0, 0.0]
                };
                let owner_unit = if travel_speed == 0.0 { caster_unit } else { 0 };
                // Refresh existing caster-anchored vortex for same (owner_unit, skill_id).
                if owner_unit != 0 {
                    if let Some(existing) = self.vortices.iter_mut().find(|v| {
                        v.missile_id == 0
                            && v.owner_unit == owner_unit
                            && v.skill_id == skill_id
                    }) {
                        existing.origin = caster_pos;
                        existing.velocity = vel;
                        existing.radius = radius;
                        existing.swirl_strength = swirl_strength;
                        existing.inward_pull = inward_pull;
                        existing.upward_lift = upward_lift;
                        if duration_s > existing.remaining_s {
                            existing.remaining_s = duration_s;
                        }
                        let copy = *existing;
                        self.cmd.cmd_upsert_vortex(&copy);
                        return;
                    }
                }
                if self.vortices.len() >= MAX_VORTICES {
                    let dropped = self.vortices.remove(0);
                    self.cmd.cmd_remove_vortex(dropped.id);
                }
                let id = self.alloc_vortex_id();
                let v = TrackedVortex {
                    id,
                    origin: caster_pos,
                    velocity: vel,
                    radius,
                    swirl_strength,
                    inward_pull,
                    upward_lift,
                    remaining_s: duration_s,
                    owner_unit,
                    skill_id,
                    missile_id: 0,
                    server_missile_id: 0,
                    missile_serial: 0,
                    sustained: false,
                    seen_this_tick: true,
                };
                self.vortices.push(v);
                self.cmd.cmd_upsert_vortex(&v);
            }
        }
    }

    fn handle_leap_landing(&mut self, skill_id: u32, caster_unit: u32, landing_pos: [f32; 3]) {
        if !matches!(skill_id, 132 | 143) || !all_finite3(landing_pos) {
            return;
        }
        if caster_unit != 0 {
            self.scheduled.retain(|s| {
                !(s.caster_unit == caster_unit && matches!(s.skill_id, 132 | 143))
            });
        }
        let Some(SkillSpec::RadialBlast {
            radius,
            strength,
            upward_lift,
            ..
        }) = skill_physics_spec(skill_id)
        else {
            return;
        };
        self.cmd.cmd_push_impulse(
            landing_pos,
            None,
            radius,
            strength,
            upward_lift,
            strength * 0.45,
            0.0,
        );
    }

    fn handle_clear_sustained_vortex(&mut self, owner_unit: u32, skill_id: u32) {
        let mut idx = 0;
        while idx < self.vortices.len() {
            let v = &self.vortices[idx];
            if v.missile_id == 0 && v.owner_unit == owner_unit && v.skill_id == skill_id {
                let removed = self.vortices.swap_remove(idx);
                self.cmd.cmd_remove_vortex(removed.id);
            } else {
                idx += 1;
            }
        }
    }

    fn sync_sustained_vortex(&mut self, owner_unit: u32, skill_id: u32, pos: [f32; 3]) {
        if !all_finite3(pos) {
            return;
        }
        let caster_vel = self
            .find_caster(owner_unit)
            .map_or([0.0, 0.0, 0.0], |c| c.vel);
        if let Some(existing) = self.vortices.iter_mut().find(|v| {
            v.missile_id == 0 && v.owner_unit == owner_unit && v.skill_id == skill_id
        }) {
            existing.origin = pos;
            existing.velocity = caster_vel;
            if existing.remaining_s < SUSTAINED_VORTEX_KEEPALIVE_S {
                existing.remaining_s = SUSTAINED_VORTEX_KEEPALIVE_S;
            }
            existing.sustained = true;
            existing.seen_this_tick = true;
            let copy = *existing;
            self.cmd.cmd_upsert_vortex(&copy);
            return;
        }
        let Some(SkillSpec::Vortex {
            radius,
            swirl_strength,
            inward_pull,
            upward_lift,
            travel_speed,
            ..
        }) = skill_physics_spec(skill_id)
        else {
            return;
        };
        if travel_speed != 0.0 {
            return;
        }
        if self.vortices.len() >= MAX_VORTICES {
            let dropped = self.vortices.remove(0);
            self.cmd.cmd_remove_vortex(dropped.id);
        }
        let id = self.alloc_vortex_id();
        let v = TrackedVortex {
            id,
            origin: pos,
            velocity: caster_vel,
            radius,
            swirl_strength,
            inward_pull,
            upward_lift,
            remaining_s: SUSTAINED_VORTEX_KEEPALIVE_S,
            owner_unit,
            skill_id,
            missile_id: 0,
            server_missile_id: 0,
            missile_serial: 0,
            sustained: true,
            seen_this_tick: true,
        };
        self.vortices.push(v);
        self.cmd.cmd_upsert_vortex(&v);
    }

    fn sync_missile_vortex(
        &mut self,
        serial: u64,
        caster_id: u32,
        skill_id: u32,
        pos: [f32; 3],
        dt_safe: f32,
    ) {
        if !all_finite3(pos) {
            return;
        }
        let Some(SkillSpec::Vortex {
            radius,
            swirl_strength,
            inward_pull,
            upward_lift,
            ..
        }) = skill_physics_spec(skill_id)
        else {
            return;
        };
        let missile_id = ((serial & 0xFFFF_FFFF) as u32).max(1);
        if let Some(existing) = self
            .vortices
            .iter_mut()
            .find(|v| v.missile_serial == serial && serial != 0)
        {
            let rx = (pos[0] - existing.origin[0]) / dt_safe;
            let ry = (pos[1] - existing.origin[1]) / dt_safe;
            let rz = (pos[2] - existing.origin[2]) / dt_safe;
            let speed = sqrt_f32(rx * rx + ry * ry + rz * rz);
            let prev = existing.velocity;
            let prev_sq = prev[0] * prev[0] + prev[2] * prev[2];
            let smooth = if speed.is_finite() && speed < 80.0 {
                if prev_sq > 1e-4 {
                    [prev[0] + (rx - prev[0]) * 0.5, 0.0, prev[2] + (rz - prev[2]) * 0.5]
                } else {
                    [rx, 0.0, rz]
                }
            } else {
                prev
            };
            existing.origin = pos;
            existing.velocity = smooth;
            existing.radius = radius;
            existing.swirl_strength = swirl_strength;
            existing.inward_pull = inward_pull;
            existing.upward_lift = upward_lift;
            existing.remaining_s = SUSTAINED_VORTEX_KEEPALIVE_S;
            if caster_id != 0 {
                existing.owner_unit = caster_id;
            }
            existing.missile_id = missile_id;
            existing.seen_this_tick = true;
            let copy = *existing;
            self.cmd.cmd_upsert_vortex(&copy);
            return;
        }
        if self.vortices.len() >= MAX_VORTICES {
            let dropped = self.vortices.remove(0);
            self.cmd.cmd_remove_vortex(dropped.id);
        }
        let id = self.alloc_vortex_id();
        let v = TrackedVortex {
            id,
            origin: pos,
            velocity: [0.0, 0.0, 0.0],
            radius,
            swirl_strength,
            inward_pull,
            upward_lift,
            remaining_s: SUSTAINED_VORTEX_KEEPALIVE_S,
            owner_unit: caster_id,
            skill_id,
            missile_id,
            server_missile_id: 0,
            missile_serial: serial,
            sustained: false,
            seen_this_tick: true,
        };
        self.vortices.push(v);
        self.cmd.cmd_upsert_vortex(&v);
    }

    fn advance_frame(&mut self, dt_raw: f32) {
        if !dt_raw.is_finite() || dt_raw <= 0.0 {
            return;
        }
        let dt = dt_raw.min(0.05);

        // 1. Fire scheduled action-frame / leap-touchdown impulses whose countdown reached zero.
        let mut idx = 0;
        while idx < self.scheduled.len() {
            self.scheduled[idx].remaining_s -= dt;
            if self.scheduled[idx].remaining_s <= 0.0 {
                let s = self.scheduled.swap_remove(idx);
                self.cmd.cmd_push_impulse(
                    s.origin,
                    s.has_dir.then_some(s.dir),
                    s.radius,
                    s.strength,
                    s.upward_lift,
                    s.torque,
                    0.0,
                );
            } else {
                idx += 1;
            }
        }

        // 2. Retire disappeared sustained / live missile vortices and expired cast vortices.
        let mut vidx = 0;
        while vidx < self.vortices.len() {
            let remove = {
                let v = &mut self.vortices[vidx];
                if (v.sustained || v.missile_serial != 0) && !v.seen_this_tick {
                    true
                } else {
                    if v.owner_unit == 0 && v.missile_serial == 0 {
                        v.origin[0] += v.velocity[0] * dt;
                        v.origin[1] += v.velocity[1] * dt;
                        v.origin[2] += v.velocity[2] * dt;
                    }
                    v.remaining_s -= dt;
                    v.remaining_s <= 0.0
                }
            };
            if remove {
                let removed = self.vortices.swap_remove(vidx);
                self.cmd.cmd_remove_vortex(removed.id);
            } else {
                vidx += 1;
            }
        }
    }

    /// Processes a canonical binary `0xEC` S2C payload and emits host commands via `"mod:physics.cmd"`.
    fn handle_0xec_s2c(&mut self, payload: &[u8]) {
        let Some(&subop) = payload.first() else {
            log_warn("ignored empty 0xEC ragdoll payload");
            return;
        };
        self.scratch_cmd.clear();
        match (subop, payload.len()) {
            // 0x01 (8B): CorpseAirborne
            (SUBOP_CORPSE_AIRBORNE_OR_GRAB, 8) => {
                let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let impulse_kind = payload[5];
                if !(1..=3).contains(&impulse_kind) {
                    log_warn("ignored 0xEC CorpseAirborne with invalid impulse_kind");
                    return;
                }
                let flight_ticks = u16::from_le_bytes([payload[6], payload[7]]);
                self.scratch_cmd
                    .cmd_corpse_airborne(u64::from(unit_id), impulse_kind, flight_ticks);
            }
            // 0x01 (15B): CorpseGrab (exclusive grab ownership!)
            (SUBOP_CORPSE_AIRBORNE_OR_GRAB, 15) => {
                let corpse_id =
                    u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let caster_id =
                    u32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
                let skill_id = u16::from_le_bytes([payload[9], payload[10]]);
                let missile_id =
                    u32::from_le_bytes([payload[11], payload[12], payload[13], payload[14]]);
                let owner = GrabOwnerKey {
                    caster_id,
                    skill_id,
                    missile_id,
                };
                // Enforce exclusive grab lock: ignore competing grab attempts from another owner.
                if let Some(existing) = self.grabs.iter().find(|g| g.corpse_id == corpse_id) {
                    if existing.owner != owner {
                        return;
                    }
                } else {
                    if self.grabs.len() >= MAX_GRAB_ENTRIES {
                        self.grabs.remove(0);
                    }
                    self.grabs.push(GrabEntry { corpse_id, owner });
                }

                // Bridge server missile ID onto an unbound live Tornado/Twister missile vortex
                // when present so the corpse rides the exact live funnel trajectory.
                if missile_id != 0 {
                    let skill_u32 = u32::from(skill_id);
                    let already_matched = self.vortices.iter().any(|v| {
                        v.skill_id == skill_u32
                            && (v.missile_id == missile_id || v.server_missile_id == missile_id)
                    });
                    if !already_matched {
                        if let Some(v) = self.vortices.iter_mut().find(|v| {
                            v.missile_id != 0
                                && v.server_missile_id == 0
                                && v.skill_id == skill_u32
                                && (caster_id == 0
                                    || v.owner_unit == 0
                                    || v.owner_unit == caster_id)
                        }) {
                            v.server_missile_id = missile_id;
                            let copy = *v;
                            self.scratch_cmd.cmd_upsert_vortex(&copy);
                        }
                    }
                }

                self.scratch_cmd.cmd_corpse_grab(
                    u64::from(corpse_id),
                    caster_id,
                    skill_id,
                    missile_id,
                );
            }
            // 0x02 (13B): CorpseLanded (integer act subtile)
            (SUBOP_CORPSE_LANDED_OR_LAUNCH, 13) => {
                let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let x = i32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]) as f32;
                let y =
                    i32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]) as f32;
                self.release_grab_entry(unit_id);
                self.record_landed(unit_id, x, y);
                self.scratch_cmd
                    .cmd_corpse_land(u64::from(unit_id), COORD_SPACE_ACT_SUBTILE, x, y);
            }
            // 0x02 (15B): CorpseLaunch (float act subtile + skill_id)
            (SUBOP_CORPSE_LANDED_OR_LAUNCH, 15) => {
                let corpse_id =
                    u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let origin_x =
                    f32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
                let origin_y =
                    f32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
                let skill_id = u16::from_le_bytes([payload[13], payload[14]]);
                if !origin_x.is_finite() || !origin_y.is_finite() {
                    log_warn("ignored 0xEC CorpseLaunch with non-finite coordinates");
                    return;
                }
                self.release_grab_entry(corpse_id);
                let (radius, strength, upward_lift) = match skill_physics_spec(u32::from(skill_id))
                {
                    Some(SkillSpec::RadialBlast {
                        radius,
                        strength,
                        upward_lift,
                        ..
                    })
                    | Some(SkillSpec::DirectionalBlast {
                        radius,
                        strength,
                        upward_lift,
                    }) => (radius, strength, upward_lift),
                    _ => (16.0, 28.0, 14.0),
                };
                self.scratch_cmd.cmd_corpse_launch(
                    u64::from(corpse_id),
                    COORD_SPACE_ACT_SUBTILE,
                    origin_x,
                    origin_y,
                    skill_id,
                    radius,
                    strength,
                    upward_lift,
                );
            }
            // 0x03 (13B): CorpseLand (float act subtile)
            (SUBOP_CORPSE_LAND_OR_REQ, 13) => {
                let corpse_id =
                    u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let target_x =
                    f32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
                let target_y =
                    f32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
                if !target_x.is_finite() || !target_y.is_finite() {
                    log_warn("ignored 0xEC CorpseLand with non-finite coordinates");
                    return;
                }
                self.release_grab_entry(corpse_id);
                self.record_landed(corpse_id, target_x, target_y);
                self.scratch_cmd.cmd_corpse_land(
                    u64::from(corpse_id),
                    COORD_SPACE_ACT_SUBTILE,
                    target_x,
                    target_y,
                );
            }
            // 0x04 (5B): GrabRelease (unconditional release for corpse_id)
            (SUBOP_GRAB_RELEASE_OR_REQ_F32, 5) => {
                let corpse_id =
                    u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                self.release_grab_entry(corpse_id);
                self.scratch_cmd.cmd_corpse_grab_release(u64::from(corpse_id));
            }
            // 0x04 (9B): GrabRelease scoped to caster_id (0 = any caster)
            (SUBOP_GRAB_RELEASE_OR_REQ_F32, 9) => {
                let corpse_id =
                    u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let caster_id =
                    u32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
                if caster_id != 0 {
                    if let Some(existing) = self.grabs.iter().find(|g| g.corpse_id == corpse_id) {
                        if existing.owner.caster_id != caster_id {
                            return;
                        }
                    }
                }
                self.release_grab_entry(corpse_id);
                self.scratch_cmd.cmd_corpse_grab_release(u64::from(corpse_id));
            }
            _ => {
                log_warn("ignored unsupported or malformed 0xEC ragdoll payload");
                return;
            }
        }
        let bytes = self.scratch_cmd.finish();
        flush_host_commands(bytes);
    }

    #[inline]
    fn release_grab_entry(&mut self, corpse_id: u32) {
        self.grabs.retain(|g| g.corpse_id != corpse_id);
    }

    fn record_landed(&mut self, corpse_id: u32, x: f32, y: f32) {
        if let Some(slot) = self.landed.iter_mut().find(|l| l.corpse_id == corpse_id) {
            slot.x = x;
            slot.y = y;
            return;
        }
        if self.landed.len() >= MAX_LANDED_ENTRIES {
            self.landed.remove(0);
        }
        self.landed.push(LandedCorpse { corpse_id, x, y });
    }

    fn prune_removed_unit(&mut self, unit_id: u32) {
        self.grabs.retain(|g| g.corpse_id != unit_id);
        self.landed.retain(|l| l.corpse_id != unit_id);
        self.scratch_cmd.clear();
        self.scratch_cmd.cmd_remove_ragdoll(u64::from(unit_id));
        flush_host_commands(self.scratch_cmd.finish());
    }
}

static mut MOD_STATE: Option<RagdollModState> = None;

fn with_state<R>(f: impl FnOnce(&mut RagdollModState) -> R) -> R {
    // Core Wasm guest execution is single-threaded.
    unsafe {
        let slot = &raw mut MOD_STATE;
        if (*slot).is_none() {
            *slot = Some(RagdollModState::new());
        }
        f((*slot).as_mut().unwrap_unchecked())
    }
}

fn return_mutated(mut bytes: Vec<u8>) -> i64 {
    if bytes.capacity() != bytes.len() {
        bytes.shrink_to_fit();
    }
    let len = bytes.len() as u32;
    let ptr = bytes.as_mut_ptr() as u32;
    core::mem::forget(bytes);
    let low = len & 0x7FFF_FFFF;
    (((ptr as u64) << 32) | (low as u64)) as i64
}

// ---------------------------------------------------------------------------
// Inbound Binary Event Batch Handler (`physics.events`)
// ---------------------------------------------------------------------------

fn handle_physics_events_batch(input: &[u8]) -> Option<Vec<u8>> {
    with_state(|st| {
        st.cmd.clear();
        let mut r = FastReader::new(input);
        let ver = r.read_u8()?;
        if ver != ABI_VER {
            return None;
        }
        let count = usize::from(r.read_u16()?);
        for _ in 0..count {
            let tag = r.read_u8()?;
            match tag {
                EVT_SCENE_RESET => {
                    st.reset_scene();
                    st.cmd.cmd_reset_scene();
                }
                EVT_FRAME_TICK => {
                    let dt = r.read_f32()?;
                    let dt_safe = if dt.is_finite() && dt > 1e-4 {
                        dt.min(0.1)
                    } else {
                        1.0 / 60.0
                    };
                    let flags = r.read_u8()?;
                    if (flags & 1) != 0 {
                        let hx = r.read_f32()?;
                        let hy = r.read_f32()?;
                        let hz = r.read_f32()?;
                        st.cmd.cmd_update_hero_motion([hx, hy, hz], dt);
                    }
                    if (flags & 2) != 0 {
                        let ox = r.read_f32()?;
                        let oz = r.read_f32()?;
                        st.cmd.cmd_set_plan_origin(ox, oz);
                    }

                    // Mark existing sustained/missile vortices unseen before processing frame snapshot.
                    for v in &mut st.vortices {
                        v.seen_this_tick = false;
                    }

                    let caster_count = usize::from(r.read_u16()?);
                    for _ in 0..caster_count {
                        let cid = r.read_u32()?;
                        let x = r.read_f32()?;
                        let y = r.read_f32()?;
                        let z = r.read_f32()?;
                        let _ = st.update_caster(cid, [x, y, z], dt_safe);
                        st.cmd.cmd_update_caster_pos(cid, [x, y, z], dt);
                    }

                    let sustained_count = usize::from(r.read_u16()?);
                    for _ in 0..sustained_count {
                        let cid = r.read_u32()?;
                        let skill_id = r.read_u32()?;
                        let x = r.read_f32()?;
                        let y = r.read_f32()?;
                        let z = r.read_f32()?;
                        st.sync_sustained_vortex(cid, skill_id, [x, y, z]);
                    }

                    let missile_count = usize::from(r.read_u16()?);
                    for _ in 0..missile_count {
                        let serial = r.read_u64()?;
                        let cid = r.read_u32()?;
                        let skill_id = r.read_u32()?;
                        let x = r.read_f32()?;
                        let y = r.read_f32()?;
                        let z = r.read_f32()?;
                        st.sync_missile_vortex(serial, cid, skill_id, [x, y, z], dt_safe);
                    }

                    let peer_cast_count = usize::from(r.read_u16()?);
                    for _ in 0..peer_cast_count {
                        let cid = r.read_u32()?;
                        let serial = r.read_u32()?;
                        let skill_id = r.read_u32()?;
                        let cx = r.read_f32()?;
                        let cy = r.read_f32()?;
                        let cz = r.read_f32()?;
                        let tx = r.read_f32()?;
                        let ty = r.read_f32()?;
                        let tz = r.read_f32()?;
                        st.handle_skill_cast(
                            skill_id,
                            cid,
                            serial,
                            [cx, cy, cz],
                            [tx, ty, tz],
                            -1.0,
                        );
                    }

                    st.advance_frame(dt);
                }
                EVT_SKILL_CAST => {
                    let skill_id = r.read_u32()?;
                    let caster_unit = r.read_u32()?;
                    let peer_serial = r.read_u32()?;
                    let cx = r.read_f32()?;
                    let cy = r.read_f32()?;
                    let cz = r.read_f32()?;
                    let tx = r.read_f32()?;
                    let ty = r.read_f32()?;
                    let tz = r.read_f32()?;
                    let delay_override_s = r.read_f32()?;
                    st.handle_skill_cast(
                        skill_id,
                        caster_unit,
                        peer_serial,
                        [cx, cy, cz],
                        [tx, ty, tz],
                        delay_override_s,
                    );
                }
                EVT_LEAP_LANDING => {
                    let skill_id = r.read_u32()?;
                    let caster_unit = r.read_u32()?;
                    let lx = r.read_f32()?;
                    let ly = r.read_f32()?;
                    let lz = r.read_f32()?;
                    st.handle_leap_landing(skill_id, caster_unit, [lx, ly, lz]);
                }
                EVT_UNIT_HIT => {
                    let unit_id = r.read_u64()?;
                    let ux = r.read_f32()?;
                    let uy = r.read_f32()?;
                    let uz = r.read_f32()?;
                    let facing = r.read_f32()?;
                    let has_att = r.read_u8()?;
                    let ax = r.read_f32()?;
                    let ay = r.read_f32()?;
                    let az = r.read_f32()?;
                    let strength = r.read_f32()?;
                    st.cmd.cmd_record_unit_hit(
                        unit_id,
                        [ux, uy, uz],
                        facing,
                        (has_att != 0).then_some([ax, ay, az]),
                        strength,
                    );
                }
                EVT_CONFIG_PATCH => {
                    let mask = r.read_u16()?;
                    let bit_count = (mask & 0x07FF).count_ones() as usize;
                    let raw = r.read_raw(bit_count * 4)?;
                    st.cmd.cmd_patch_config_raw(mask, raw);
                }
                EVT_CLEAR_SUSTAINED_VORTEX => {
                    let owner_unit = r.read_u32()?;
                    let skill_id = r.read_u32()?;
                    st.handle_clear_sustained_vortex(owner_unit, skill_id);
                }
                EVT_CORPSES_SETTLED => {
                    let settled_count = usize::from(r.read_u16()?);
                    for _ in 0..settled_count {
                        let corpse_id = r.read_u32()?;
                        let act_subtile_x = r.read_f32()?;
                        let act_subtile_y = r.read_f32()?;
                        if corpse_id == 0
                            || !act_subtile_x.is_finite()
                            || !act_subtile_y.is_finite()
                        {
                            continue;
                        }
                        st.release_grab_entry(corpse_id);
                        let mut payload = [0u8; 15];
                        payload[0] = SUBOP_GRAB_RELEASE_OR_REQ_F32;
                        payload[1..5].copy_from_slice(&corpse_id.to_le_bytes());
                        payload[5..9].copy_from_slice(&act_subtile_x.to_le_bytes());
                        payload[9..13].copy_from_slice(&act_subtile_y.to_le_bytes());
                        payload[13..15].copy_from_slice(&0u16.to_le_bytes());
                        let _ = send_mod_message(ModNetTarget::Server, &payload, 0);
                    }
                }
                _ => return None,
            }
        }
        if r.remaining() != 0 {
            return None;
        }
        Some(st.cmd.finish().to_vec())
    })
}

// ---------------------------------------------------------------------------
// Inter-Mod Binary Hook Handlers (`mod:physics.*`, zero JSON on hot path)
// ---------------------------------------------------------------------------

fn handle_mod_impulse_bin(input: &[u8]) -> i64 {
    let mut r = FastReader::new(input);
    let Some(ver) = r.read_u8() else { return -2 };
    if ver != ABI_VER {
        return -2;
    }
    let (Some(ox), Some(oy), Some(oz)) = (r.read_f32(), r.read_f32(), r.read_f32()) else {
        return -2;
    };
    let Some(has_dir) = r.read_u8() else { return -2 };
    let (Some(dx), Some(dy), Some(dz)) = (r.read_f32(), r.read_f32(), r.read_f32()) else {
        return -2;
    };
    let (Some(radius), Some(strength), Some(lift), Some(torque), Some(ttl_s)) = (
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
    ) else {
        return -2;
    };
    with_state(|st| {
        st.scratch_cmd.clear();
        st.scratch_cmd.cmd_push_impulse(
            [ox, oy, oz],
            (has_dir != 0).then_some([dx, dy, dz]),
            radius,
            strength,
            lift,
            torque,
            ttl_s,
        );
        flush_host_commands(st.scratch_cmd.finish());
    });
    0
}

fn handle_mod_vortex_bin(input: &[u8]) -> i64 {
    let mut r = FastReader::new(input);
    let Some(ver) = r.read_u8() else { return -2 };
    if ver != ABI_VER {
        return -2;
    }
    let Some(raw_id) = r.read_u64() else { return -2 };
    let (Some(ox), Some(oy), Some(oz)) = (r.read_f32(), r.read_f32(), r.read_f32()) else {
        return -2;
    };
    let (Some(vx), Some(vy), Some(vz)) = (r.read_f32(), r.read_f32(), r.read_f32()) else {
        return -2;
    };
    let (Some(radius), Some(swirl), Some(inward), Some(lift), Some(rem)) = (
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
        r.read_f32(),
    ) else {
        return -2;
    };
    let (Some(owner_unit), Some(skill_id), Some(missile_id), Some(server_missile_id)) =
        (r.read_u32(), r.read_u32(), r.read_u32(), r.read_u32())
    else {
        return -2;
    };
    with_state(|st| {
        let id = if raw_id != 0 { raw_id } else { st.alloc_vortex_id() };
        let v = TrackedVortex {
            id,
            origin: [ox, oy, oz],
            velocity: [vx, vy, vz],
            radius,
            swirl_strength: swirl,
            inward_pull: inward,
            upward_lift: lift,
            remaining_s: rem,
            owner_unit,
            skill_id,
            missile_id,
            server_missile_id,
            missile_serial: 0,
            sustained: false,
            seen_this_tick: true,
        };
        if let Some(existing) = st.vortices.iter_mut().find(|x| x.id == id) {
            *existing = v;
        } else {
            if st.vortices.len() >= MAX_VORTICES {
                let dropped = st.vortices.remove(0);
                st.scratch_cmd.clear();
                st.scratch_cmd.cmd_remove_vortex(dropped.id);
                flush_host_commands(st.scratch_cmd.finish());
            }
            st.vortices.push(v);
        }
        st.scratch_cmd.clear();
        st.scratch_cmd.cmd_upsert_vortex(&v);
        flush_host_commands(st.scratch_cmd.finish());
    });
    0
}

fn handle_mod_config_bin(input: &[u8]) -> i64 {
    let mut r = FastReader::new(input);
    let Some(ver) = r.read_u8() else { return -2 };
    if ver != ABI_VER {
        return -2;
    }
    let Some(mask) = r.read_u16() else { return -2 };
    let bit_count = (mask & 0x07FF).count_ones() as usize;
    let Some(raw) = r.read_raw(bit_count * 4) else {
        return -2;
    };
    with_state(|st| {
        st.scratch_cmd.clear();
        st.scratch_cmd.cmd_patch_config_raw(mask, raw);
        flush_host_commands(st.scratch_cmd.finish());
    });
    0
}

fn handle_mod_corpse_landing_bin(input: &[u8]) -> i64 {
    let mut r = FastReader::new(input);
    let Some(ver) = r.read_u8() else { return -2 };
    if ver != ABI_VER {
        return -2;
    }
    let Some(unit_id) = r.read_u64() else { return -2 };
    let (Some(wx), Some(wy)) = (r.read_f32(), r.read_f32()) else {
        return -2;
    };
    if !wx.is_finite() || !wy.is_finite() {
        return -2;
    }
    with_state(|st| {
        let uid32 = (unit_id & 0xFFFF_FFFF) as u32;
        st.release_grab_entry(uid32);
        st.record_landed(uid32, wx, wy);
        st.scratch_cmd.clear();
        st.scratch_cmd
            .cmd_corpse_land(unit_id, COORD_SPACE_PLAN_HD, wx, wy);
        flush_host_commands(st.scratch_cmd.finish());
    });
    0
}

// ---------------------------------------------------------------------------
// Core Wasm ABI Entrypoints (`d2r-mod-sdk` + `d2r_mod_invoke`)
// ---------------------------------------------------------------------------

fn init(app: &mut ModApp) {
    log_info("ragdoll-physics wasm mod initializing (binary ABI v1, Idea by 4Spartah)");

    // Pre-initialize reusable state buffers during init so hot-path ticks pay zero cold setup cost.
    with_state(|st| {
        st.reset_scene();
    });

    let _ = host_register_hook(HOOK_PHYSICS_EVENTS, HookPhase::After, 0, CB_PHYSICS_EVENTS);
    let _ = host_register_hook(HOOK_WORLD_ENTER, HookPhase::After, 0, CB_WORLD_ENTER);
    let _ = host_register_hook(HOOK_WORLD_LEAVE, HookPhase::After, 0, CB_WORLD_LEAVE);
    let _ = host_register_hook(HOOK_MOD_IMPULSE, HookPhase::After, 0, CB_MOD_IMPULSE);
    let _ = host_register_hook(HOOK_MOD_VORTEX, HookPhase::After, 0, CB_MOD_VORTEX);
    let _ = host_register_hook(HOOK_MOD_CONFIG, HookPhase::After, 0, CB_MOD_CONFIG);
    let _ = host_register_hook(
        HOOK_MOD_CORPSE_LANDING,
        HookPhase::After,
        0,
        CB_MOD_CORPSE_LANDING,
    );

    // Subscribe to dynamic 0xEC binary channel (CorpseAirborne, CorpseGrab, CorpseLaunch,
    // CorpseLanded, CorpseLand, GrabRelease).
    app.on_net_message(|_sender_id, _channel_id, payload| {
        with_state(|st| st.handle_0xec_s2c(payload));
    });

    // Prune corpse grab/landing retention entries when a monster unit despawns (S2C 0x0A).
    app.on_s2c_remove_unit(|_ctx, pkt| {
        if pkt.unit_type == 1 {
            with_state(|st| st.prune_removed_unit(pkt.unit_id));
        }
        PacketVerdict::Allow
    });

    // Enable the native GR2 skeleton physics solver with default intensity 1.0.
    let mut w = BinWriter::with_capacity(9);
    w.write_u8(ABI_VER);
    w.write_u16(1);
    w.write_u8(CMD_SET_ENABLED);
    w.write_u8(1);
    w.write_f32(1.0);
    flush_host_commands(w.as_slice());
}

fn shutdown(_app: &mut ModApp) {
    with_state(|st| {
        st.reset_scene();
        st.scratch_cmd.clear();
        st.scratch_cmd.cmd_set_enabled(false, 0.0);
        flush_host_commands(st.scratch_cmd.finish());
    });
    log_info("ragdoll-physics wasm mod shutting down");
}

#[unsafe(no_mangle)]
pub extern "C" fn d2r_mod_invoke(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64 {
    let slice = if payload_ptr > 0 && payload_len > 0 {
        unsafe { core::slice::from_raw_parts(payload_ptr as *const u8, payload_len as usize) }
    } else {
        &[]
    };
    match callback_id {
        CB_PHYSICS_EVENTS => {
            let Some(out) = handle_physics_events_batch(slice) else {
                return -2;
            };
            return_mutated(out)
        }
        CB_WORLD_ENTER | CB_WORLD_LEAVE => {
            with_state(|st| {
                st.reset_scene();
                st.scratch_cmd.clear();
                st.scratch_cmd.cmd_reset_scene();
                flush_host_commands(st.scratch_cmd.finish());
            });
            0
        }
        CB_MOD_IMPULSE => handle_mod_impulse_bin(slice),
        CB_MOD_VORTEX => handle_mod_vortex_bin(slice),
        CB_MOD_CONFIG => handle_mod_config_bin(slice),
        CB_MOD_CORPSE_LANDING => handle_mod_corpse_landing_bin(slice),
        _ => 0,
    }
}

export_wasm_mod!(init, shutdown);
