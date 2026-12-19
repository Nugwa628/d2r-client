//! Ordinary monster missile casts whose installed missile, contact children and cast
//! cues already play in an existing Bestiary or gameplay preview.
//!
//! Each entry is selected by its installed monstats slot and validated against the
//! installed skills, missiles, monstats, animdata and HD timelines when prepared.
//! The flight is the source missile row, the contact runs the gameplay hit dispatch
//! (client hit 1 disc / client hit 14 centre / client hit 32, then the ExplosionMissile), and every
//! program is the missiles.json entity program of its row. A source cue that has no
//! hosted rule here is withheld and reported as an omission, never approximated.
//!
//! The Hydra heads' HydraMissile follows the accepted sorcfire Hydra shot (castapi
//! hydra): the bolt leaves at the attack1 AnimationReleasePoint from the unit root plus
//! the release offset x root scale, blends to the entity offset over the TrackReleasePoint
//! time, and the attack1 SpawnVFX muzzle follows its bone. The muzzle event's authored
//! duration is zero, so no teardown is scheduled (the Summoner Glacial Spike rule): its
//! one-shot program ends itself, the visible layer empty about 0.53 s after the spawn.
//!
//! The corrupt rogue archer cr_archer6's MonFireArrow (slot 2, A1) fires the installed
//! firearrow row with the arrow rule of the accepted MonBow / Quick Strike preview: the flight
//! leaves at the attack1 AnimationReleasePoint time from its bone, sampled on the pose at that
//! time. The flight program and the fireexplode contact are the gameplay raven2 fire_arrow
//! plan (monfx). The entity's arrow model entity flies with it through the gameplay model
//! missile transform (modelmissile `flight_world`): heading frame, entity transform x
//! unit world, hidden at the flight end, its own TrackReleasePoint blend from the release
//! emitter. `D2R_BESTIARY_REUSE_MODEL=0` keeps the particle-only preview.
//!
//! The same archer's MonExplodingArrow (slot 3, A1) is that flight with the
//! accepted Fire Ball / Tainted Fire Ball contact. Installed explodingarrow (41) shares every
//! flight value with firearrow: Vel 24, Range 40, the fire_arrow entity with its 0.5 s track and
//! arrow model, skills.txt srvstfunc 4 / cltstfunc 11, and A1. Its contact matches fireball (62)
//! and taintedfireball (734): pCltHitFunc 1 with cHitPar1 3 and cHitPar2 1, CltHitSubMissile1
//! fireexplosion2 (the 29-cell disc), then ExplosionMissile explodingarrowexp. No source-skill
//! filter names MonExplodingArrow, so both contact programs are the default entries. The row
//! has no HitSound. The server-only HitSubMissile1 explodingarrowexp2 and pSrvHitFunc 4 are
//! server damage and draw nothing on the client.

use d2r_game::{missile_collision::{HD_UNITS_PER_CELL, MissileRow, TICKS_PER_SECOND, cell_of, q16_to_world}, skills::Tsv};
use d2r_render::map_actor::ActorSet;
use d2r_render::map_monster_missile::{SkillRoute, Tables, plan_key, skill_route, speed_world_per_s};
use d2r_render::map_particles::{M4, mat, translate};
use d2r_render::map_particles::cast::{Creation, MISSILES_JSON, MISSILES_TXT, MissilePlan, hd_missile, hit_disc, int, clip_release, missile_unit_plan, wall_hit_missiles};
use d2r_render::map_particles::castapi::castoverlay::load_overlays;
use d2r_render::map_particles::castapi::modelmissile::{ModelRow, model_entity};
use d2r_render::map_particles::castapi::monfx::{ClipEvent, impact_on};
use d2r_render::map_units::UnitMode;

use super::shaman::{CastAction, CastClock, cast_action, cast_flash, hard_kill};
use super::skull::SkullFlight;
use super::{DEFAULT_TARGET_HD, MONSTATS, Read, SKILLS_TXT, cell, find, json_of, tsv_rows};

#[path = "bestiary_reuse_fx.rs"]
pub(in crate::bestiary_view) mod fx;

pub(super) const VAMPIRES: [&str; 9] = ["vampire1", "vampire2", "vampire3", "vampire4", "vampire5", "vampire6", "vampire7", "vampire8", "vampire9"];
const IMPS: [&str; 5] = ["imp1", "imp2", "imp3", "imp4", "imp5"];
const IMPS_EX: [&str; 3] = ["imp6", "imp7", "imp8"];
/// The Tainted's A2 attack (monstats MissA2 taintedfireball).
const TAINTED: &str = "warbighead";
/// The summoned Hydra heads (monstats Skill1 HydraMissile, Sk1mode A1), each on its own HD rig.
const HYDRAS: [&str; 3] = ["hydra1", "hydra2", "hydra3"];
/// The corrupt rogue archer with monstats Skill2 MonFireArrow and Skill3 MonExplodingArrow (both
/// A1), on its BaseId rig.
const FIRE_ARCHER: &str = "cr_archer6";
/// The corrupt rogue archers with monstats Skill2 MonColdArrow (A1), on the same BaseId rig.
const COLD_ARCHERS: [&str; 2] = ["cr_archer7", "cr_archer8"];
const ARCHER_RIG: &str = "cr_archer1";
/// Off switch of the flight's missile model: `0` keeps the particle-only preview and
/// reports the model as an omission.
pub(in crate::bestiary_view) const MODEL_OFF_ENV: &str = "D2R_BESTIARY_REUSE_MODEL";

fn model_on() -> bool {
    std::env::var(MODEL_OFF_ENV).map_or(true, |value| value.trim() != "0")
}

/// Instance ids per cast cycle: flash, overlay, flight, then the contact children.
const CYCLE_IDS: u64 = 64;
const FIRST_CHILD_ID: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flash {
    /// One bone-attached timeline flash, as the Summoner Glacial Spike preview plays it.
    Staff,
    /// The installed clip has no SpawnVFX event.
    None,
    /// The Hydra muzzle: the one bone-attached SpawnVFX after the release, oriented by its bone
    /// (sorcfire bone motion). A zero authored duration schedules no teardown.
    Muzzle,
    /// mode-missile (plain monstats missile attacks): the clip's one bone-attached SpawnVFX at its
    /// authored time, before or after the launch, riding its socket with the socket rotation
    /// (gameplay monfx clip rule, attachToEntity true); a zero authored duration is a natural
    /// one-shot (Summoner Glacial Spike rule). A clip without SpawnVFX plays no flash.
    Clip,
    /// The Vampire cast wrist: the one SpawnVFX `vfx_vampire1_cast` on L_Wrist, on the original cast clip's
    /// wrist track sampled per 60 Hz VM tick (the raw SC timeline host's mount, fx vampire_cast).
    Wrist,
}

/// When and where the flight leaves the caster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    /// The classic action on the entry's cast clock; the release emitter, if any, from its bone.
    Action,
    /// The clip's AnimationReleasePoint time, from the unit root (empty release bone) plus the
    /// offset x root scale in world axes (accepted sorcfire Hydra shot).
    RootRelease,
    /// The clip's AnimationReleasePoint time, from its bone sampled at that time (accepted
    /// MonBow / Quick Strike arrow rule, bestiary_arrow). Hosts the bow-family client start
    /// function those approved previews already play under (skills.txt cltstfunc 11).
    BoneRelease,
    /// mode-missile: the clip's AnimationReleasePoint time for a modelled flight whose entity has
    /// no TrackReleasePoint (ice_arrow): no release emitter, so the flight and its model start at
    /// the unit origin plus the entity offset (gameplay cast / modelmissile rule).
    ReleaseTime,
}

#[derive(Clone, Copy)]
struct Entry {
    skill: &'static str,
    slot: u8,
    mode: &'static str,
    action: UnitMode,
    clock: CastClock,
    rig: &'static str,
    entity: &'static str,
    flash: Flash,
    /// Monster skill cast overlay played by the gameplay castoverlay rule.
    overlay: bool,
    launch: Launch,
}

fn entry(monster: &str, id: u16) -> Option<Entry> {
    let fire_ball = |skill, slot, rig, flash| Entry { skill, slot, mode: "SC", action: UnitMode::Cast,
        clock: CastClock::ClassicCast, rig, entity: "fireball", flash, overlay: false, launch: Launch::Action };
    let imp = |skill| Entry { skill, slot: 4, mode: "A1", action: UnitMode::Attack1, clock: CastClock::ClipPhase,
        rig: "imp1", entity: "expansion_impmissile_2", flash: Flash::None, overlay: true, launch: Launch::Action };
    match id {
        422 if monster == TAINTED => Some(Entry { skill: "Tainted Fire Ball", slot: 1, mode: "A2", action: UnitMode::Attack2,
            clock: CastClock::ClipPhase, rig: TAINTED, entity: "fireball", flash: Flash::None, overlay: false, launch: Launch::Action }),
        337 => HYDRAS.iter().find(|rig| **rig == monster).map(|rig| Entry { skill: "HydraMissile", slot: 1, mode: "A1",
            action: UnitMode::Attack1, clock: CastClock::ClipPhase, rig, entity: "firebolt", flash: Flash::Muzzle, overlay: false,
            launch: Launch::RootRelease }),
        340 if monster == FIRE_ARCHER => Some(Entry { skill: "MonFireArrow", slot: 2, mode: "A1", action: UnitMode::Attack1,
            clock: CastClock::ClipPhase, rig: ARCHER_RIG, entity: "fire_arrow", flash: Flash::None, overlay: false,
            launch: Launch::BoneRelease }),
        342 if monster == FIRE_ARCHER => Some(Entry { skill: "MonExplodingArrow", slot: 3, mode: "A1", action: UnitMode::Attack1,
            clock: CastClock::ClipPhase, rig: ARCHER_RIG, entity: "fire_arrow", flash: Flash::None, overlay: false,
            launch: Launch::BoneRelease }),
        341 if COLD_ARCHERS.contains(&monster) => Some(Entry { skill: "MonColdArrow", slot: 2, mode: "A1", action: UnitMode::Attack1,
            clock: CastClock::ClipPhase, rig: ARCHER_RIG, entity: "ice_arrow", flash: Flash::None, overlay: false,
            launch: Launch::ReleaseTime }),
        47 if monster == "summoner" => Some(fire_ball("Fire Ball", 3, "summoner", Flash::Staff)),
        169 if VAMPIRES.contains(&monster) => Some(fire_ball("VampireFireball", 1, "vampire1", Flash::Wrist)),
        333 if VAMPIRES.contains(&monster) => Some(Entry { entity: "vampire_missile", ..fire_ball("VampireMissile", 4, "vampire1", Flash::Wrist) }),
        299 if IMPS.contains(&monster) => Some(imp("Imp Fire Missile")),
        356 if IMPS_EX.contains(&monster) => Some(imp("Imp Fire Missile Ex")),
        _ => None,
    }
}

pub(in crate::bestiary_view) fn slot(monster: &str, id: u16) -> Option<u8> {
    entry(monster, id).map(|entry| entry.slot)
}

struct StaffFlash {
    event: ClipEvent,
    joint: usize,
    life_s: Option<f32>,
    /// Owner rotation from the bone (Hydra muzzle) instead of the actor facing.
    oriented: bool,
    /// The Vampire cast wrist track (Flash::Wrist): owner pose per 60 Hz tick in actor space.
    wrist: Option<crate::bestiary_view::fx::vampire_cast::Track>,
}

/// The authored release emitter of a TrackReleasePoint flight.
#[derive(Clone, Copy)]
enum ReleasePoint {
    /// In actor space, sampled on its bone at the release time (Doom Knight skull preview rule).
    Bone(M4),
    /// World offset from the unit root (offset x root scale, accepted sorcfire Hydra shot).
    Root([f32; 3]),
}

/// The model entity of a flight whose HD UnitDefinition also carries the particle program.
pub(super) struct FlightModel {
    /// The gameplay model missile row of the entity (modelmissile values).
    pub row: ModelRow,
    /// The model entity's own TrackReleasePoint transition (s); None: the entity has none, the
    /// model stays at its entity offset (gameplay modelmissile rule).
    pub track: Option<f32>,
}

/// The model entity of `def` read with the gameplay model missile parser: the particle entities
/// and the particle dependency list are set aside, so `model_entity` sees only the model
/// branch and its UnitRoot. None when the definition has no model entity.
fn flight_model(read: Read<'_>, def: &serde_json::Value, flight: &MissilePlan) -> Result<Option<FlightModel>, String> {
    let components = |item: &serde_json::Value| item["components"].as_array().cloned().unwrap_or_default();
    let has = |item: &serde_json::Value, kind: &str| components(item).iter().any(|c| c["type"] == kind);
    let entities = def["entities"].as_array().cloned().unwrap_or_default();
    let Some(model_entity) = entities.iter().find(|item| has(item, "ModelDefinitionComponent")) else { return Ok(None) };
    let mut model_only = def.clone();
    model_only["dependencies"]["particles"] = serde_json::Value::Array(Vec::new());
    // Drop the particle components, not their entities: safe_arrow authors the program, the model
    // and the TrackReleasePoint on one entity (mode-missile, sk_archer5/10/11).
    model_only["entities"] = serde_json::Value::Array(entities.iter().map(|item| {
        let mut item = item.clone();
        if let Some(list) = item["components"].as_array_mut() { list.retain(|c| c["type"] != "VfxDefinitionComponent"); }
        item
    }).collect());
    let path = format!("data/hd/missiles/{}.json", flight.entity);
    let (file, position, orientation, scale, root_override, do_not_inherit_rotation) =
        self::model_entity(&model_only).map_err(|error| format!("{path}: model entity: {error}"))?;
    let track = match components(model_entity).iter().find(|c| c["type"] == "TrackReleasePointDefinitionComponent") {
        Some(c) => Some(c["transitionTime"].as_f64().filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .ok_or_else(|| format!("{path}: the model entity's TrackReleasePoint is not positive"))? as f32),
        None => None,
    };
    // The installed `_lod0` fallback of the gameplay model rows (camp object rule).
    let lod0 = format!("{}_lod0.model", file.trim_end_matches(".model"));
    let model = if read(&file).is_ok() {
        file
    } else if read(&lod0).is_ok() {
        lod0
    } else {
        return Err(format!("{file}: model not readable (nor _lod0)"));
    };
    let row = ModelRow { missile: flight.missile.clone(), entity: flight.entity.clone(), model, position, orientation, scale,
        root_override, do_not_inherit_rotation, vel: flight.vel, range: flight.range_frames as i32 };
    Ok(Some(FlightModel { row, track }))
}

struct CastOverlay {
    name: String,
    program: String,
    offset: [f32; 3],
    hard_kill: bool,
}

struct Child {
    plan: MissilePlan,
    hard_kill: bool,
}

/// One contact child at its world place, with optional outward drift direction and speed (HD units/s).
pub(super) struct Spawn {
    pub child: usize,
    pub at: [f32; 3],
    pub dir: Option<[f32; 3]>,
    pub speed: f32,
}

impl Spawn {
    fn stationary(child: usize, at: [f32; 3]) -> Self {
        Self { child, at, dir: None, speed: 0.0 }
    }
}

/// Classic 8-direction compass offsets of `MISSMODE_CreatePantherPotGreenSubmissiles`
/// (D2MOO `MissMode.cpp`, MIT).
const PANTHER_POT_GREEN_OFFSETS: [[i32; 2]; 8] = [
    [0, 2], [2, 2], [2, 0], [2, -2], [0, -2], [-2, -2], [-2, 0], [-2, 2],
];

/// World speed (HD units/s) of a sub-missile launched with classic `nVelocity = param1 << 7`
/// (`dwFlags = 0x1F`, `75 * nVelocity / 100`, D2MOO `Missiles.cpp`).
fn cloud_drift_speed(param1: i32) -> f32 {
    let v = (i64::from(param1) << 7) * 75 / 100;
    16.0 * v as f32 / 65536.0 * HD_UNITS_PER_CELL as f32 * TICKS_PER_SECOND as f32
}

pub(in crate::bestiary_view) struct ReuseCast {
    pub slot: u8,
    pub name: &'static str,
    mode: UnitMode,
    pub(super) row: MissileRow,
    /// Showcase wall distance within the row's pre-expiry reach (Shaman preview rule).
    pub target_hd: f32,
    flight: MissilePlan,
    flight_hard_kill: bool,
    children: Vec<Child>,
    /// Contact children withheld because their installed program choice is unresolved.
    withheld: Vec<String>,
    /// RandStart of the empty second binding for client hit 32.
    disc_rand_start: Option<i32>,
    /// Child `Param1` for client hit 28 gas cloud outward velocity (`Param1 << 7`).
    cloud_param1: Option<i32>,
    flash: Option<StaffFlash>,
    overlay: Option<CastOverlay>,
    start_sound: Option<String>,
    launch_s: f32,
    /// TrackReleasePoint source: the authored release emitter. None keeps the entity offset.
    release: Option<ReleasePoint>,
    /// The flight entity's missile model, drawn beside its particle program.
    pub(super) model: Option<FlightModel>,
    pub duration: f32,
    /// Source-backed cues this preview withholds.
    pub omissions: Vec<String>,
}

/// Select the HD missile program by source skill, ignoring case. Unfiltered entities always
/// pass. An explicit `skill` match takes precedence over default filters (`sourceSkill ""`).
enum Selected {
    Program { entity: String, program: String, offset: [f32; 3] },
    /// The passing entries are all empty filenames: nothing is drawn, and the meaning of an
    /// empty entry is UNRESOLVED, so the default program is never substituted.
    Empty(String),
    Ambiguous(String),
}

fn select_program(read: Read<'_>, map: &serde_json::Value, missile: &str, skill: &str) -> Result<Selected, String> {
    let entity = hd_missile(map, missile).ok_or_else(|| format!("{MISSILES_JSON} has no entry for {missile}"))?;
    let path = format!("data/hd/missiles/{entity}.json");
    let def = json_of(read, &path)?;
    // (filter, filename, position, identity rotation and scale)
    let mut branches = Vec::new();
    for item in def["entities"].as_array().into_iter().flatten() {
        let components: Vec<&serde_json::Value> = item["components"].as_array().into_iter().flatten().collect();
        let of = |kind: &str| components.iter().find(|c| c["type"] == kind).copied();
        let Some(vfx) = of("VfxDefinitionComponent") else { continue };
        let file = vfx["filename"].as_str().unwrap_or("");
        let filter = of("UnitSourceSkillFilterComponent").map(|c| c["sourceSkill"].as_str().unwrap_or(""));
        let transform = of("TransformDefinitionComponent");
        let v3 = |key: &str, default: [f32; 3]| transform.map_or(default, |t| ["x", "y", "z"].map(|axis| t[key][axis].as_f64().unwrap_or(0.0) as f32));
        let rotation = transform.map_or([0.0, 0.0, 0.0, 1.0], |t| ["x", "y", "z", "w"].map(|axis| t["orientation"][axis].as_f64().unwrap_or(0.0) as f32));
        let identity = rotation == [0.0, 0.0, 0.0, 1.0] && v3("scale", [1.0; 3]) == [1.0; 3];
        branches.push((filter, file, v3("position", [0.0; 3]), identity));
    }
    let names = |filter: &str| filter.eq_ignore_ascii_case(skill);
    let named = branches.iter().any(|(filter, ..)| filter.is_some_and(names));
    let passing: Vec<_> = branches.iter().filter(|(filter, ..)| match filter {
        None => true,
        Some("") => !named,
        Some(filter) => names(filter),
    }).collect();
    let programs: Vec<_> = passing.iter().filter(|(_, file, ..)| !file.is_empty()).collect();
    match programs.as_slice() {
        [(_, file, offset, identity)] => {
            if !identity {
                return Err(format!("{path}: entity transform rotation/scale not ported"));
            }
            Ok(Selected::Program { entity, program: (*file).to_owned(), offset: *offset })
        }
        [] if !passing.is_empty() => Ok(Selected::Empty(format!(
            "{path}: the entry selected for {skill} has an empty VFX filename; nothing is drawn and the meaning of the empty entry is UNRESOLVED"))),
        [] => Err(format!("{path}: no program for {skill}")),
        many => Ok(Selected::Ambiguous(format!("{path}: {} programs pass for {skill}, selection UNRESOLVED", many.len()))),
    }
}

/// One contact child row with the program `select_program` chose (cast
/// `explosion_plan` otherwise: a stationary row living its Range).
fn child_plan(read: Read<'_>, map: &serde_json::Value, rows: &[std::collections::BTreeMap<String, String>],
    name: &str, key: u32, skill: &str) -> Result<Result<MissilePlan, String>, String>
{
    let row = find(rows, "Missile", name).ok_or_else(|| format!("missiles.txt has no row {name}"))?;
    let (entity, program, offset) = match select_program(read, map, name, skill)? {
        Selected::Program { entity, program, offset } => (entity, program, offset),
        Selected::Empty(note) | Selected::Ambiguous(note) => return Ok(Err(note)),
    };
    Ok(Ok(MissilePlan {
        skill: key, skill_name: skill.to_owned(), creation: Creation::Single, missile: name.to_owned(),
        vel: 0, subtiles_per_frame: 0.0, speed_world_per_s: 0.0,
        range_frames: int(row, "Range").unwrap_or(0).max(1) as f32, accel: 0, light: int(row, "Light"),
        explosion: None, always_explode: false, entity, program, programs: Vec::new(), model_missile: false, offset, track_transition: None,
        subs: Vec::new(), caster: None, caster_withheld: None,
    }))
}

fn chain_missile(tables: &Tables, monster: &str, base: &str) -> Result<String, String> {
    let base_id = tables.missile_ids.iter().find(|(_, name)| name.eq_ignore_ascii_case(base)).map(|(id, _)| *id)
        .ok_or_else(|| format!("srvmissilea {base:?} is not a missiles.txt row"))?;
    let chain = tables.monsters.get(&monster.to_ascii_lowercase()).map(|row| row.chain_id)
        .ok_or_else(|| format!("monstats.txt has no {monster}"))?;
    tables.missile_ids.get(&(base_id + chain)).cloned()
        .ok_or_else(|| format!("missiles.txt has no row {} ({base} + chain id {chain})", base_id + chain))
}

/// The cast-specific part of a reused missile preview, handed to the shared flight, contact,
/// release and flash validation.
struct Head<'a> {
    monster: &'a str,
    name: &'static str,
    /// The source-skill name the HD entity programs are selected for.
    selector: &'a str,
    missile: String,
    /// The flight entity the entry was accepted with (None: whatever the row maps to).
    expected_entity: Option<&'static str>,
    action: UnitMode,
    flash: Flash,
    launch: Launch,
    slot: u8,
    action_s: f32,
    duration: f32,
    start_sound: Option<String>,
    overlay: Option<CastOverlay>,
    omissions: Vec<String>,
    /// How the cast was selected (logged).
    source: String,
}

impl ReuseCast {
    pub(in crate::bestiary_view) fn load(read: Read<'_>, monster: &str, id: u16, entity: &str, actor: &ActorSet) -> Result<Self, String> {
        let e = entry(monster, id).ok_or("no installed reused missile preview for this slot")?;
        let folder = entity.strip_suffix(".json").ok_or("invalid caster entity path")?;
        let hd = folder.rsplit('/').next().ok_or("invalid caster HD directory")?;
        if hd != e.rig {
            return Err(format!("{monster}: expected the installed {} cast rig", e.rig));
        }
        let missiles = read(MISSILES_TXT)?;
        let monstats = read(MONSTATS)?;
        let skills = read(SKILLS_TXT)?;
        let tables = Tables::parse(&missiles, &monstats, &read("data/global/excel/monlvl.txt")?,
            &read("data/global/excel/difficultylevels.txt")?, &[])?.with_skills(&skills);
        let skill = tables.skills.get(e.skill).ok_or_else(|| format!("skills.txt has no {}", e.skill))?;
        if skill.id != i32::from(id) {
            return Err(format!("{}: installed skill id {} differs", e.skill, skill.id));
        }
        // For Imp Fire Missile (srvdofunc 132), add the monstats chain id to srvmissilea
        // as for ShamanFire. D2R parity is unverified.
        let missile = match (skill_route(skill), id) {
            (SkillRoute::Generic, 47 | 169 | 333 | 337 | 340 | 341 | 342 | 356 | 422) => tables.skill_missile(monster, e.skill)?,
            (SkillRoute::Other(132), 299) => chain_missile(&tables, monster, &skill.srvmissilea)?,
            (route, _) => return Err(format!("{monster} {}: installed missile route {route:?} differs", e.skill)),
        };

        let skill_rows = tsv_rows(&skills);
        let raw = find(&skill_rows, "skill", e.skill).ok_or("no installed skill cue row")?;
        let mut omissions = Vec::new();
        let start = cell(raw, "stsound");
        let restricted = !cell(raw, "stsoundclass").is_empty() || !matches!(cell(raw, "stsounddelay"), "" | "0");
        if restricted && !start.is_empty() {
            omissions.push(format!("start sound {start} withheld for unresolved class or delay"));
        }
        let start_sound = (!restricted && !start.is_empty()).then(|| start.to_owned());
        for column in ["dosound", "dosound a", "dosound b", "prgsound", "tgtsound", "prgoverlay", "tgtoverlay", "cltoverlaya", "cltoverlayb"] {
            let value = cell(raw, column);
            if !value.is_empty() {
                omissions.push(format!("{column} {value} not hosted by this preview"));
            }
        }
        // The bow-family client start function 11 is the one the accepted MonBow (339) and
        // SuccubusBolt (345) previews already play under; only the bow release rule hosts it.
        let bow_start = matches!(e.launch, Launch::BoneRelease | Launch::ReleaseTime) && cell(raw, "cltstfunc") == "11";
        if !matches!(cell(raw, "cltdofunc"), "" | "0") || !(bow_start || matches!(cell(raw, "cltstfunc"), "" | "0")) {
            return Err(format!("{}: installed client start/do function is not hosted", e.skill));
        }
        if bow_start {
            omissions.push("cltstfunc 11 (bow family) hosted as the accepted MonBow preview hosts it: release timing and authored tracking only; any further client start work is UNRESOLVED".to_owned());
        }
        let castoverlay = cell(raw, "castoverlay");
        let overlay = if castoverlay.is_empty() {
            None
        } else if e.overlay {
            let (rows, refused) = load_overlays(read)?;
            let row = rows.into_iter().find(|row| row.skill_id == i32::from(id))
                .ok_or_else(|| format!("{}: cast overlay {castoverlay} unavailable ({} refused rows)", e.skill, refused.len()))?;
            Some(CastOverlay { name: row.overlay, program: row.program, offset: row.offset, hard_kill: row.hard_kill_on_destroy })
        } else {
            omissions.push(format!("castoverlay {castoverlay} withheld: admission and lifetime of this skill-table overlay remain open"));
            None
        };

        let clip = e.action.clip();
        let duration = actor.duration(clip).map_err(|error| error.to_string())?;
        let (slot, classic, action_s) = cast_action(read, CastAction { monster, hd, id, mode: e.mode, action: e.action },
            [&monstats, &skills, &missiles], duration, e.clock)?;
        if slot != e.slot {
            return Err(format!("{monster}: installed {} is in slot {slot}", e.skill));
        }
        let head = Head { monster, name: e.skill, selector: e.skill, missile, expected_entity: Some(e.entity), action: e.action,
            flash: e.flash, launch: e.launch, slot, action_s, duration, start_sound, overlay, omissions,
            source: format!("skill={id} classic={classic:?}")};
        Self::finish(read, head, &missiles, folder, entity, actor)
    }

    /// A plain monster missile attack (monstats `MissA1` / `MissA2`, `bestiary_mode_missile`)
    /// whose flight entity carries a particle program. No skill row exists, so no skill cue,
    /// overlay or client start function applies; the program is selected with the row name as
    /// the source skill (gameplay `plans`). A flight entity with a model leaves at the clip's
    /// AnimationReleasePoint from its bone (the accepted MonFireArrow rule on the same arrow
    /// entities); any other flight leaves at the classic action frame (AnimData first tagged
    /// frame, mapped proportionally onto the HD clip, a HYPOTHESIS as in gameplay).
    pub(in crate::bestiary_view) fn load_mode(read: Read<'_>, monster: &str, entry: super::mode_missile::ModeMissile, entity: &str,
        actor: &ActorSet) -> Result<Self, String>
    {
        let folder = entity.strip_suffix(".json").ok_or("invalid caster entity path")?;
        let hd = folder.rsplit('/').next().ok_or("invalid caster HD directory")?;
        if hd != entry.rig {
            return Err(format!("{monster}: expected the installed {} rig", entry.rig));
        }
        let missiles = read(MISSILES_TXT)?;
        let missile = super::mode_missile::missile(read, monster, entry)?;
        let duration = super::mode_missile::clip_duration(actor, entry)?;
        let (classic, action_s) = super::mode_missile::action(read, monster, entry, duration)?;
        let map = json_of(read, MISSILES_JSON)?;
        let flight_entity = hd_missile(&map, &missile).ok_or_else(|| format!("{MISSILES_JSON} has no entry for {missile}"))?;
        let def = json_of(read, &format!("data/hd/missiles/{flight_entity}.json"))?;
        let component = |kind: &str| def["entities"].as_array().into_iter().flatten()
            .any(|item| item["components"].as_array().into_iter().flatten().any(|c| c["type"] == kind));
        let launch = match (component("ModelDefinitionComponent"), component("TrackReleasePointDefinitionComponent")) {
            (true, true) => Launch::BoneRelease,
            (true, false) => Launch::ReleaseTime,
            (false, _) => Launch::Action,
        };
        let head = Head { monster, name: entry.label, selector: &missile, missile: missile.clone(), expected_entity: None,
            action: entry.action, flash: Flash::Clip, launch, slot: 0, action_s, duration, start_sound: None, overlay: None,
            omissions: Vec::new(), source: format!("mode={} column={} classic={classic:?}", entry.mode, entry.column()),};
        Self::finish(read, head, &missiles, folder, entity, actor)
    }

    fn finish(read: Read<'_>, h: Head<'_>, missiles: &[u8], folder: &str, entity: &str, actor: &ActorSet) -> Result<Self, String> {
        let Head { monster, name, selector, missile, expected_entity, action, flash, launch, slot, action_s, duration, start_sound, overlay,
            mut omissions, source: log } = h;
        let row = MissileRow::find(&Tsv::parse(missiles), &missile).ok_or_else(|| format!("no classic {missile} flight row"))?;
        let missile_rows = tsv_rows(missiles);
        let source = find(&missile_rows, "Missile", &missile).ok_or_else(|| format!("no installed {missile} row"))?;
        let map = json_of(read, MISSILES_JSON)?;
        // Expiry has priority over a same-tick barrier. Keep the wall within the
        // pre-expiry reach, including two cells for snapped endpoints.
        let reach = speed_world_per_s(row.vel) * (row.range - 1) as f32 / TICKS_PER_SECOND as f32;
        let size = HD_UNITS_PER_CELL as f32;
        let target_hd = (((reach - size) / size).floor() * size).min(DEFAULT_TARGET_HD);
        if !target_hd.is_finite() || target_hd <= 0.0 {
            return Err(format!("{missile}: flight does not reach a preview barrier"));
        }
        let key = plan_key(row.id);
        let flight = missile_unit_plan(read, &map, source, key, selector, Creation::Single, 0)?;
        match select_program(read, &map, &missile, selector)? {
            Selected::Program { program, .. } if program == flight.program => {}
            Selected::Program { program, .. } => return Err(format!("{missile}: source-skill program {program} differs from {}", flight.program)),
            Selected::Empty(note) | Selected::Ambiguous(note) => return Err(format!("{missile} flight: {note}")),
        }
        if expected_entity.is_some_and(|expected| flight.entity != expected) || flight.accel != 0
            || flight.track_transition.is_some_and(|seconds| !seconds.is_finite() || seconds <= 0.0) {
            return Err(format!("{missile}: installed entity {:?}, release track {:?} or acceleration {} differs",
                flight.entity, flight.track_transition, flight.accel));
        }
        // A child whose installed program choice is empty or unresolved is withheld, never approximated.
        let flight_hard_kill = hard_kill(read, &flight)?;
        let (mut children, mut withheld) = (Vec::new(), Vec::new());
        let mut hit_names = wall_hit_missiles(source);
        let mut disc_rand_start = None;
        let mut cloud_param1 = None;
        if selector == "VampireMissile" && impact_on() {
            // The common wall helper does not enumerate client hit 32. Only the centre has a drawable binding.
            let [centre, disc] = row.clt_hit_sub_missiles.as_slice() else {
                return Err(format!("{missile}: expected two client hit children"));
            };
            let disc_row = find(&missile_rows, "Missile", disc).ok_or("missing disc missile")?;
            if row.clt_hit_func != 32 || row.clt_hit_par[..2] != [1, 2] || !hit_names.is_empty()
                || find(&missile_rows, "Missile", centre).and_then(|r| int(r, "*ID")) != Some(42)
                || int(disc_row, "*ID") != Some(265)
                || !matches!(select_program(read, &map, disc, selector)?, Selected::Empty(_)) {
                return Err(format!("{missile}: unsupported client hit or nonempty disc binding"));
            }
            disc_rand_start = Some(int(disc_row, "RandStart").filter(|n| *n > 0).ok_or("missing disc RandStart")?);
            hit_names.push(centre.clone());
            withheld.push(disc.clone());
            omissions.push(format!("{disc}: empty {selector} VFX binding"));
        } else if row.clt_hit_func == 3 && impact_on() {
            // Oil / exploding potion hit (pCltHitFunc 3): spawns CltHitSubMissile1 at contact.
            if let Some(first) = row.clt_hit_sub_missiles.first() && !hit_names.contains(first) {
                hit_names.push(first.clone());
            }
            for extra in row.clt_hit_sub_missiles.iter().skip(1) {
                withheld.push(extra.clone());
                omissions.push(format!("contact child {extra} WITHHELD (client hit 3 secondary debris selection UNRESOLVED)"));
            }
            omissions.push("potion flight uses classic pCltDoFunc=1 straight movement; any client-side HD lob arc is UNRESOLVED".into());
        } else if row.clt_hit_func == 28 && impact_on() {
            // Monster gas potion hit (pCltHitFunc 28, e.g. pantherpotgreen -> rancidgascloud):
            // 8-direction ring from classic MISSMODE_CreatePantherPotGreenSubmissiles (D2MOO MissMode.cpp).
            let first = row.clt_hit_sub_missiles.first()
                .ok_or_else(|| format!("{missile}: client hit 28 has no CltHitSubMissile1"))?;
            let child_row = find(&missile_rows, "Missile", first)
                .ok_or_else(|| format!("{missile}: missing missiles.txt row for {first}"))?;
            let param1 = int(child_row, "Param1").filter(|&n| n > 0)
                .ok_or_else(|| format!("{missile}: {first} has no positive Param1 for client hit 28 velocity"))?;
            cloud_param1 = Some(param1);
            if !hit_names.contains(first) {
                hit_names.push(first.clone());
            }
            omissions.push(format!("client hit 28 ring (step {}, {first} Param1={param1}) uses classic MISSMODE_CreatePantherPotGreenSubmissiles (D2MOO MissMode.cpp); D2R parity HYPOTHESIS; secondary pCltDoFunc=4 puffs not hosted",
                row.clt_hit_par[0].max(1)));
            omissions.push("potion flight uses classic pCltDoFunc=1 straight movement; any client-side HD lob arc is UNRESOLVED".into());
        }
        for name in hit_names.into_iter().filter(|_| impact_on()) {
            match child_plan(read, &map, &missile_rows, &name, key, selector)? {
                Ok(plan) => children.push(Child { hard_kill: hard_kill(read, &plan)?, plan }),
                Err(note) if disc_rand_start.is_some() => return Err(note),
                Err(note) => {
                    omissions.push(format!("contact child {name} WITHHELD ({note})"));
                    withheld.push(name);
                }
            }
        }

        let timelines_path = format!("{folder}/animation/combined.timelines");
        let timelines = json_of(read, &timelines_path)?;
        let clip = action.clip();
        let (launch_s, root_release) = match launch {
            Launch::Action => (action_s, None),
            Launch::RootRelease => {
                let release = clip_release(&timelines, clip)?;
                if !release.bone.is_empty() {
                    return Err(format!("{monster}: {clip} release bone {:?} is not the unit root", release.bone));
                }
                if !release.time.is_finite() || release.time <= 0.0 || release.time >= duration {
                    return Err(format!("{monster}: {clip} release {} s lies outside the clip", release.time));
                }
                let [sx, sy, sz] = crate::bestiary_view::root_scale(&read(entity)?)?;
                if (sx - sy).abs() > 1.0e-6 || (sx - sz).abs() > 1.0e-6 {
                    return Err(format!("{monster}: non-uniform root scale {:?}", [sx, sy, sz]));
                }
                omissions.push(format!("classic {clip} action phase {action_s:.6} s not used: the bolt leaves at the authored release {} s (accepted sorcfire Hydra shot)", release.time));
                (release.time, Some(ReleasePoint::Root(release.offset.map(|axis| axis * sx))))
            }
            Launch::BoneRelease => {
                let release = clip_release(&timelines, clip)?;
                if release.bone.is_empty() || actor.bone_index(&release.bone).is_none() {
                    return Err(format!("{monster}: {clip} release bone {:?} unavailable", release.bone));
                }
                if !release.time.is_finite() || release.time <= 0.0 || release.time >= duration {
                    return Err(format!("{monster}: {clip} release {} s lies outside the clip", release.time));
                }
                omissions.push(format!("classic {clip} action phase {action_s:.6} s not used: the arrow leaves at the authored release {} s (accepted MonBow / Quick Strike rule)", release.time));
                (release.time, None)
            }
            Launch::ReleaseTime => match clip_release(&timelines, clip) {
                // No authored release in the clip (fetish blowgunners): the classic action frame, the
                // rule of the gameplay monster missiles (map_monster_missile).
                Err(error) if slot == 0 && error.ends_with(": no AnimationReleasePoint") => {
                    omissions.push(format!("{error}: the flight leaves at the classic action {action_s:.6} s (gameplay monster missile rule); its entity has no TrackReleasePoint, so the flight and its model start at the unit origin plus the entity offset"));
                    (action_s, None)
                }
                Err(error) => return Err(error),
                Ok(release) => {
                    if !release.time.is_finite() || release.time <= 0.0 || release.time >= duration {
                        return Err(format!("{monster}: {clip} release {} s lies outside the clip", release.time));
                    }
                    omissions.push(format!("classic {clip} action phase {action_s:.6} s not used: the flight leaves at the authored release {} s (accepted MonBow / Quick Strike timing); its entity has no TrackReleasePoint, so the flight and its model start at the unit origin plus the entity offset (gameplay cast / modelmissile rule), not at the {:?} bone", release.time, release.bone));
                    (release.time, None)
                }
            },
        };
        let mut model = None;
        let release = match flight.track_transition {
            Some(_) if root_release.is_some() => root_release,
            Some(seconds) => match clip_release(&timelines, clip) {
                // No authored release: the skull rule keeps the entity offset.
                Err(error) if error.ends_with(": no AnimationReleasePoint") => {
                    omissions.push(format!("TrackReleasePoint {seconds} s blend not played: {error}; the emitter stays at the entity offset"));
                    None
                }
                Err(error) => return Err(error),
                Ok(release) if release.bone.is_empty() => None,
                Ok(release) => {
                    let bone = actor.bone_index(&release.bone)
                        .ok_or_else(|| format!("{monster}: release bone {:?} unavailable", release.bone))?;
                    let pose = actor.pose_matrices(clip, release.time).map_err(|error| error.to_string())?;
                    let local = pose.world.get(bone).ok_or("release bone absent from the sampled pose")?;
                    Some(ReleasePoint::Bone(mat(&translate(release.offset), local)))
                }
            },
            None => None,
        };
        if launch == Launch::RootRelease && release.is_none() {
            return Err(format!("{missile}: the flight has no TrackReleasePoint for the root release"));
        }
        if matches!(launch, Launch::BoneRelease | Launch::ReleaseTime) {
            if launch == Launch::BoneRelease && !matches!(release, Some(ReleasePoint::Bone(_))) {
                return Err(format!("{missile}: the flight has no TrackReleasePoint for the bone release"));
            }
            if launch == Launch::ReleaseTime && (release.is_some() || flight.track_transition.is_some()) {
                return Err(format!("{missile}: a TrackReleasePoint flight takes the bone release"));
            }
            if flight.offset[0] != 0.0 || flight.offset[2] != 0.0 {
                omissions.push(format!("{} entity offset {:?} added in world axes as the gameplay cast emitter adds it; whether its horizontal part turns with the flight is UNRESOLVED", flight.entity, flight.offset));
            }
            // The entity's model branch flies beside the particle program on the gameplay model
            // missile transform; the off switch keeps the particle-only preview.
            let def = json_of(read, &format!("data/hd/missiles/{}.json", flight.entity))?;
            match flight_model(read, &def, &flight)? {
                Some(found) if launch == Launch::BoneRelease && found.track.is_none() => {
                    return Err(format!("{}: the model entity has no TrackReleasePoint for the bone release", flight.entity));
                }
                Some(found) if model_on() => {
                    let fade = def["entities"].as_array().into_iter().flatten()
                        .flat_map(|item| item["components"].as_array().into_iter().flatten())
                        .find(|c| c["type"] == "ModelFadeInDefinitionComponent");
                    if let Some(fade) = fade {
                        omissions.push(format!("{} ModelFadeIn (blendInTimeSec {}, alpha {}, isMirroredBladesOnly {}) not applied, as the gameplay model missile does not apply it (UNRESOLVED)",
                            flight.entity, fade["blendInTimeSec"], fade["alpha"], fade["isMirroredBladesOnly"]));
                    }
                    match found.track {
                        Some(track) => omissions.push(format!("{} model {}: shadow and light masks not ported (modelmissile); the model's TrackReleasePoint {track} s blend runs from the release emitter to the heading-frame entity offset {:?} (the skull blend applied to the model transform, HYPOTHESIS)",
                            flight.entity, found.row.model, found.row.position)),
                        None => omissions.push(format!("{} model {}: shadow and light masks not ported (modelmissile); no TrackReleasePoint: the model flies at the heading-frame entity offset {:?} from the launch (modelmissile rule)",
                            flight.entity, found.row.model, found.row.position)),
                    }
                    model = Some(found);
                }
                Some(found) => omissions.push(format!("{} model {} not drawn: {MODEL_OFF_ENV}=0", flight.entity, found.row.model)),
                None => {}
            }
        }
        if selector == "VampireMissile" {
            omissions.push("Actor contact overlays are not hosted".into());
        }
        let vfx = timelines["timelines"][clip]["animationEvents"].as_array().into_iter().flatten()
            .filter(|event| event["type"] == "SpawnVFX").count();
        let flash = match flash {
            Flash::Staff => {
                let (event, joint, life) = cast_flash(&timelines, clip, actor)?;
                if event.time >= launch_s {
                    return Err(format!("{monster}: {clip} flash is outside its authored phase"));
                }
                // A zero authored duration is a natural one-shot (Summoner Glacial Spike rule).
                Some(StaffFlash { life_s: (event.duration != 0.0).then_some(life), event, joint, oriented: false, wrist: None })
            }
            Flash::Muzzle => {
                // A zero-duration muzzle flash emits once. Let the particles expire naturally
                // even if the effect is still running.
                let (event, joint, life) = cast_flash(&timelines, clip, actor)?;
                if event.time < launch_s || event.time >= duration {
                    return Err(format!("{monster}: {clip} muzzle at {} s is outside its authored phase", event.time));
                }
                Some(StaffFlash { life_s: (event.duration != 0.0).then_some(life), event, joint, oriented: true, wrist: None })
            }
            Flash::Wrist => {
                use crate::bestiary_view::fx::vampire_cast;
                let (event, joint, _) = cast_flash(&timelines, clip, actor)?;
                if event.bone != "L_Wrist" || !event.program.eq_ignore_ascii_case(vampire_cast::PROGRAM) || event.time != 0.0 || event.duration != 0.0
                    || event.offset != [0.0; 3] || event.rotation != [0.0; 3] || !event.orient_bone.is_empty() {
                    return Err(format!("{monster}: {clip} cast wrist {} at {} s (duration {}) differs from the hosted Vampire cast mount", event.program, event.time, event.duration));
                }
                let wrist = vampire_cast::Track::for_actor(actor, joint)?;
                // Zero authored duration: a natural one-shot, no teardown (Summoner Glacial Spike rule).
                Some(StaffFlash { life_s: None, event, joint, oriented: false, wrist: Some(wrist) })
            }
            Flash::Clip if vfx == 0 => None,
            Flash::Clip => {
                let (event, joint, life) = cast_flash(&timelines, clip, actor)?;
                if !(event.time >= 0.0 && event.time < duration) {
                    return Err(format!("{monster}: {clip} SpawnVFX at {} s lies outside the clip", event.time));
                }
                omissions.push(format!("{clip} SpawnVFX {} on {} at {} s plays on its socket with the socket rotation (gameplay monfx attach rule){}",
                    event.program, event.bone, event.time,
                    if event.duration == 0.0 { "; zero authored duration: natural one-shot (Summoner Glacial Spike rule)" } else { "" }));
                Some(StaffFlash { life_s: (event.duration != 0.0).then_some(life), event, joint, oriented: true, wrist: None })
            }
            Flash::None if vfx > 0 => return Err(format!("{monster}: original {clip} has unhosted SpawnVFX events")),
            Flash::None => None,
        };
        let cast = Self { slot, name, mode: action, row, target_hd, flight, flight_hard_kill, children, withheld, disc_rand_start, cloud_param1, flash, overlay,
            start_sound, launch_s, release, model, duration, omissions };
        if cast.children.len() as u64 > CYCLE_IDS - FIRST_CHILD_ID {
            return Err(format!("{missile}: too many contact child programs"));
        }
        println!("906 bestiary prepared {monster} {} slot={slot} {log} clip={clip} launch={launch_s:.6} wall_hd={target_hd} missile={} entity={} track={:?} release={:?} children={:?} flash={:?} overlay={:?} start_sound={:?}",
            cast.name, missile, cast.flight.entity, cast.flight.track_transition, cast.release.map(|release| match release { ReleasePoint::Bone(m) => [m[12], m[13], m[14]], ReleasePoint::Root(offset) => offset }), cast.children.iter().map(|child| child.plan.missile.as_str()).collect::<Vec<_>>(),
            cast.flash.as_ref().map(|flash| (flash.event.bone.as_str(), flash.event.time)),
            cast.overlay.as_ref().map(|overlay| overlay.name.as_str()), cast.start_sound);
        for omission in &cast.omissions {
            println!("906 bestiary omission {monster} {}: {omission}", cast.name);
        }
        Ok(cast)
    }

    pub(in crate::bestiary_view) fn clip(&self) -> &'static str { self.mode.clip() }

    /// World release emitter of the actor placed at `world`, if the flight tracks one.
    fn release_at(&self, world: &M4) -> Option<[f32; 3]> {
        self.release.map(|release| match release {
            ReleasePoint::Bone(local) => { let at = mat(&local, world); [at[12], at[13], at[14]] }
            ReleasePoint::Root(offset) => std::array::from_fn(|i| world[12 + i] + offset[i]),
        })
    }

    fn child(&self, name: &str) -> Result<usize, String> {
        self.children.iter().position(|child| child.plan.missile == name)
            .ok_or_else(|| format!("{}: contact child {name} has no installed plan", self.name))
    }

    /// The gameplay client hit dispatch of `path`'s contact (cast `hit_effects`):
    /// the client hit sub-missiles first, then the ExplosionMissile at the contact.
    pub(super) fn contact_spawns(&self, path: &SkullFlight) -> Result<Vec<Spawn>, String> {
        self.contact_spawns_seeded(path, 0, |_, _| {})
    }

    fn contact_spawns_seeded(&self, path: &SkullFlight, cycle: u64,
        mut empty_request: impl FnMut([i64; 2], u32)) -> Result<Vec<Spawn>, String> {
        let hit = &path.hit;
        let mut spawns = Vec::new();
        if !hit.client_dispatch || (self.name == "VampireMissile" && self.disc_rand_start.is_none()) {
            return Ok(spawns);
        }
        if let Some(first) = hit.client_hit_sub_missiles.first().filter(|first| !self.withheld.contains(&first.name)) {
            match hit.client_hit_func {
                Some(1) => {
                    // Cell centres within cHitPar1 of the contact cell (world 2 x cell + 1).
                    let child = self.child(&first.name)?;
                    let [x, z] = q16_to_world(path.contact.pos_q16);
                    let origin = [path.impact[0] - x, path.impact[2] - z];
                    let contact = cell_of(path.contact.pos_q16);
                    let size = HD_UNITS_PER_CELL as f32;
                    for [dx, dz] in hit_disc(i64::from(hit.client_hit_par[0].max(0))) {
                        let centre = |axis: usize, d: i64| origin[axis] + ((contact[axis] + d) as f32 + 0.5) * size;
                        spawns.push(Spawn::stationary(child, [centre(0, dx), path.impact[1], centre(1, dz)]));
                    }
                }
                Some(3) | Some(14) => spawns.push(Spawn::stationary(self.child(&first.name)?, path.impact)),
                Some(28) => {
                    let param1 = self.cloud_param1.ok_or("missing client hit 28 child Param1")?;
                    let child = self.child(&first.name)?;
                    let step = hit.client_hit_par[0].max(1) as usize;
                    let speed = cloud_drift_speed(param1);
                    for index in (0..PANTHER_POT_GREEN_OFFSETS.len()).step_by(step) {
                        let [dx, dz] = PANTHER_POT_GREEN_OFFSETS[index];
                        let len = (dx as f32).hypot(dz as f32);
                        let dir = [dx as f32 / len, 0.0, dz as f32 / len];
                        spawns.push(Spawn { child, at: path.impact, dir: Some(dir), speed });
                    }
                }
                Some(32) => {
                    let rand_start = self.disc_rand_start.ok_or("missing empty client hit 32 disc binding")?;
                    let child = self.child(&first.name)?;
                    let [x, z] = q16_to_world(path.contact.pos_q16);
                    let contact = cell_of(path.contact.pos_q16);
                    let size = HD_UNITS_PER_CELL as f32;
                    let centre = |axis: usize, origin: f32| origin + (contact[axis] as f32 + 0.5) * size;
                    spawns.push(Spawn::stationary(child, [centre(0, path.impact[0] - x), path.impact[1], centre(1, path.impact[2] - z)]));

                    // A preview-local stream per cast. An empty binding consumes its rolls without drawing a default.
                    let mut seed = d2r_render::map_units::D2Seed::for_unit(self.row.id as u64, cycle);
                    for [dx, dz] in hit_disc(i64::from(hit.client_hit_par[0])) {
                        if seed.roll_limited(hit.client_hit_par[1]) == 0 {
                            empty_request([contact[0] + dx, contact[1] + dz], seed.roll_limited(rand_start));
                        }
                    }
                }
                other => return Err(format!("{}: client hit function {other:?} is not hosted", self.name)),
            }
        }
        if let Some(explosion) = hit.explosion.as_ref().filter(|explosion| !self.withheld.contains(&explosion.name)) {
            spawns.push(Spawn::stationary(self.child(&explosion.name)?, path.impact));
        }
        Ok(spawns)
    }

    #[cfg(test)]
    fn pose_seconds(&self, elapsed: f64) -> f32 {
        (elapsed as f32).min((self.duration - 0.0001).max(0.0))
    }

    /// mode-missile client report (`mode_missile_seam`): the plain mode missile cast prepares on
    /// its rig; its flight reaches the preview wall and a receiver; a modelled flight's model leaves
    /// at the release emitter (or, without one, at the entity offset) and is gone after the contact;
    /// the contact places only installed children; the CPU playback launches once per cycle and
    /// draws. One line of measured values, or the first failure.
    pub(in crate::bestiary_view) fn mode_report(repo: &std::path::Path, read: Read<'_>, monster: &str,
        entry: super::mode_missile::ModeMissile, entity: &str, actor: &ActorSet, world0: &M4) -> Result<String, String>
    {
        use super::skull::{PreviewAim, PreviewTarget, SkullSpawn};
        use d2r_game::missile_collision::EndKind;
        let cast = Self::load_mode(read, monster, entry, entity, actor)?;
        if cast.slot != 0 || cast.clip() != entry.action.clip() || !(cast.launch_s > 0.0 && cast.launch_s < cast.duration) {
            return Err(format!("slot {} clip {} launch {} duration {}", cast.slot, cast.clip(), cast.launch_s, cast.duration));
        }
        if cast.start_sound.is_some() || cast.overlay.is_some() {
            return Err(format!("start sound {:?} or overlay present", cast.start_sound));
        }
        let mut contacts = Vec::new();
        for target in [None, Some(14.0)] {
            let aim = PreviewAim::from_actor_world(world0, cast.target_hd)?;
            let receiver = target.map(|distance: f32| PreviewTarget {
                position_hd: [aim.center[0] + distance * aim.forward[0], world0[13], aim.center[1] + distance * aim.forward[1]],
                size: 2, alive: true, hostile: true, attackable: true });
            let origin = [world0[12], world0[13], world0[14]];
            let path = SkullFlight::trace_aim(&cast.row, origin, aim.with_receiver(receiver)?)?;
            // A row without CollideKill (mummy1 / mummyex breath) passes through the receiver and
            // ends at the stage barrier, as the gameplay tracer runs it.
            let stops = receiver.is_some() && cast.row.collide_kill;
            let kind = if stops { EndKind::Unit } else { EndKind::Barrier };
            if path.hits_receiver() != stops || path.contact.end.kind() != kind {
                return Err(format!("target {target:?}: contact {:?} (CollideKill {})", path.contact.end.kind(), cast.row.collide_kill));
            }
            let mut model_start = None;
            if let Some(model) = cast.model.as_ref() {
                let release = cast.release_at(world0);
                let path = SkullFlight::trace_aim(&cast.row, origin, aim.with_receiver(receiver)?)?
                    .with_release(SkullSpawn { origin, release });
                let first = fx::model_world(model, &path, 0.0)?.ok_or("model absent at the launch")?;
                let at = [first[12], first[13], first[14]];
                if let Some(release) = release && at.iter().zip(release).any(|(a, b)| (a - b).abs() > 1.0e-4) {
                    return Err(format!("model {at:?} leaves away from the release {release:?}"));
                }
                if fx::model_world(model, &path, path.contact.time_s() + 0.01)?.is_some() {
                    return Err("model still drawn after the contact".into());
                }
                model_start = Some(std::array::from_fn::<f32, 3, _>(|i| at[i] - origin[i]));
            }
            let spawns = cast.contact_spawns(&path)?;
            let names: Vec<_> = spawns.iter().map(|spawn| cast.children[spawn.child].plan.missile.as_str()).collect();
            contacts.push(format!("{kind:?} tick={} spawns={names:?} hit_sound={:?} model_start={model_start:?}", path.contact.tick, path.hit.hit_sound));
        }
        let playback = fx::mode_playback(repo, &cast, actor, world0)?;
        let children: Vec<_> = cast.children.iter().map(|child| (child.plan.missile.as_str(), child.plan.program.as_str())).collect();
        Ok(format!("host=reuse row={} vel={} range={} entity={} program={} track={:?} launch={:.4}s release={} model={:?} flash={:?} children={children:?} withheld={:?} contacts={contacts:?} {playback} omissions={:?}",
            cast.row.id, cast.row.vel, cast.row.range, cast.flight.entity, cast.flight.program, cast.flight.track_transition, cast.launch_s,
            cast.release.is_some(), cast.model.as_ref().map(|model| model.row.model.as_str()),
            cast.flash.as_ref().map(|flash| (flash.event.program.as_str(), flash.event.bone.as_str(), flash.event.time, flash.life_s)),
            cast.withheld, cast.omissions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::skull::{PreviewAim, PreviewTarget};
    use d2r_game::missile_collision::EndKind;
    use std::path::Path;

    pub(super) const ROWS: [(&str, u16, &str); 26] = [
        ("summoner", 47, "summoner"),
        ("vampire1", 169, "vampire1"), ("vampire2", 169, "vampire1"), ("vampire3", 169, "vampire1"),
        ("vampire4", 169, "vampire1"), ("vampire5", 169, "vampire1"), ("vampire6", 169, "vampire1"),
        ("vampire7", 169, "vampire1"), ("vampire8", 169, "vampire1"), ("vampire9", 169, "vampire1"),
        ("imp1", 299, "imp1"), ("imp2", 299, "imp1"), ("imp3", 299, "imp1"), ("imp4", 299, "imp1"), ("imp5", 299, "imp1"),
        ("imp6", 356, "imp1"), ("imp7", 356, "imp1"), ("imp8", 356, "imp1"), ("warbighead", 422, "warbighead"),
        ("summoner", 55, "summoner"), ("imp1", 283, "imp1"),
        ("hydra1", 337, "hydra1"), ("hydra2", 337, "hydra2"), ("hydra3", 337, "hydra3"),
        ("cr_archer6", 340, "cr_archer1"), ("cr_archer6", 342, "cr_archer1"),
    ];

    #[test]
    fn reuse_entries_cover_only_the_validated_slots() {
        for (monster, id, _) in ROWS {
            let expected = match id { 47 => Some(3), 169 | 337 | 422 => Some(1), 340 => Some(2), 342 => Some(3), 299 | 356 => Some(4), _ => None };
            assert_eq!(slot(monster, id), expected, "{monster} {id}");
        }
        assert_eq!(slot("imp6", 299), None);
        assert_eq!(slot("imp1", 356), None);
        assert_eq!(slot("vampire1", 47), None);
        assert_eq!(slot("summoner", 422), None);
        assert_eq!(slot("hydra1", 47), None);
        assert_eq!(slot("vampire1", 337), None);
        // MonBow keeps its own model preview; the other archers carry no MonFireArrow slot.
        assert_eq!(slot("cr_archer6", 339), None);
        assert_eq!(slot("cr_archer7", 340), None);
        assert_eq!(slot("cr_archer1", 340), None);
        // cr_archer7 / cr_archer8 carry MonColdArrow / MonFreezingArrow instead (ice_arrow, no TrackReleasePoint).
        assert_eq!(slot("cr_archer7", 342), None);
        assert_eq!(slot("cr_archer6", 341), None);
        assert_eq!(slot("cr_archer7", 343), None);
    }

    /// Hydra attack1 declares PlaySoundByCategory 2 (weapon) and 3 (attack voice) at 0 s. The
    /// Bestiary hands a drawn Reuse clip to sound's unit timeline (`source_categories`), whose
    /// category cue reads the unit's monsounds Weapon1 / Attack1. The hydra row leaves both empty,
    /// so the cues are silent by source; the bolt's own TravelSound and HitSound stay the missile's.
    #[cfg(feature = "map-audio")]
    #[test]
    #[ignore = "requires the installed Hydra timelines and monster sound tables"]
    fn installed_hydra_attack_categories_resolve_to_empty_monsounds() {
        use d2r_audio::tables as t;
        let game = d2r_assets::gamefiles::require();
        let read = |path: &str| game.read(path).map_err(|e| format!("{path}: {e}")).unwrap();
        let (monstats, monsounds) = (t::Tsv::parse(&read(t::MONSTATS_TXT)), t::Tsv::parse(&read(t::MONSOUNDS_TXT)));
        for rig in HYDRAS {
            let path = format!("data/hd/character/enemy/{rig}/animation/combined.timelines");
            let timeline: serde_json::Value = serde_json::from_slice(&read(&path)).unwrap();
            let cues: Vec<(i64, f64)> = timeline["timelines"]["attack1"]["animationEvents"].as_array().unwrap().iter()
                .filter(|e| e["type"] == "PlaySoundByCategory")
                .map(|e| {
                    let param = |n: &str| e["eventParams"].as_array().unwrap().iter().find(|p| p["parameterName"] == n).unwrap()["value"].as_i64().unwrap();
                    assert_eq!(param("volume"), -1, "{rig}: the selected volume");
                    (param("category"), e["eventTimestamp"].as_f64().unwrap())
                })
                .collect();
            assert_eq!(cues, [(2, 0.0), (3, 0.0)], "{rig}: attack1 category cues");
            let row = t::monster_sounds(&monstats, &monsounds, rig).unwrap();
            assert_eq!(row.monsound, "hydra", "{rig}");
            assert!(row.weapon[0].is_none() && row.attack[0].is_none(), "{rig}: Weapon1 / Attack1 {:?} {:?}", row.weapon, row.attack);
        }
    }

    #[test]
    #[ignore = "requires the installed casters and their missile, timeline and overlay sources"]
    fn installed_reuse_routes_and_contacts() {
        let game = d2r_assets::gamefiles::require();
        let read = |path: &str| game.read(path).map_err(|e| format!("{path}: {e}"));
        let repo = std::env::var_os("D2R_ROOT").expect("set D2R_ROOT to the repository path");
        let repo = Path::new(&repo);
        let mut actors = std::collections::BTreeMap::new();
        for (monster, id, rig) in ROWS.into_iter().filter(|(monster, id, _)| slot(monster, *id).is_some()) {
            let actor = actors.entry(rig).or_insert_with(||
                crate::bestiary_view::load_preview_actor(repo, rig, None, None, &wgpu::Limits::default()).unwrap());
            let cast = ReuseCast::load(&read, monster, id, &actor.entity_path, &actor.set).unwrap();
            assert_eq!(Some(cast.slot), slot(monster, id));
            assert!(cast.launch_s > 0.0 && cast.launch_s < cast.duration && cast.pose_seconds(0.0) == 0.0);
            let children: Vec<_> = cast.children.iter().map(|child| child.plan.missile.as_str()).collect();
            match id {
                47 => {
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("cast", 62, 20, 50));
                    assert!((cast.launch_s - 8.0 / 25.0).abs() < 1.0e-6);
                    let flash = cast.flash.as_ref().unwrap();
                    assert_eq!((flash.event.bone.as_str(), flash.life_s), ("staff_M_JNT", None));
                    assert_eq!(cast.start_sound.as_deref(), Some("sorceress_cast_fire"));
                    assert!(cast.overlay.is_none() && cast.omissions.iter().any(|o| o.contains("fire_cast_2")));
                }
                169 => {
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("cast", 129, 14, 30));
                    assert!(cast.flash.as_ref().is_some_and(|flash| flash.wrist.is_some()));
                    assert!(cast.overlay.is_none() && cast.start_sound.is_none());
                    // Source-filter predicate: the VampireFireball explosion entry passes and the
                    // default does not; the disc's VampireFireball entry is empty (withheld).
                    assert_eq!(children, ["explodingarrowexp"]);
                    assert!(cast.children[0].plan.program.ends_with("/vfx_exp_arrow_explode_vampire_fireball.particles"));
                    assert_eq!(cast.withheld, ["fireexplosion2"]);
                    assert!(cast.omissions.iter().any(|o| o.contains("fire_arrow_explode_2.json: the entry selected for VampireFireball has an empty VFX filename")));
                }
                337 => {
                    // missiles.txt hydra (247): Vel 16, Range 30, the firebolt entity and its 0.5 s track.
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("attack1", 247, 16, 30));
                    assert_eq!((cast.flight.missile.as_str(), cast.flight.entity.as_str(), cast.flight.track_transition), ("hydra", "firebolt", Some(0.5)));
                    assert!((cast.launch_s - 0.4).abs() < 1.0e-6, "{monster}: attack1 release point");
                    // Release (0, 6, 0) x root scale 0.8 from the unit root (accepted y = 4 + 0.8 x blend).
                    let Some(ReleasePoint::Root(offset)) = cast.release else { panic!("{monster}: root release") };
                    assert!(offset.iter().zip([0.0, 4.8, 0.0]).all(|(a, b)| (a - b).abs() < 1.0e-5), "{offset:?}");
                    let flash = cast.flash.as_ref().unwrap();
                    assert_eq!(flash.event.bone, "Head_JawSHJnt");
                    assert!(flash.oriented && flash.event.program.ends_with("vfx_hydra1_muzzleFlash.particles"));
                    // Zero authored duration, no hard kill: no teardown, the program's own one-shot ends it.
                    assert!((flash.event.time - 0.45).abs() < 1.0e-6 && flash.event.duration == 0.0 && !flash.event.hard_kill);
                    assert_eq!(flash.life_s, None, "{monster}: natural one-shot muzzle");
                    assert!(cast.overlay.is_none() && cast.start_sound.is_none() && cast.withheld.is_empty());
                    assert_eq!(children, ["fireexplode"]);
                    assert!(cast.children[0].plan.program.ends_with("/vfx_fire_arrow_explode_2.particles"));
                }
                340 => {
                    // missiles.txt firearrow (12): Vel 24, Range 40, the fire_arrow entity and its 0.5 s track.
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("attack1", 12, 24, 40));
                    assert_eq!((cast.flight.missile.as_str(), cast.flight.entity.as_str(), cast.flight.track_transition), ("firearrow", "fire_arrow", Some(0.5)));
                    assert_eq!(cast.flight.program, "data/hd/vfx/particles/missiles/fire_arrow/fx_fire_projectile_arrow.particles");
                    // cr_archer1 attack1 release: L_weapon_attach at 1/6 s (the MonBow preview's value).
                    assert!((cast.launch_s - 1.0 / 6.0).abs() < 1.0e-4, "{monster}: attack1 release point");
                    assert!(matches!(cast.release, Some(ReleasePoint::Bone(_))), "{monster}: bone release");
                    assert!(cast.flash.is_none() && cast.overlay.is_none() && cast.start_sound.is_none() && cast.withheld.is_empty());
                    assert_eq!(children, ["fireexplode"]);
                    assert!(cast.children[0].plan.program.ends_with("/vfx_fire_arrow_explode_2.particles"));
                    // fire_arrow.json entity_model: arrow.model at (0, 5, -0.35), identity, scale 1, its own
                    // 0.5 s track; UnitRoot rotationOverride 45 degrees, doNotInheritRotation false.
                    let model = cast.model.as_ref().expect("fire_arrow model entity");
                    assert!(model.row.model.starts_with("data/hd/missiles/arrow/arrow"), "{}", model.row.model);
                    assert_eq!((model.row.position, model.row.orientation, model.row.scale), ([0.0, 5.0, -0.35], [0.0, 0.0, 0.0, 1.0], [1.0; 3]));
                    assert!(!model.row.do_not_inherit_rotation && model.track.is_some_and(|track| (track - 0.5).abs() < 1.0e-6));
                    assert!(cast.omissions.iter().any(|o| o.contains("ModelFadeIn")));
                    assert!(cast.omissions.iter().any(|o| o.starts_with("cltstfunc 11")));
                }
                342 => {
                    // missiles.txt explodingarrow (41): the firearrow flight values on the same entity and model.
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("attack1", 41, 24, 40));
                    assert_eq!((cast.flight.missile.as_str(), cast.flight.entity.as_str(), cast.flight.track_transition), ("explodingarrow", "fire_arrow", Some(0.5)));
                    assert_eq!(cast.flight.program, "data/hd/vfx/particles/missiles/fire_arrow/fx_fire_projectile_arrow.particles");
                    assert!((cast.launch_s - 1.0 / 6.0).abs() < 1.0e-4, "{monster}: attack1 release point");
                    assert!(matches!(cast.release, Some(ReleasePoint::Bone(_))), "{monster}: bone release");
                    assert!(cast.flash.is_none() && cast.overlay.is_none() && cast.start_sound.is_none() && cast.withheld.is_empty());
                    // The Fire Ball contact: ExplosionMissile, then the client hit 1 disc child; default entries.
                    assert_eq!(children, ["explodingarrowexp", "fireexplosion2"]);
                    assert!(cast.children[0].plan.program.ends_with("/vfx_exp_arrow_explode.particles"), "{}", cast.children[0].plan.program);
                    assert!(cast.children[1].plan.program.ends_with("/vfx_fire_arrow_explode_2.particles"), "{}", cast.children[1].plan.program);
                    assert!(cast.model.as_ref().expect("fire_arrow model entity").row.model.starts_with("data/hd/missiles/arrow/arrow"));
                }
                422 => {
                    assert_eq!((cast.clip(), cast.row.id, cast.row.vel, cast.row.range), ("attack2", 734, 20, 50));
                    assert_eq!(cast.flight.missile, "taintedfireball");
                    assert!(cast.flash.is_none() && cast.overlay.is_none() && cast.withheld.is_empty());
                    assert_eq!(cast.start_sound.as_deref(), Some("tainted_cast_fire_hd_1"));
                    assert!(cast.omissions.iter().any(|o| o.contains("fire_cast_2")));
                }
                _ => {
                    assert_eq!((cast.clip(), cast.row.vel, cast.row.range), ("attack1", 20, 80));
                    let expected = if id == 356 { "impmiss21".to_owned() } else { format!("impmiss2{}", &monster[3..]) };
                    assert_eq!(cast.flight.missile, expected);
                    let overlay = cast.overlay.as_ref().unwrap();
                    assert_eq!(overlay.name, "fist_will_cast");
                    assert!(overlay.program.ends_with("vfx_fist_will_cast.particles") && !overlay.hard_kill);
                    assert_eq!(cast.start_sound.as_deref(), Some("sorceress_cast_fire"));
                    assert!(cast.flash.is_none());
                }
            }
            for target in [None, Some(14.0)] {
                let aim = PreviewAim::from_actor_world(&actor.world0, cast.target_hd).unwrap();
                let receiver = target.map(|distance: f32| PreviewTarget {
                    position_hd: [aim.center[0] + distance * aim.forward[0], actor.world0[13], aim.center[1] + distance * aim.forward[1]],
                    size: 2, alive: true, hostile: true, attackable: true });
                let origin = [actor.world0[12], actor.world0[13], actor.world0[14]];
                let path = SkullFlight::trace_aim(&cast.row, origin, aim.with_receiver(receiver).unwrap()).unwrap();
                assert_eq!(path.hits_receiver(), receiver.is_some(), "{monster} {id}");
                let kind = if receiver.is_some() { EndKind::Unit } else { EndKind::Barrier };
                assert_eq!(path.contact.end.kind(), kind, "{monster} {id}: preview wall must lie within pre-expiry reach");
                if let Some(model) = cast.model.as_ref() {
                    // The model leaves exactly at the release emitter and is gone after the contact.
                    let path = SkullFlight::trace_aim(&cast.row, origin, aim.with_receiver(receiver).unwrap()).unwrap()
                        .with_release(super::super::skull::SkullSpawn { origin, release: cast.release_at(&actor.world0) });
                    let release = cast.release_at(&actor.world0).unwrap();
                    let first = fx::model_world(model, &path, 0.0).unwrap().unwrap();
                    assert!(first[12..15].iter().zip(release).all(|(a, b)| (a - b).abs() < 1.0e-4), "{monster}: {:?} vs {release:?}", &first[12..15]);
                    assert!(fx::model_world(model, &path, path.contact.time_s() + 0.01).unwrap().is_none());
                }
                let spawns = cast.contact_spawns(&path).unwrap();
                let names: Vec<_> = spawns.iter().map(|spawn| cast.children[spawn.child].plan.missile.as_str()).collect();
                match id {
                    169 => assert_eq!(names, ["explodingarrowexp"], "{monster}: the withheld disc must not be placed"),
                    337 | 340 => assert_eq!(names, ["fireexplode"], "{monster}: the ExplosionMissile only"),
                    47 | 342 | 422 => {
                        assert!(cast.children.iter().all(|child| !child.plan.program.contains("vampire")));
                        assert_eq!(names.len(), 30, "{monster}: client hit 1 disc of 29 plus the explosion");
                        assert!(names[..29].iter().all(|name| *name == "fireexplosion2"));
                        assert_eq!(names[29], "explodingarrowexp");
                        let centre = path.impact;
                        assert!(spawns[..29].iter().all(|spawn| (spawn.at[0] - centre[0]).hypot(spawn.at[2] - centre[2]) <= 8.0));
                    }
                    _ => assert_eq!(names, ["shamanexp"]),
                }
                println!("BE {monster} {} slot={} launch={:.6} missile={} contact={:?} tick={} children={children:?} spawns={} hit_sound={:?} omissions={:?}",
                    cast.name, cast.slot, cast.launch_s, cast.flight.missile, kind, path.contact.tick, spawns.len(), path.hit.hit_sound, cast.omissions);
            }
        }
    }
}

/// bestiaryreuse BE6: what a mounted attachment item unit changes on its host, read from the item unit
/// (installed helm rows: full_helm / great_helm for the act5barb and act5hire default `fhm` / `ghm`, and the
/// colbarbthrow / colbarbfrenzy `lit` helms).
///
/// - `ChangeMeshLayersOnAttachComponent` (SOURCE field names): `defaultLayerChange` {`layersToHide`,
///   `layersToShow`}. `playerClassOverrides` is keyed by player class index and replaces the default for that
///   class. The installed entry names give the keys: "0" Amazon, "6" Assassin, "7" Warlock (cap_hat, mask,
///   skull_cap). A Bestiary host is a monster or a hireling and has no class, so the default applies.
///   full_helm and great_helm: hide 32, show 128, no override. The colbarb helms author no layer change.
/// - Target: the HOST body's visible mesh layers. This is a HYPOTHESIS. It is supported by two facts: the
///   overrides are per host class, and the item's own model layers are its `ModelDefinitionComponent`
///   `visibleLayers` (cap_hat 129, the other helms 1). Host mask = `(mask & !hide) | show` for each mounted
///   change, in mount order. The order between two changing items is UNRESOLVED; today there is one helm slot.
/// - `OverrideAttachmentTransformComponent` `playerClassTransforms` is keyed by player class only (full_helm:
///   "0"-"5", "7"; great_helm: "0"-"3", "5", "7"). A monster host therefore keeps the attachment component's own
///   transform (resolved by data, nothing to apply). A player host would read its row with
///   `d2r_render::weaponcast::override_transform`.
/// - The two Colbarb head/lit item effects are qualified separately by the mounted effect bank.
///   Other item ObjectFX remain unsupported.
/// - Off switch: `D2R_BESTIARY_HELM_LAYERS=0` loads no change (the earlier preview: the helm model only).
pub(in crate::bestiary_view) mod attach {
    use serde_json::Value;

    pub const OFF_ENV: &str = "D2R_BESTIARY_HELM_LAYERS";

    /// One `MeshLayerChange` (SOURCE type name).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct LayerChange {
        pub hide: u32,
        pub show: u32,
    }

    impl LayerChange {
        pub fn apply(self, mask: u32) -> u32 {
            (mask & !self.hide) | self.show
        }
    }

    fn components<'a>(unit: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        unit["entities"].as_array().into_iter().flatten()
            .flat_map(|e| e["components"].as_array().into_iter().flatten())
            .filter(move |c| c["type"] == kind)
    }

    fn change(v: &Value) -> Result<LayerChange, String> {
        let field = |name: &str| v[name].as_u64().and_then(|x| u32::try_from(x).ok())
            .ok_or_else(|| format!("MeshLayerChange {name}"));
        Ok(LayerChange { hide: field("layersToHide")?, show: field("layersToShow")? })
    }

    /// The item unit's host layer change for a host of player class `class` (None: a monster or hireling).
    pub fn layer_change(item: &Value, class: Option<u32>) -> Result<Option<LayerChange>, String> {
        let mut found = components(item, "ChangeMeshLayersOnAttachComponent");
        let Some(c) = found.next() else { return Ok(None) };
        if found.next().is_some() {
            return Err("more than one ChangeMeshLayersOnAttachComponent".into());
        }
        let overridden = class.and_then(|class| c["playerClassOverrides"].get(class.to_string()));
        change(overridden.unwrap_or(&c["defaultLayerChange"])).map(Some)
    }

    /// Whether the item unit authors an attachment transform for a host of player class `class`. The rows
    /// are keyed by player class only, so a monster host (None) never has one.
    pub fn transform_override(item: &Value, class: Option<u32>) -> bool {
        class.is_some_and(|class| components(item, "OverrideAttachmentTransformComponent")
            .any(|c| c["playerClassTransforms"].get(class.to_string()).is_some()))
    }

    /// Eligible item units and the program each must declare. The effect bank checks the actual
    /// host, socket and model context before accepting a binding.
    pub fn helm_host(path: &str, program: &str) -> Option<&'static str> {
        let (host, expected) = match path {
            "data/hd/items/armor/helmet/colbarbthrow_helm.json" => ("colbarbthrow", "vfx_colbarbthrow_head_objfx2.particles"),
            "data/hd/items/armor/helmet/colbarbfrenzy_helm.json" => ("colbarbfrenzy", "vfx_colbarb_helm_objfx.particles"),
            _ => return None,
        };
        program.rsplit('/').next()?.eq_ignore_ascii_case(expected).then_some(host)
    }

    fn unsupported(item: &Value, part: &str, code: &str, path: &str) -> Vec<String> {
        components(item, "ObjectEffectDefinitionComponent")
            .filter(|c| part != "head" || code != "lit" ||
                c["filename"].as_str().and_then(|program| helm_host(path, program)).is_none())
            .map(|c| format!("object effect {} not drawn (unsupported item binding)",
                c["filename"].as_str().unwrap_or("?")))
            .collect()
    }

    /// The item unit file of a declared attachment (None: undeclared, or an intentionally empty slot).
    pub fn item_path<'a>(entity: &'a Value, part: &str, code: &str) -> Option<&'a str> {
        components(entity, "UnitAttachmentComponent")
            .find(|c| c["part"] == part && c["variant"] == code)
            .and_then(|c| c["filename"].as_str()).filter(|path| !path.is_empty())
    }

    /// The host layer changes of every declared attachment of one unit, and the mask its body draws with.
    #[derive(Clone, Debug, Default)]
    pub struct HostLayers {
        /// The union of the host models' `visibleLayers` before any admission.
        pub base: u32,
        /// (part, code, change) of the declared attachments that change host layers.
        pub changes: Vec<(String, String, LayerChange)>,
    }

    impl HostLayers {
        /// Reads every declared attachment item. Returns the changes and a note per item that could not be
        /// read, or that has a component the mount does not draw.
        pub fn load(
            entity: &[u8],
            base: u32,
            declared: &[(String, String)],
            read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
            class: Option<u32>,
        ) -> (Self, Vec<String>) {
            let mut out = Self { base, changes: Vec::new() };
            let mut notes = Vec::new();
            if std::env::var(OFF_ENV).is_ok_and(|v| v.trim() == "0") {
                return (out, notes);
            }
            let Ok(entity) = serde_json::from_slice::<Value>(entity) else { return (out, notes) };
            for (part, code) in declared {
                let Some(path) = item_path(&entity, part, code) else { continue };
                let item = match read(path).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| format!("{path}: {e}"))) {
                    Ok(item) => item,
                    Err(e) => {
                        notes.push(format!("{part} {code} layer change not read: {e}"));
                        continue;
                    }
                };
                match layer_change(&item, class) {
                    Ok(Some(change)) => out.changes.push((part.clone(), code.clone(), change)),
                    Ok(None) => {}
                    Err(e) => notes.push(format!("{part} {code} {path}: {e}")),
                }
                notes.extend(unsupported(&item, part, code, path).into_iter().map(|n| format!("{part} {code}: {n}")));
            }
            (out, notes)
        }

        /// The layers any declared attachment may show. They are admitted into the host models before the
        /// body loads, because a mesh outside a model's `visibleLayers` is dropped at load.
        pub fn admitted(&self) -> u32 {
            self.changes.iter().fold(0, |mask, (_, _, change)| mask | change.show)
        }

        /// The host draw mask with the `mounted` (part, code) attachments, applied on top of `timed` (a
        /// timeline mask) or the base. None (no change) when no declared attachment changes layers.
        pub fn mask<'a>(&self, timed: Option<u32>, mounted: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<u32> {
            if self.changes.is_empty() {
                return timed;
            }
            Some(mounted.into_iter().fold(timed.unwrap_or(self.base), |mask, (part, code)| {
                self.changes.iter().find(|(p, c, _)| p == part && c == code).map_or(mask, |(_, _, change)| change.apply(mask))
            }))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        /// Authored: the field layout of the installed helm item units, with made-up layer values.
        fn helm(default: (u32, u32), overrides: Value, transforms: &[&str]) -> Value {
            let transforms: serde_json::Map<String, Value> = transforms.iter().map(|k| (k.to_string(), json!({}))).collect();
            json!({"entities": [{"name": "entity_root", "components": [
                {"type": "ChangeMeshLayersOnAttachComponent", "name": "entity_root_ChangeMeshLayersOnAttach",
                 "defaultLayerChange": {"type": "MeshLayerChange", "layersToHide": default.0, "layersToShow": default.1},
                 "playerClassOverrides": overrides},
                {"type": "OverrideAttachmentTransformComponent", "playerClassTransforms": transforms}]},
                {"name": "entity_model", "components": [{"type": "ModelDefinitionComponent", "visibleLayers": 1}]}]})
        }

        #[test]
        fn layer_change_reads_the_default_and_a_class_override() {
            let item = helm((4, 16), json!({"3": {"type": "MeshLayerChange", "layersToHide": 4, "layersToShow": 8}}), &["3"]);
            assert_eq!(layer_change(&item, None).unwrap(), Some(LayerChange { hide: 4, show: 16 }), "a monster host: the default");
            assert_eq!(layer_change(&item, Some(3)).unwrap(), Some(LayerChange { hide: 4, show: 8 }));
            assert_eq!(layer_change(&item, Some(2)).unwrap(), Some(LayerChange { hide: 4, show: 16 }));
            assert!(!transform_override(&item, None), "no class key for a monster host");
            assert!(transform_override(&item, Some(3)) && !transform_override(&item, Some(2)));
            let bare = json!({"entities": [{"components": [{"type": "ModelDefinitionComponent"}]}]});
            assert_eq!(layer_change(&bare, None).unwrap(), None);
            let broken = json!({"entities": [{"components": [{"type": "ChangeMeshLayersOnAttachComponent", "defaultLayerChange": {"layersToHide": 4}}]}]});
            assert!(layer_change(&broken, None).is_err());
        }

        #[test]
        fn host_mask_applies_only_mounted_changes() {
            let layers = HostLayers { base: 1 | 4, changes: vec![("head".into(), "aaa".into(), LayerChange { hide: 4, show: 16 })] };
            assert_eq!(layers.admitted(), 16);
            assert_eq!(layers.mask(None, []), Some(5), "the admitted layer stays hidden without the item");
            assert_eq!(layers.mask(None, [("head", "aaa")]), Some(1 | 16));
            assert_eq!(layers.mask(None, [("head", "bbb"), ("rhand", "aaa")]), Some(5));
            assert_eq!(layers.mask(Some(1 | 4 | 2), [("head", "aaa")]), Some(1 | 2 | 16), "on top of a timeline mask");
            let none = HostLayers { base: 1, changes: Vec::new() };
            assert_eq!(none.mask(None, [("head", "aaa")]), None, "no declared change keeps the earlier draw");
            assert_eq!(none.mask(Some(3), []), Some(3));
        }

        #[test]
        fn load_reads_declared_items_and_reports_object_effects() {
            let entity = json!({"entities": [{"components": [
                {"type": "UnitAttachmentComponent", "part": "head", "variant": "aaa", "filename": "items/a.json"},
                {"type": "UnitAttachmentComponent", "part": "head", "variant": "bbb", "filename": "items/b.json"},
                {"type": "UnitAttachmentComponent", "part": "head", "variant": "nil", "filename": ""}]}]});
            let b = json!({"entities": [{"components": [{"type": "ObjectEffectDefinitionComponent", "filename": "fx/b.particles"}]}]});
            let read = |path: &str| -> Result<Vec<u8>, String> {
                match path {
                    "items/a.json" => Ok(serde_json::to_vec(&helm((4, 16), json!({}), &[])).unwrap()),
                    "items/b.json" => Ok(serde_json::to_vec(&b).unwrap()),
                    other => Err(format!("{other} missing")),
                }
            };
            let declared = [("head", "aaa"), ("head", "bbb"), ("head", "nil"), ("head", "ccc")].map(|(p, c)| (p.to_owned(), c.to_owned()));
            let (layers, notes) = HostLayers::load(&serde_json::to_vec(&entity).unwrap(), 1, &declared, &read, None);
            assert_eq!(layers.changes, vec![("head".to_owned(), "aaa".to_owned(), LayerChange { hide: 4, show: 16 })]);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with("head bbb: object effect fx/b.particles not drawn"), "{notes:?}");
        }

        /// Prints, does not assert guessed counts: the installed default-helm hosts, their head attachments'
        /// layer change, transform override and undrawn components, and which mesh render layers the host
        /// models carry (the GR2 layers are not known from the JSON).
        #[test]
        #[ignore = "requires the installed act5barb / act5hire / colbarb units, their helm items and models"]
        fn installed_default_helm_host_layers() {
            let game = d2r_assets::gamefiles::require();
            let read = |path: &str| game.read(path).map_err(|e| format!("{path}: {e}"));
            for hd in ["act5barb1", "act5barb2", "act5barb3", "act5hire1", "colbarbthrow", "colbarbfrenzy"] {
                let entity = read(&format!("data/hd/character/enemy/{hd}.json")).unwrap();
                let unit: Value = serde_json::from_slice(&entity).unwrap();
                let declared: Vec<(String, String)> = components(&unit, "UnitAttachmentComponent")
                    .filter(|c| c["part"] == "head")
                    .filter_map(|c| Some(("head".to_owned(), c["variant"].as_str()?.to_owned()))).collect();
                let definition = d2r_assets::actor::read_actor_definition_where(&entity, &|_, _| true).unwrap();
                let base = definition.models.iter().fold(0, |mask, model| mask | model.visible_layers);
                let (layers, notes) = HostLayers::load(&entity, base, &declared, &read, None);
                for (_, code) in &declared {
                    let item: Value = serde_json::from_slice(&read(item_path(&unit, "head", code).unwrap()).unwrap()).unwrap();
                    assert!(!transform_override(&item, None), "{hd} {code}: a monster host has no class transform");
                }
                let mut mesh_layers = std::collections::BTreeMap::<u32, usize>::new();
                for model in &definition.models {
                    let Ok(path) = d2r_assets::actor::diagnostic_lod_path(&model.logical_filename, 0) else { continue };
                    let Ok(bytes) = read(&path) else { continue };
                    let mut reader = d2r_assets::gr2::Reader::new(&bytes).unwrap();
                    for mesh in d2r_assets::model::read_model(&mut reader).unwrap().meshes {
                        *mesh_layers.entry(mesh.render_layer).or_default() += 1;
                    }
                }
                let mounted: Vec<(&str, &str)> = layers.changes.iter().map(|(p, c, _)| (p.as_str(), c.as_str())).take(1).collect();
                println!("bestiaryreuse helm layers {hd}: base {base:#x} declared {declared:?} changes {:?} admitted {:#x} \
                    mask without {:?} with first {:?} host mesh layers {mesh_layers:?} notes {notes:?}",
                    layers.changes, layers.admitted(), layers.mask(None, []), layers.mask(None, mounted));
            }
        }
    }
}
