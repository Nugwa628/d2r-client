//! bestiary slice 3: the Bestiary render view. The selected monster is drawn into the page's render view
//! rect with the shared unit path (ActorSet load, ActorGpu with the Standard pipeline and the
//! environment's unit bank), into its own offscreen targets with its own bank ring and camera, then composited
//! into the visible part of the rect under the page's open lists and tooltips.
//!
//! - Load: off the frame thread (one worker per selection or weapon change); the GPU side binds on the next
//!   frame. Animation changes need no reload (every HD clip of the unit is loaded).
//! - Lighting: the unit stands at the player's feet in the world (donor window and environment rows of that
//!   place, as the monsters there); the camera is the view's own (HOST, new work): front three-quarter view,
//!   framed on the neutral and the current clip.
//! - Tone mapping: the regular view uses its existing host curve. Cinematic View
//!   carries each installed menu's bloom, atmosphere and LUT through the original display chain.
//! - Resources: one unit at a time. Backdrops remain resident until the page closes.
//! - Off switch: `D2R_BESTIARY_VIEW=0` (the page then says the view is not drawn).
//! - Verification aid (AUTHORED): `D2R_BESTIARY_SCRIPT="<frame>:<monster name>[;...]"` opens the page at
//!   that UI frame and selects the monster (for headless holds).
use crate::bestiary_shadow::{self as shadow, CasterInputs, KeyCaster};
use crate::bestiary_chaos::{ChaosStage, StageInputs};
use crate::bestiary_orbit::{Orbit, OrbitCamera};
use crate::bestiary_stage::{mul4, orbit_camera, project_point, projected_fill, translation, FocusCrop, LevelMeta, OrbitFit, Stage, Status, STAGE_PITCH_DEG};
use crate::bestiary_stage::{stage_override, StageKind};
use crate::bestiary_stone::{self as stone, SkillDisplacement, StoneStage};
use crate::ui::BestiaryUi;
use glam::{Mat4, Vec2, Vec3};
use d2r_assets::actor::{ActorDefinition, read_actor_definition, read_actor_definition_part_selection, read_actor_definition_parts, read_actor_definition_where};
use d2r_render::map_actor::{actor_source_bank, actor_world, donor, donor_inputs, facing_yaw, upload_textures, ActorGpu, ActorSet, ModelInstances, PreviewAnimation, TerrainWindows, MODEL_FORWARD};
use d2r_render::map_cows::{attachment, attachment_component, attachment_with_default, entity_path, item_models, ReadSource, SHIELD_SOCKET};
use d2r_render::map_environment::MapEnvironment;
use d2r_render::map_lights::MapLightSources;
use d2r_render::map_actor_shadow::CasterPrograms;
use d2r_render::map_assao::{AoQuality, AssaoPrograms, MapAssao};
use d2r_render::map_hair::{HairGpu, ActorHairPrograms, HairShared};
use d2r_render::map_shadows as sh;
use d2r_render::map_standard::{standard_directional_set_guards, StandardPipeline, StandardWindow, STANDARD_UNIT_LIGHT};
use d2r_render::map_terrain::{scene_depth_format, BankRing, HOST_DEPTH};
use d2r_render::standard_rock_component::AuthoredFrame;
use d2r_render::weaponcast::{ItemRig, WeaponClass};
use d2r_ui::bestiary::{BlockPreview, CinematicCameraMode, CinematicLensSettings, CinematicViewport, HeroShowcase, PreviewRequest, PreviewStage, PreviewViewport, SelectedSkill, View, PREVIEW_TILT_DEG, PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN};
use d2r_ui::draw::{DrawList, Rect};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[path = "bestiary_arach_visibility.rs"]
mod arach_visibility;

#[path = "bestiary_parts.rs"]
mod parts;
use parts::PartRequest;

#[path = "bestiary_ghostly_prep.rs"]
mod ghostly_prep;
#[path = "bestiary_select_prep.rs"]
mod select_prep;

#[path = "bestiary_light.rs"]
pub(crate) mod light;

#[path = "bestiary_cinematic.rs"]
pub(crate) mod cinematic;
pub(crate) use cinematic::Experiment as CinematicExperiment;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CinematicFitKey {
    act: u8,
    selection: u64,
    extent: (u32, u32),
    clear_x: u32,
    fit_epoch: u64,
}

fn supported_skill(monster: &str, skill: SelectedSkill) -> bool {
    if skills::duriel::freeze::supports(monster, skill.skill_id, skill.monstats_slot) { return true; }
    if skills::duriel::jab::supports(monster, skill.skill_id, skill.monstats_slot) { return true; }
    if skills::duriel::charge::supports(monster, skill.skill_id, skill.monstats_slot) || skills::duriel::supports(monster, skill.skill_id, skill.monstats_slot) { return true; }
    if let Some(slot) = skills::andariel::slot(monster, skill.skill_id) { return slot == skill.monstats_slot; }
    if let Some(slot) = skills::mephisto::slot(monster, skill.skill_id) { return slot == skill.monstats_slot; }
    if let Some(slot) = skills::diablo::slot(monster, skill.skill_id) {
        return slot == skill.monstats_slot;
    }
    if let Some(slot) = skills::curse::slot(monster, skill.skill_id) {
        return slot == skill.monstats_slot;
    }
    match u32::from(skill.skill_id) {
        d2r_render::map_avatar::DIAB_RUN => skills::supports(monster, "DiabRun", skills::DIAB_RUN_MODE),
        skills::skull::SKULL_SKILL => skills::supports(monster, "DoomKnightMissile", "S1"),
        id if id == u32::from(skills::arrow::QUICK_STRIKE) => skills::arrow::supports(monster, "Quick Strike", "seq_brquickstrike"),
        id if id == u32::from(skills::arrow::MON_BOW) => skills::arrow::slot(monster, skill.skill_id) == Some(skill.monstats_slot),
        _ if skills::glacial::supports(monster, skill.skill_id) => true,
        _ if skills::reuse::slot(monster, skill.skill_id).is_some() => skills::reuse::slot(monster, skill.skill_id) == Some(skill.monstats_slot),
        _ if skills::succubus::slot(monster, skill.skill_id).is_some() => skills::succubus::slot(monster, skill.skill_id) == Some(skill.monstats_slot),
        _ if skills::frost_nova::supports(monster, skill.skill_id) => {
            skills::frost_nova::slot(monster) == Some(skill.monstats_slot)
        }
        _ => skills::shaman::skill_name(skill.skill_id)
            .is_some_and(|name| skills::shaman::supports(monster, name, skills::shaman::SEQUENCE)),
    }
}

fn view_skill_is_run(skill: SelectedSkill) -> bool {
    u32::from(skill.skill_id) == d2r_render::map_avatar::DIAB_RUN
}

fn preview_start(previous: Option<Instant>, sampled: Instant, drawn: Instant, after_draw: bool) -> Instant {
    previous.unwrap_or(if after_draw { drawn } else { sampled })
}

fn skill_audio_frame(selection: Option<u64>) {
    #[cfg(feature = "map-audio")]
    crate::audio::bestiary_skill_frame(selection);
    #[cfg(not(feature = "map-audio"))]
    let _ = selection;
}

fn skill_one_shot(serial: u64, name: &str, world: [f32; 3]) {
    #[cfg(feature = "map-audio")]
    crate::audio::bestiary_skill_sound(
        serial, crate::audio::BestiarySkillSound::OneShot { name: name.into(), world },
    );
    #[cfg(not(feature = "map-audio"))]
    let _ = (serial, name, world);
}

fn run_target() -> f32 {
    static TARGET: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *TARGET.get_or_init(|| std::env::var("D2R_BESTIARY_RUN_TARGET").ok().and_then(|s| s.parse().ok())
        .filter(|x| (1. ..=240.).contains(x)).unwrap_or(skills::DEFAULT_TARGET_HD))
}

fn skull_audio(serial: u64, cue: skills::skull::fx::SkullCue<'_>) -> Option<f64> {
    use skills::skull::fx::SkullCue;
    let receiver_hit = match &cue { SkullCue::ReceiverHit(time) => Some(*time), SkullCue::Contact { receiver_hit, .. } => *receiver_hit, _ => None };
    #[cfg(feature = "map-audio")]
    {
        use crate::audio::{bestiary_skill_sound, BestiarySkillSound as Sound};
        let play = |sound| bestiary_skill_sound(serial, sound);
        match cue {
            SkullCue::ReceiverHit(_) => {},
            SkullCue::Launch { cycle, name, at } => play(Sound::StartTravel { token: cycle, name: name.into(), world: at }),
            SkullCue::Follow { cycle, at } => play(Sound::MoveTravel { token: cycle, world: at }),
            SkullCue::Contact { cycle, hit_sound, at, .. } => {
                play(Sound::MoveTravel { token: cycle, world: at });
                play(Sound::EndTravel { token: cycle });
                if let Some(name) = hit_sound { skill_one_shot(serial, name, at); }
            }
        }
    }
    #[cfg(not(feature = "map-audio"))]
    let _ = (serial, cue);
    receiver_hit
}

fn diablo_audio(serial: u64, cue: skills::diablo::DiabloCue) -> bool {
    use skills::diablo::DiabloCue;
    match cue {
        DiabloCue::OneShot { name, at } => skill_one_shot(serial, &name, at),
        DiabloCue::TravelStart { token, name, at } => {
            #[cfg(feature = "map-audio")]
            crate::audio::bestiary_skill_sound(
                serial, crate::audio::BestiarySkillSound::StartTravel { token, name, world: at },
            );
            #[cfg(not(feature = "map-audio"))]
            let _ = (token, name, at);
        }
        DiabloCue::TravelEnd { token } => {
            #[cfg(feature = "map-audio")]
            crate::audio::bestiary_skill_sound(
                serial, crate::audio::BestiarySkillSound::EndTravel { token },
            );
            #[cfg(not(feature = "map-audio"))]
            let _ = token;
        }
        DiabloCue::Hit => return true,
    }
    false
}

fn inferno_audio(serial: u64, cue: skills::inferno::InfernoCue) {
    use skills::inferno::InfernoCue;
    if native_drag_trace() {
        match &cue {
            InfernoCue::TravelStart { token, .. } => println!("906 Bestiary Inferno serial={serial} emit tick={token}"),
            InfernoCue::TravelEnd { token } => println!("906 Bestiary Inferno serial={serial} retire travel tick={token}"),
            InfernoCue::TravelMove { .. } => {}
        }
    }
    #[cfg(feature = "map-audio")]
    {
        use crate::audio::{BestiarySkillSound as Sound, bestiary_skill_sound};
        let sound = match cue {
            InfernoCue::TravelStart { token, name, at } => Sound::StartTravel { token, name, world: at },
            InfernoCue::TravelMove { token, at } => Sound::MoveTravel { token, world: at },
            InfernoCue::TravelEnd { token } => Sound::EndTravel { token },
        };
        bestiary_skill_sound(serial, sound);
    }
}

enum PreparedSkill {
    Run(skills::DiabRun),
    Skull(skills::skull::SkullCast, skills::skull::fx::LoadedSkulls),
    Arrow(skills::arrow::ArrowCast, Option<skills::arrow::ArrowPreview>),
    Shaman(skills::shaman::ShamanCast, skills::shaman::fx::ShamanResources, Option<skills::shaman::fx::ShamanPreview>),
    Glacial(skills::glacial::GlacialCast, skills::glacial::fx::GlacialResources, Option<skills::glacial::fx::GlacialPreview>),
    Reuse(skills::reuse::ReuseCast, skills::reuse::fx::ReuseResources, Option<skills::reuse::fx::ReusePreview>),
    Projectile(skills::succubus::ProjectileCast, skills::succubus::fx::ProjectileResources, Option<skills::succubus::fx::ProjectilePreview>),
    FrostNova(skills::frost_nova::FrostNovaCast, skills::frost_nova::fx::FrostNovaResources,
        FrostNovaFraming, Option<skills::frost_nova::fx::FrostNovaPreview>),
    Curse(CurseMode, Vec<[f32; 3]>, Option<skills::curse::fx::CursePreview>),
    Diablo(PreparedDiablo),
    Andariel(skills::andariel::Cast, skills::andariel::Resources, Option<skills::andariel::Preview>),
    DurielFreeze(skills::duriel::freeze::Cast, Option<skills::duriel::freeze::Preview>),
    DurielJab(skills::duriel::jab::Cast, skills::duriel::jab::Playback),
    Duriel(skills::duriel::Cast, Option<skills::duriel::Preview>),
    Mephisto(skills::mephisto::Cast, skills::mephisto::Resources, Option<skills::mephisto::Preview>),
    Inferno(Arc<InfernoSource>, Option<skills::inferno::InfernoPreview>),
}

struct InfernoSource {
    cast: skills::inferno::InfernoCast,
    resources: skills::inferno::InfernoResources,
}

struct PreparedDiablo {
    cast: skills::diablo::DiabloCast,
    resources: skills::diablo::DiabloResources,
    preview: Option<skills::diablo::DiabloPreview>,
    prisons: d2r_render::map_particles::castapi::diabprison::actors::Prisons,
}

enum CurseMode {
    Named(skills::curse::CurseCast, skills::curse::fx::CurseResources),
    Variants(skills::curse::fx::CurseGroup, String),
}

impl CurseMode {
    fn clip(&self) -> &str {
        match self {
            Self::Named(cast, _) => &cast.clip,
            Self::Variants(_, clip) => clip,
        }
    }

    fn actor_pose(&self, serial: u64, elapsed: f64) -> Result<skills::CastPose, String> {
        match self {
            Self::Named(cast, _) => Ok(cast.actor_pose(elapsed)),
            Self::Variants(group, _) => {
                let selection = group.selection(serial, elapsed)?;
                Ok(selection.cast.actor_pose(selection.local_s))
            }
        }
    }

    fn framing_extents(&self) -> ([f32; 3], [f32; 3], Option<[f32; 3]>) {
        match self {
            Self::Named(_, resources) => resources.framing_extents(),
            Self::Variants(group, _) => group.framing_extents(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityChoice {
    Named(SelectedSkill),
    GenericS2,
    /// A plain monstats missile attack of an animation-mode pick (`bestiary_mode_missile`).
    Mode(skills::mode_missile::ModeMissile),
    Hero(HeroShowcase),
}

/// The rig's +Z transformed by the actor world matrix, shared with Stone locomotion.
pub(super) fn actor_forward(world: &[f32; 16]) -> Result<[f32; 2], String> {
    skills::skull::PreviewAim::actor_forward(world)
}

fn activity_choice(monster: &str, mode: &str, selected: Option<SelectedSkill>) -> Option<ActivityChoice> {
    selected.map(ActivityChoice::Named).or_else(|| {
        (mode.eq_ignore_ascii_case("S2") && skills::curse::generic_s2_slots(monster).is_some())
            .then_some(ActivityChoice::GenericS2)
    }).or_else(|| skills::mode_missile::entry(monster, mode).map(ActivityChoice::Mode))
}

impl PreparedSkill {
    /// Retain source assets only. A revisit must create its own playback, particles and reaction.
    fn release_playback(&mut self) {
        match self {
            Self::Run(..) | Self::Skull(..) => {}
            Self::Arrow(_, preview) => *preview = None,
            Self::Shaman(_, _, preview) => *preview = None,
            Self::Glacial(_, _, preview) => *preview = None,
            Self::Reuse(_, _, preview) => *preview = None,
            Self::Projectile(_, _, preview) => *preview = None,
            Self::FrostNova(_, _, _, preview) => *preview = None,
            Self::Curse(mode, _, preview) => {
                *preview = None;
                if let CurseMode::Variants(group, _) = mode {
                    group.reset_playback();
                }
            }
            Self::Diablo(cast) => {
                cast.preview = None;
                cast.prisons = Default::default();
            }
            Self::Andariel(_, _, preview) => *preview = None,
            Self::DurielFreeze(_, preview) => *preview = None,
            Self::DurielJab(_, playback) => *playback = skills::duriel::jab::Playback::new(0),
            Self::Duriel(_, preview) => *preview = None,
            Self::Mephisto(_, _, preview) => *preview = None,
            Self::Inferno(_, preview) => *preview = None,
        }
    }

    fn requires_receiver(&self) -> bool {
        match self {
            Self::Run(..) => false,
            Self::Skull(..) | Self::Arrow(..) | Self::Shaman(..) | Self::Glacial(..) | Self::Reuse(..)
            | Self::Projectile(..) | Self::FrostNova(..) | Self::Curse(..) | Self::Diablo(..) | Self::Andariel(..) | Self::Mephisto(..) | Self::Duriel(..) | Self::DurielFreeze(..) | Self::DurielJab(..) | Self::Inferno(..) => true,
        }
    }

    fn deferred_render_name(&self) -> Option<&'static str> {
        match self {
            Self::Glacial(..) => Some("Glacial Spike"),
            Self::Reuse(cast, ..) => Some(cast.name),
            Self::Projectile(cast, ..) => Some(cast.name()),
            Self::FrostNova(..) => Some("Frost Nova"),
            Self::Curse(..) => Some("curse"),
            Self::Diablo(cast) => Some(cast.cast.render_label()),
            Self::Andariel(cast,..) => Some(cast.name),
            Self::DurielFreeze(..) => Some("MonHolyFreeze"),
            Self::Duriel(cast,_) => Some(cast.label()),
            Self::Mephisto(cast,..) => Some(cast.name),
            Self::Inferno(..) => Some("Inferno"),
            _ => None,
        }
    }
}

enum SkillRead {
    Loading(mpsc::Receiver<Result<PreparedSkill, String>>),
    Ready(Box<PreparedSkill>),
    Failed(String),
}

/// Idle sources for the current actor rig only, across animation/view changes.
#[derive(Default)]
struct SkillSources(Vec<IdleSkillSource>);

struct IdleSkillSource {
    monster: String,
    entity: String,
    skill: ActivityChoice,
    prepared: Box<PreparedSkill>,
}

impl SkillSources {
    fn retain(&mut self, activity: Activity) {
        let SkillRead::Ready(mut prepared) = activity.state else { return };
        if matches!(activity.skill, ActivityChoice::Hero(_)) { return; }
        prepared.release_playback();
        self.0.retain(|source| source.monster != activity.monster || source.entity != activity.entity || source.skill != activity.skill);
        self.0.push(IdleSkillSource {
            monster: activity.monster, entity: activity.entity, skill: activity.skill, prepared,
        });
    }

    fn take(&mut self, monster: &str, entity: &str, skill: ActivityChoice, serial: u64) -> Option<SkillRead> {
        let index = self.0.iter().position(|idle| idle.monster == monster && idle.entity == entity && idle.skill == skill)?;
        let mut prepared = self.0.swap_remove(index).prepared;
        if let PreparedSkill::DurielJab(_, playback) = prepared.as_mut() {
            *playback = skills::duriel::jab::Playback::new(serial);
        }
        Some(SkillRead::Ready(prepared))
    }
}

enum ReceiverRead {
    Loading(mpsc::Receiver<Result<curse_target::Receiver, String>>),
    Ready(Box<curse_target::Receiver>),
    Failed(String),
}

struct Activity {
    serial: u64,
    monster: String,
    entity: String,
    skill: ActivityChoice,
    state: SkillRead,
    direction: [f32; 2],
    framing_yaw: f32,
    projectile_fit: Option<ProjectileFit>,
    projectile_target: Option<projectile_render::Target>,
    previous_elapsed: Option<f32>,
    skull: Option<skills::skull::fx::SkullPreview>,
    receiver_hit: curse_target::HitReaction,
}

impl Activity {
    fn restart(&mut self, serial: u64, direction: [f32; 2], framing_yaw: f32) {
        self.serial = serial;
        self.direction = direction;
        self.framing_yaw = framing_yaw;
        self.projectile_fit = None;
        self.previous_elapsed = None;
        self.receiver_hit = Default::default();
    }
}

#[cfg(test)]
#[test]
fn receiver_reaction_resets_on_selection_change_and_exit() {
    let mut view = BestiaryView::default();
    let activity = view.activity.insert(Activity {
        serial: 1, monster: "diablo".into(), entity: String::new(), skill: ActivityChoice::GenericS2,
        state: SkillRead::Failed(String::new()), direction: [0., 1.], framing_yaw: 0.,
        projectile_fit: None, projectile_target: None, previous_elapsed: None, skull: None, receiver_hit: Default::default(),
    });
    activity.receiver_hit.contact(0.2, 0.5);
    activity.restart(2, [0., 1.], 0.);
    assert_eq!(activity.receiver_hit.age(0.3, 0.5), None);
    activity.receiver_hit.contact(0., 0.5);
    view.clear_activity();
    assert!(view.activity.is_none());
}

struct ProjectileFit {
    viewport: (u32, u32, f32),
    distance_scale: f32,
}

struct FrostNovaFraming {
    flash_mounts: Vec<[f32; 3]>,
}

impl FrostNovaFraming {
    fn load(cast: &skills::frost_nova::FrostNovaCast, actor: &ActorSet) -> Result<Self, String> {
        let flash_mounts = sample_mount(
            actor, d2r_render::map_units::UnitMode::Cast.clip(),
            cast.duration, cast.flash_joint, [0.; 3],
        )?;
        Ok(Self { flash_mounts })
    }

    fn points(&self, resources: &skills::frost_nova::fx::FrostNovaResources, world: &[f32; 16], floor: f32) -> Vec<[f32; 3]> {
        let mut points = Vec::new();
        radial_bounds(&mut points, [world[12], world[13], world[14]], resources.ring_extent(), floor);
        for &mount in &self.flash_mounts {
            radial_bounds(&mut points, transform_point(mount, world), resources.flash_extent(), floor);
        }
        points
    }
}

fn sample_mount(
    actor: &ActorSet, clip: &str, duration: f32, joint: usize, offset: [f32; 3],
) -> Result<Vec<[f32; 3]>, String> {
    let ticks = (duration * 60.).ceil() as u32;
    (0..=ticks).map(|tick| {
        let time = (tick as f32 / 60.).min(duration);
        let pose = actor.pose_matrices(clip, time).map_err(|error| error.to_string())?;
        let bone = pose.world.get(joint).ok_or_else(|| format!("{clip}: posed mount joint {joint} unavailable"))?;
        Ok(transform_point(offset, bone))
    }).collect()
}

fn radial_bounds(points: &mut Vec<[f32; 3]>, center: [f32; 3], [radius, min_y, max_y]: [f32; 3], floor: f32) {
    let top = center[1] + max_y;
    if top < floor { return; }
    let bottom = (center[1] + min_y).max(floor);
    // Circumscribe the source radius without fitting the empty corners of a square.
    let step = std::f32::consts::TAU / 64.;
    let outside = radius / (step * 0.5).cos();
    points.extend((0..64).flat_map(|i| {
        let (z, x) = (i as f32 * step).sin_cos();
        [bottom, top].map(|y| [center[0] + x * outside, y, center[2] + z * outside])
    }));
}

pub const ENV: &str = "D2R_BESTIARY_VIEW";
const NATIVE_DRAG_TRACE: &str = "D2R_BESTIARY_NATIVE_DRAG_TRACE";

fn native_drag_trace() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var(NATIVE_DRAG_TRACE).is_ok_and(|v| v == "1"))
}

/// Times per clip the load samples for the clip's extent (slice 6a).
const BOUND_SAMPLES: usize = 8;
/// Directions of the clip's extent: per clip the farthest skinned vertex along each of these (a Fibonacci
/// sphere) is kept, so the framing projects the silhouette's extremes, not box corners (host design).
const CLOUD_DIRS: usize = 192;
/// Fraction of the box filled by the clip's projected bounds under default framing.
pub const FILL: f32 = 0.82;

/// Off switch of the view's animation sounds (slice 4): D2R_BESTIARY_SOUNDS=0.
pub const SOUNDS_ENV: &str = "D2R_BESTIARY_SOUNDS";
/// Unit id of the view's unit in sound's monster tick (outside the registry's ids, which count up from 1).
pub const PREVIEW_ID: u64 = u64::MAX - 1260;

/// slice 4: hands the drawn clip to sound's monster tick (None = silent).
fn sound(c: Option<(&View, &str, f32, f32, [f32; 3], Option<u64>)>) {
    #[cfg(feature = "map-audio")]
    {
        let on = std::env::var(SOUNDS_ENV).map_or(true, |v| v != "0");
        let clip = c.filter(|_| on).map(|(v, clip, t, dur, at, block)| crate::audio::BestiarySoundFrame {
            serial: v.serial,
            block,
            clip: d2r_render::map_units::UnitClip {
                id: PREVIEW_ID,
                monstats: v.monstats_id.clone(),
                hd_dir: v.hd_dir.clone(),
                clip: clip.to_string(),
                t,
                dur,
                looped: true,
                world: at,
            },
        });
        if let Ok(mut g) = crate::audio::PREVIEW_UNIT.lock() {
            *g = clip;
        }
    }
    #[cfg(not(feature = "map-audio"))]
    let _ = c;
}

pub fn enabled() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// What one load produces (worker thread).
struct Loaded {
    zombie: Option<d2r_render::map_zombie_surface::Programs>,
    /// The off-thread Ghostly and Zombie surface preparation of this unit.
    ghost_prep: ghostly_prep::GhostPrep,
    /// The variant body pipeline compiled on the load thread (taken by the first draw).
    variant_pipeline: Option<StandardPipeline>,
    /// Actor and variant mask textures uploaded on the load thread (taken by the first GPU bind).
    uploaded_views: Option<Vec<(String, wgpu::TextureView)>>,
    /// Shared shadow caster pipelines compiled on the load thread (promoted to the view cache).
    caster_shared: Option<(sh::DepthPolicy, Arc<d2r_render::map_actor_shadow::CasterShared>)>,
    /// The unit has drawn a frame (the speculative Ghostly preparation waits for it, so
    /// it never compiles beside the first frame's own work).
    first_drawn: bool,
    inferno: Option<Arc<InfernoSource>>,
    appearance: Option<boss_appearance::Appearance>,
    set: Arc<ActorSet>,
    scale: [f32; 3],
    /// Unit world at the origin (scale, root rotation, the view's facing).
    world0: [f32; 16],
    /// Extreme skinned and equipped weapon vertices sampled over each clip at `world0`.
    clouds: HashMap<String, Bounds>,
    /// Neutral ground-contact footprint in preview-facing world axes.
    stance: [f32; 3],
    caster_programs: Option<CasterPrograms>,
    hair_programs: Option<PreviewHairPrograms>,
    effects: Option<fx::PreparedEffects>,
    timeline: Result<timed_fx::Timelines, (String, String)>,
    timed_effects: BTreeMap<(String, String, String), timed_fx::Load>,
    fallen_decals: fx::fallen_decals::FallenDecals,
    layer_visibility: Option<timed_fx::Visibility>,
    /// bestiaryreuse BE6: the host mesh layers the declared attachments change while mounted (helm
    /// `ChangeMeshLayersOnAttachComponent`), applied to the draw mask with `extras`.
    attach_layers: skills::reuse::attach::HostLayers,
    reported_models: std::collections::BTreeSet<(String, String)>,
    rest_pose: bool,
    entity_path: String,
    animation_path: Option<String>,
    clip_aliases: BTreeMap<String, String>,
    clip_failures: BTreeMap<String, String>,
    selected_weapon: Option<(String, String)>,
    /// The monstats2 component choice (slot, code) `weapon` was mounted from. It differs from the
    /// request in `selected_weapon` when a bare hand left the weapon to the other hand's default;
    /// the Bestiary weapon picker shows it.
    mounted_weapon: Option<(String, String)>,
    source_weapons: Vec<(String, String)>,
    weapon: Option<Weapon>,
    shield: Option<(String, Weapon)>,
    /// Attachments of explicitly chosen parts beside the weapon and the Block shield: (part, code, item).
    extras: Vec<(String, String, Weapon)>,
    /// Every chosen body part is hidden: `set` is the invisible default body kept for the skeleton,
    /// bounds and attachment sockets. Its body, hair, surfaces and shadow are never drawn.
    body_hidden: bool,
    /// Resident Equipment of this entry ([`Resident`]); None: an equipment change reloads.
    resident: Option<Resident>,
    /// Actor, equipment and skill-core bindings use this buffer for the lifetime of this load.
    ring: Option<BankRing>,
    source_shields: Vec<String>,
    note: String,
    ms: f64,
}

#[derive(Debug, PartialEq)]
struct Bounds {
    envelope: Vec<[f32; 3]>,
    reference: Vec<[f32; 3]>,
    feet: Vec<[f32; 2]>,
    /// Head or upper-body centre in the first pose of this clip, in preview-facing axes.
    focus: [f32; 3],
    /// Body centre of the reference pose: the area-weighted median of the visible source
    /// triangles. A tail, wing or weapon moves it far less than it moves the bounding box.
    body: Option<[f32; 3]>,
    head_joint: bool,
    light_head: PreviewHead,
    reference_time: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PreviewHead {
    joint: Option<usize>,
    offset: [f32; 3],
}

impl PreviewHead {
    fn at(&self, bones: &[[f32; 16]], world: &[f32; 16]) -> [f32; 3] {
        let local = self.joint.and_then(|i| bones.get(i))
            .map_or(self.offset, |joint| transform_point(self.offset, joint));
        transform_point(local, world)
    }
}

struct Weapon {
    models: ModelInstances,
    model_count: usize,
    socket: usize,
    local: [f32; 16],
    caster_rules: shadow::ItemRules,
    source_rest_pose: bool,
    animation: Option<BowAnimation>,
}

struct BowAnimation {
    body_states: serde_json::Value,
    rig: ItemRig,
    class: WeaponClass,
    drawn: Option<(String, u32)>,
}

impl BowAnimation {
    fn sample(&self, clip: &str, t: f32) -> Option<(String, f32)> {
        self.rig.item_clip(&self.body_states, self.class, clip, t).map(|(clip, t, _)| (clip, t))
    }
}

/// Resident Equipment switch (default on); `0` loads the exact selection and reloads on every pick.
const RESIDENT_ENV: &str = "D2R_BESTIARY_RESIDENT_PARTS";

fn resident_enabled() -> bool {
    std::env::var(RESIDENT_ENV).map_or(true, |v| v.trim() != "0")
}

/// bestiaryreuse BE6: the monstats2 default shield drawn beside the weapon outside Block (default on);
/// `0` restores the earlier preview, where only Block or an explicit shield choice draws a shield.
const DEFAULT_SHIELD_ENV: &str = "D2R_BESTIARY_DEFAULT_SHIELD";
/// bestiaryreuse BE6: the other hand's monstats2 default item drawn beside a hand weapon (default on);
/// `0` restores the earlier single-weapon preview.
const DEFAULT_HAND_ENV: &str = "D2R_BESTIARY_DEFAULT_HAND";
/// bestiaryreuse BE6: the monstats2 default helm attachment (default on); `0` restores the earlier
/// preview, where only an explicit head choice mounts a helm.
const DEFAULT_HELM_ENV: &str = "D2R_BESTIARY_DEFAULT_HELM";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultHelm {
    Equipped,
    Bare,
    FitOnly,
}

impl DefaultHelm {
    fn for_view(fit_default_helm: bool) -> Self {
        Self::resolve(!env_off(DEFAULT_HELM_ENV), fit_default_helm)
    }

    fn resolve(enabled: bool, fit_default_helm: bool) -> Self {
        if enabled { Self::Equipped }
        else if fit_default_helm { Self::FitOnly }
        else { Self::Bare }
    }
}

fn env_off(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "0")
}

/// bestiaryreuse BE6: the table-default items a unit carries beside its picker weapon
/// (`BodyRules::default_shield` / `default_hand` / `default_head`), read once per load because the
/// rules move into the resident pool.
#[derive(Clone, Debug, Default)]
struct DefaultGear {
    head: Option<String>,
    shield: Option<String>,
    rhand: Option<String>,
    lhand: Option<String>,
}

impl DefaultGear {
    fn of(rules: &parts::BodyRules, parts: &PartRequest, helm: DefaultHelm) -> Self {
        let hands = !env_off(DEFAULT_HAND_ENV);
        Self {
            head: if helm == DefaultHelm::Equipped { rules.default_head(parts) } else { None },
            shield: if env_off(DEFAULT_SHIELD_ENV) { None } else { rules.default_shield(parts) },
            rhand: if hands { rules.default_hand("rhand", parts) } else { None },
            lhand: if hands { rules.default_hand("lhand", parts) } else { None },
        }
    }

    /// (part, code) to mount as ordinary attachments for this weapon: the helm; the shield unless a Block
    /// request supplies one or the weapon holds the shield slot; the other hand only beside a weapon in one
    /// hand.
    fn mounts(&self, block: bool, weapon_parts: &[&str]) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(code) = &self.head {
            out.push(("head", code.clone()));
        }
        if !block && !weapon_parts.contains(&"shield") && let Some(code) = &self.shield {
            out.push(("shield", code.clone()));
        }
        for (part, other, code) in [("lhand", "rhand", &self.lhand), ("rhand", "lhand", &self.rhand)] {
            if weapon_parts.contains(&other) && !weapon_parts.contains(&part) && let Some(code) = code {
                out.push((part, code.clone()));
            }
        }
        out
    }
}

/// One preloaded attachment of a (part, code) choice.
struct PoolItem {
    /// The mounted item (None: an intentionally empty component, or the item is in use); Err: the
    /// mount failure, reported when the choice is picked.
    item: Result<Option<Weapon>, String>,
    /// A withheld bow animation (the source rest pose draws).
    note: Option<String>,
}

/// Visibility of the resident superset body for one selection, parallel to the set's meshes,
/// caster meshes and hair meshes.
#[derive(Clone, Default)]
struct Hidden {
    meshes: Vec<bool>,
    casters: Vec<bool>,
    hair: Vec<bool>,
    /// (mesh, first index) of every hidden drawn group.
    draws: Vec<(usize, u32)>,
    /// Some mesh is hidden.
    any: bool,
    /// Every body and hair mesh is hidden.
    all: bool,
}

/// Resident Equipment of one Bestiary entry: the superset body of every installed part variant
/// (each mesh tagged with its part and variant, `ActorSet::preview_sources`), and every
/// declared part attachment and Block shield, mounted once on the load thread and shared by all
/// combinations (per slot, never per combination). An Equipment pick selects among them on the
/// frame thread: no reload, no loading frame, the skeleton and animation state stay. Dropped with
/// the entry's `Loaded`.
struct Resident {
    rules: parts::BodyRules,
    items: BTreeMap<(String, String), PoolItem>,
    shields: BTreeMap<String, Weapon>,
    /// Pool key of `Loaded::weapon` (the part attachment it was taken from).
    weapon_key: Option<(String, String)>,
    prepared_device: Option<wgpu::Device>,
    hidden: Hidden,
    /// The npc animation class the clips were decoded under (a pick that changes it reloads).
    class: Option<&'static str>,
}

fn push_note(note: &mut String, text: String) {
    if note.is_empty() { *note = text; } else { note.push_str("; "); note.push_str(&text); }
}

/// The HD part of a monstats2 component weapon slot ("" when it has none).
fn weapon_slot_part(slot: &str) -> &'static str {
    match slot {
        "RH" => "rhand",
        "LH" => "lhand",
        "SH" => "shield",
        _ => SOURCE_WEAPON_SLOTS.iter().find(|(key, _)| *key == slot).map_or("", |(_, part)| part),
    }
}

/// The monstats2 component slot of an HD part that mounts a weapon.
fn part_weapon_slot(part: &str) -> Option<&'static str> {
    match part {
        "rhand" => Some("RH"),
        "lhand" => Some("LH"),
        "shield" => Some("SH"),
        other => SOURCE_WEAPON_SLOTS.iter().find(|(_, p)| *p == other).map(|(slot, _)| *slot),
    }
}

/// A Block request whose shield slot is explicitly empty (the viewer's None or a game nil).
fn shield_cleared(parts: &PartRequest) -> bool {
    parts.get("shield").is_some_and(|code| code.is_empty() || parts::nil_code(code))
}

impl Resident {
    /// Models of every pooled item (the bank ring holds the active and the pooled equipment).
    fn pool_models(&self) -> u32 {
        self.items.values().filter_map(|entry| entry.item.as_ref().ok()?.as_ref())
            .chain(self.shields.values()).map(|w| w.model_count as u32).sum()
    }

    fn attachments_failed(&self) -> usize {
        self.items.values().filter(|entry| entry.item.is_err()).count()
    }

    fn visibility(set: &ActorSet, selection: &parts::BodySelection) -> Hidden {
        let sources = &set.preview_sources;
        let flags = |tags: &[(String, String)]| -> Vec<bool> {
            tags.iter().map(|(part, variant)| !parts::BodyRules::shows(selection, part, variant)).collect()
        };
        let (meshes, casters, hair) = (flags(&sources.meshes), flags(&sources.casters), flags(&sources.hair));
        let draws = set.preview_hidden_meshes(&meshes);
        let any = meshes.iter().chain(&hair).any(|&h| h);
        let all = meshes.iter().chain(&hair).all(|&h| h);
        Hidden { meshes, casters, hair, draws, any, all }
    }

    /// Return the active equipment of `l` to the pool.
    fn restore(&mut self, l: &mut Loaded) {
        let weapon = l.weapon.take();
        if let (Some(w), Some(key)) = (weapon, self.weapon_key.take())
            && let Some(entry) = self.items.get_mut(&key)
        {
            entry.item = Ok(Some(w));
        }
        if let Some((code, w)) = l.shield.take() {
            self.shields.insert(code, w);
        }
        for (part, code, w) in l.extras.drain(..) {
            if let Some(entry) = self.items.get_mut(&(part, code)) {
                entry.item = Ok(Some(w));
            }
        }
    }

    /// Take a pooled attachment: None when the choice declares no attachment item.
    fn take(&mut self, part: &str, code: &str) -> Option<Result<(Option<Weapon>, Option<String>), String>> {
        let entry = self.items.get_mut(&(part.to_owned(), code.to_owned()))?;
        Some(match &mut entry.item {
            Ok(item) => Ok((item.take(), entry.note.clone())),
            Err(e) => Err(e.clone()),
        })
    }

    /// The weapon path of `load_parts` over the pool: (mounted part, code, item, bow note).
    fn mount_weapon(&mut self, slot: &str, code: &str, parts: &PartRequest) -> Result<Option<(String, String, Weapon, Option<String>)>, String> {
        let part = weapon_slot_part(slot);
        if part.is_empty() {
            return Err(format!("component slot {slot} has no HD part"));
        }
        let declared = self.rules.source.declares_any_attachment(part, code);
        // A carried prop can be part of the skinned body. Its model is already in this rig.
        if self.rules.is_installed(part, code) && !declared && parts.get(part) == Some(code) {
            return Ok(None);
        }
        // A game nil (or classic bare-hands `bhn`, e.g. act5pow) without an attachment component is the slot's authored empty.
        if (parts::nil_code(code) || code.eq_ignore_ascii_case("bhn")) && !declared {
            return Ok(None);
        }
        match self.take(part, code) {
            Some(Ok((item, note))) => Ok(item.map(|w| (part.to_owned(), code.to_owned(), w, note))),
            Some(Err(e)) => Err(e),
            None if declared => Ok(None),
            None => {
                // A bare hand that declares no HD attachment leaves the weapon to the other hand's
                // installed default (the corrupt rogue archers' LHv bow).
                let e = format!("{part} {code}: the unit declares no attachment");
                let other = match slot { "RH" => "lhand", "LH" => "rhand", _ => return Err(e) };
                if parts.get(other).is_some() {
                    return Err(e);
                }
                let Some(other_code) = self.rules.other_hand_default(other) else { return Err(e) };
                match self.take(other, &other_code) {
                    Some(Ok((Some(w), note))) => {
                        println!("906 bestiary resident: {slot} {code} is a bare hand; mounted the installed default {other} {other_code}");
                        Ok(Some((other.to_owned(), other_code, w, note)))
                    }
                    Some(Err(failure)) => Err(format!("{e}; {other} {other_code}: {failure}")),
                    _ => Err(e),
                }
            }
        }
    }

    /// Select the body and equipment of a request from the resident resources, with the weapon,
    /// Block shield and part attachment rules of `load_parts`. Updates every equipment field
    /// of `l` the Bestiary publishes and returns the note.
    fn apply(&mut self, l: &mut Loaded, weapon: Option<(String, String)>, block: Option<&BlockPreview>, parts: &PartRequest) -> String {
        let gear = DefaultGear::of(&self.rules, parts, DefaultHelm::for_view(false));
        self.apply_gear(l, weapon, block, parts, &gear)
    }

    fn apply_gear(&mut self, l: &mut Loaded, weapon: Option<(String, String)>, block: Option<&BlockPreview>, parts: &PartRequest, gear: &DefaultGear) -> String {
        self.restore(l);
        let (weapon, weapon_cleared) = part_weapon(weapon, parts);
        let selection = self.rules.select(weapon.as_ref(), parts);
        let mut note = String::new();
        let selected_weapon = if weapon_cleared { None } else { weapon.or_else(|| selection.default_weapon.clone()) };
        let mut mounted_weapon = None;
        if let Some((slot, code)) = &selected_weapon {
            match self.mount_weapon(slot, code, parts) {
                Ok(Some((part, mounted_code, w, bow))) => {
                    if let Some(bow) = bow { push_note(&mut note, bow); }
                    mounted_weapon = part_weapon_slot(&part).map(|slot| (slot.to_owned(), mounted_code.clone()));
                    self.weapon_key = Some((part, mounted_code));
                    l.weapon = Some(w);
                }
                Ok(None) => {}
                Err(e) => push_note(&mut note, format!("weapon {slot} {code} not drawn: {e}")),
            }
        }
        l.source_shields = Vec::new();
        if let Some(request) = block {
            let available: Vec<String> = request.candidates.iter().filter(|code| self.shields.contains_key(*code)).cloned().collect();
            let chosen = request.preferred.as_ref().filter(|code| available.contains(*code)).or(available.first()).cloned();
            // The shield slot's None or game nil clears the Block shield, with no default.
            if !shield_cleared(parts) && let Some(code) = chosen && let Some(w) = self.shields.remove(&code) {
                l.shield = Some((code, w));
            }
            l.source_shields = available;
        }
        // Attachments of the other explicitly chosen parts (a helm, the second hand, a shield
        // outside Block). A choice without an attachment component is a body model or an empty slot.
        let weapon_parts: Vec<&'static str> = [selected_weapon.as_ref(), mounted_weapon.as_ref()].into_iter().flatten()
            .filter_map(|(slot, _)| parts::slot_part(slot)).collect();
        for (part, code) in &parts.overrides {
            if code.is_empty() || weapon_parts.contains(&part.as_str()) || (part == "shield" && block.is_some())
                || !self.rules.source.declares_any_attachment(part, code)
            {
                continue;
            }
            match self.take(part, code) {
                Some(Ok((item, bow))) => {
                    if let Some(bow) = bow { push_note(&mut note, bow); }
                    if let Some(item) = item { l.extras.push((part.clone(), code.clone(), item)); }
                }
                Some(Err(e)) => push_note(&mut note, format!("{part} {code} attachment not drawn: {e}")),
                None => {}
            }
        }
        // bestiaryreuse BE6: the monstats2 default helm, shield and other hand beside the weapon
        // (act5barb1 HD fhm and LH axe, act3hire SH buc).
        for (part, code) in gear.mounts(block.is_some(), &weapon_parts) {
            match self.take(part, &code) {
                Some(Ok((item, bow))) => {
                    if let Some(bow) = bow { push_note(&mut note, bow); }
                    if let Some(item) = item { l.extras.push((part.to_owned(), code, item)); }
                }
                Some(Err(e)) => push_note(&mut note, format!("default {part} {code} not drawn: {e}")),
                None => {}
            }
        }
        self.hidden = Self::visibility(&l.set, &selection);
        l.body_hidden = self.hidden.all;
        l.selected_weapon = selected_weapon;
        l.mounted_weapon = mounted_weapon;
        l.note = note.clone();
        note
    }
}

/// Every declared part attachment and Block shield of the unit, mounted once (load thread).
fn resident_pool(
    set: &ActorSet,
    entity: &[u8],
    definition: &ActorDefinition,
    hd_dir: &str,
    rules: &parts::BodyRules,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> (BTreeMap<(String, String), PoolItem>, BTreeMap<String, Weapon>) {
    let mut items = BTreeMap::new();
    for (part, code) in rules.source.attachments() {
        let entry = match mount_part_attachment(set, entity, definition, hd_dir, (part.as_str(), code.as_str()), read) {
            Ok((item, note)) => PoolItem { item: Ok(item), note },
            Err(e) => {
                println!("906 bestiary {hd_dir} resident attachment {part} {code}: {e}");
                PoolItem { item: Err(e), note: None }
            }
        };
        items.insert((part, code), entry);
    }
    let mut shields = BTreeMap::new();
    let unit: serde_json::Value = serde_json::from_slice(entity).unwrap_or_default();
    let components = unit["entities"].as_array().into_iter().flatten()
        .flat_map(|e| e["components"].as_array().into_iter().flatten())
        .filter(|c| c["type"] == "UnitAttachmentComponent" && c["part"] == "shield"
            && c["filename"].as_str().is_some_and(|path| path.starts_with("data/hd/items/armor/shield/")));
    for component in components {
        let Some(code) = component["variant"].as_str() else { continue };
        if shields.contains_key(code) { continue; }
        match attachment_component(component, SHIELD_SOCKET).and_then(|mount| mount_attachment(set, read, mount)) {
            Ok(Some(shield)) => { shields.insert(code.to_owned(), shield); }
            Ok(None) => {}
            Err(e) => println!("906 bestiary {hd_dir} shield {code}: {e}"),
        }
    }
    (items, shields)
}

/// Point a body caster at the resident selection's caster meshes.
fn hide_casters<'a>(caster: &'a mut KeyCaster, resident: Option<&Resident>) -> &'a mut KeyCaster {
    if let Some(actor) = caster.actor.as_mut() {
        actor.hide_meshes(resident.map_or(&[][..], |r| r.hidden.casters.as_slice()));
    }
    caster
}

fn preview_bank_slots(equipment_models: u32) -> u32 {
    // The actor stages one whole bank. Each equipment instance and the single optional
    // skill core can stage a donor bank plus a packed root bank via ModelInstances.
    1 + 2 * (equipment_models + 1)
}

#[derive(Clone, PartialEq)]
enum Subject {
    Monster(String, Option<String>),
    Hero(HeroShowcase),
}

impl Subject {
    fn label(&self) -> &str {
        match self {
            Self::Monster(dir, _) => dir,
            Self::Hero(HeroShowcase::SorceressInferno) => "sorceress-inferno",
        }
    }
}

#[path = "bestiary_boss_appearance.rs"]
mod boss_appearance;
#[path = "bestiary_elite_appearance.rs"]
mod elite_appearance;

#[cfg(test)]
#[path = "bestiary_footing_tests.rs"]
mod footing_tests;
#[cfg(test)]
#[path = "bestiary_focus_probe.rs"]
mod focus_probe;

type Key = (Subject, Option<(String, String)>, Option<BlockPreview>, Option<boss_appearance::Encounter>, bool, PartRequest);
/// Identity of a published part list: the subject and the monstats2 row of its table order.
type PartsKey = (Subject, Option<String>);
type OfferedParts = Vec<(String, Vec<String>)>;

struct RenderView<'a> {
    viewport: PreviewViewport,
    monster: Option<&'a View>,
    subject: Subject,
    source_flying: bool,
    material_variant: Option<elite_appearance::Selection>,
    /// monstats2 row of the encounter's part defaults (`MonStatsEx`, else the monstats `Id`).
    part_row: Option<String>,
}

impl<'a> From<&'a PreviewRequest> for RenderView<'a> {
    fn from(request: &'a PreviewRequest) -> Self {
        let (subject, monster) = match request {
            PreviewRequest::Monster(view) => {
                let row = (view.hd_dir == d2r_bestiary::page::SUICIDE_MINION_HD).then(|| view.monstats_id.clone());
                (Subject::Monster(view.hd_dir.clone(), row), Some(view))
            }
            PreviewRequest::Hero { showcase, .. } => (Subject::Hero(*showcase), None),
        };
        Self { viewport: request.viewport(), monster, subject, source_flying: false, material_variant: None, part_row: None }
    }
}

impl std::ops::Deref for RenderView<'_> {
    type Target = PreviewViewport;
    fn deref(&self) -> &Self::Target { &self.viewport }
}

impl RenderView<'_> {
    fn mode(&self) -> &str { self.monster.map_or("NU", |view| &view.mode) }
    fn clip(&self) -> &str { self.monster.map_or("hth_cast", |view| &view.clip) }
    fn block(&self) -> Option<&BlockPreview> { self.monster.and_then(|view| view.block.as_ref()) }
    fn trace_id(&self) -> &str { self.monster.map_or_else(|| self.subject.label(), |view| &view.monstats_id) }
}

fn preview_history_id(serial: u64, backdrop: u64, palette: Option<u8>) -> u64 {
    (serial * 10 + backdrop) * 32 + palette.map_or(0, |selector| u64::from(selector) + 1)
}

impl Loaded {
    fn update_source_palette(&mut self, selector: u8, wraith: bool) -> bool {
        if !self.appearance.as_mut().is_some_and(|appearance| appearance.select_cached(selector)) {
            return false;
        }
        if wraith && let Some(effects) = self.effects.as_mut() {
            effects.color_variant = Some(i32::from(selector));
        }
        true
    }
}

fn equipped_weapon(weapon: Option<(String, String)>) -> Option<(String, String)> {
    weapon.filter(|(_, code)| !code.is_empty() && code != "nil")
}

/// GPU state of the loaded unit.
struct UnitGpu {
    /// The shown state: Ghostly surfaces drawn.
    ghostly: bool,
    ghost: Option<d2r_render::map_ghostly::Gpu>,
    zombie: Option<d2r_render::map_zombie_surface::Gpu>,
    /// The other state's surfaces, kept bound for the next toggle.
    ghost_parked: Option<d2r_render::map_ghostly::Gpu>,
    zombie_parked: Option<d2r_render::map_zombie_surface::Gpu>,
    /// The bind-time bank and donor images (later Ghostly or Zombie surface binds).
    bind_bank: Vec<u8>,
    donor_images: Vec<(u32, wgpu::TextureView)>,
    /// A requested state not yet shown, and since when.
    ghost_request: Option<(bool, Instant)>,
    views: Vec<(String, wgpu::TextureView)>,
    actor: ActorGpu,
    unmasked_actor: Option<ActorGpu>,
    light: light::PointGrid,
    spot_lights: Option<light::PointGrid>,
    donor: String,
    skinned: Option<(String, u32)>,
    emissive_on: bool,
    uses_variant: bool,
    caster: Option<Result<KeyCaster, String>>,
    hair: Option<Result<Hair, String>>,
    hair_drawn: bool,
    effects: Option<fx::EffectsGpu>,
    /// This frame's secondary transmission when two particle passes resolve over the same preview
    /// HDR target (ambient actor effects with a timed timeline effect or a dedicated skill pass);
    /// the composite multiplies it with the primary transmission.
    layered_transmission: Option<wgpu::TextureView>,
    timed_effects: Option<(Arc<fx::PreparedEffects>, fx::EffectsGpu)>,
    #[cfg(feature = "dlss-nr")]
    nr_velocity: Option<Result<Arc<d2r_render::map_velocity::ActorVelocity>, d2r_render::Error>>,
}

struct ActorHairPipelines {
    device: wgpu::Device,
    formats: [wgpu::TextureFormat; 3],
    shared: Arc<HairShared>,
}

struct PreviewHairPrograms {
    // Scoped to the loaded actor's exact hair programs, meshes and reflectance inputs.
    pipelines: Option<ActorHairPipelines>,
    hair: ActorHairPrograms,
    ao: Option<Arc<AssaoPrograms>>,
    quality: AoQuality,
}

struct Hair {
    gpu: HairGpu,
}

struct Targets {
    hair_ao: Option<(AoQuality, MapAssao)>,
    size: (u32, u32),
    bloom: Option<d2r_render::map_display::PreviewBloom>,
    _hdr: [wgpu::Texture; 2],
    hdr_v: [wgpu::TextureView; 2],
    _depth: wgpu::Texture,
    depth_v: wgpu::TextureView,
}

struct Composite {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    /// 1x1 stand-ins for the stage textures when no stage is drawn (one layout for both).
    _dummy: [wgpu::Texture; 2],
    dummy_v: [wgpu::TextureView; 2],
    /// slice 6b: the stage depth seed pass (stage depth -> the unit's depth before the unit is drawn).
    seed_layout: wgpu::BindGroupLayout,
    seed_pipeline: wgpu::RenderPipeline,
    seed_params: wgpu::Buffer,
    shadow_params: wgpu::Buffer,
    shadow_sampler: wgpu::Sampler,
    dummy_shadow: wgpu::TextureView,
}

/// slice 6b: the stage of one drawn frame (ladder level and its crop in stage texture coordinates).
#[derive(Clone, Copy)]
struct StageDraw {
    level: usize,
    crop_uv: [f32; 4],
    stage_size: (u32, u32),
    shadow: Option<ShadowDraw>,
}


#[derive(Clone, Copy)]
struct ShadowDraw {
    caster_clip: [f32; 16],
    screen_to_world: [f32; 16],
    world_to_shadow: [f32; 16],
    platform: [f32; 4],
}

/// What the last render produced, for the composite of the same frame.
#[derive(Clone)]
struct Drawn {
    area: Rect,
    visible: Rect,
    quads_from: usize,
    /// Horizontal texture range of the rect inside the 16:9 target (the centre strip).
    strip: (f32, f32),
    stage: Option<StageDraw>,
    effects: Option<EffectComposite>,
    displayed: Option<wgpu::TextureView>,
    view: [f32; 16],
    projection: [f32; 16],
    serial: u64,
    history_serial: u64,
}

#[derive(Clone)]
struct EffectComposite {
    transmission: Option<wgpu::TextureView>,
}

/// Combine up to two particle passes resolved onto the same preview HDR target (persistent
/// actor effects plus a timed timeline effect or a dedicated skill pass). The first return value
/// indicates whether Compact compositing needs weighted/additive effect blending and holds the
/// primary transmission view; the second holds the layered transmission multiplied in binding 13
/// when both passes produced transmission views.
fn merge_effect_layers<T>(primary: Option<Option<T>>, secondary: Option<Option<T>>) -> (Option<Option<T>>, Option<T>) {
    match (primary, secondary) {
        (Some(Some(a)), Some(Some(b))) => (Some(Some(a)), Some(b)),
        (Some(None), Some(Some(b))) => (Some(Some(b)), None),
        (Some(a), Some(None)) | (Some(a), None) => (Some(a), None),
        (None, Some(b)) => (Some(b), None),
        (None, None) => (None, None),
    }
}

/// The unit target: 16:9, since the retained lighting packets re-derive only to an extent of their own aspect
/// (renderer_prep check_extent; other aspects UNRESOLVED there). Height = the view height rounded up to a
/// multiple of 9, capped at 2160 (above that the view is sampled up); the rect's centre strip is composited.
pub fn target_size(rect_w: f32, rect_h: f32) -> ((u32, u32), (f32, f32)) {
    let h = ((rect_h.max(9.) / 9.).ceil() as u32 * 9).min(2160);
    let w = h / 9 * 16;
    let strip_w = (rect_w / rect_h.max(1.)) * h as f32 / w as f32;
    let strip_w = strip_w.min(1.);
    ((w, h), (0.5 - strip_w * 0.5, 0.5 + strip_w * 0.5))
}

/// A full turn of the actor about its body axis: every envelope point swept around the
/// vertical line through `axis`, as the circumscribed 16-gon at the point's own height.
fn turn_circles(envelope: &[[f32; 3]], preview_to_world: Mat4, axis: Vec3) -> Vec<Vec3> {
    const SIDES: usize = 16;
    let scale = (std::f32::consts::PI / SIDES as f32).cos().recip();
    envelope.iter().flat_map(|&point| {
        let p = preview_to_world.transform_point3(Vec3::from_array(point));
        let radius = (p.x - axis.x).hypot(p.z - axis.z) * scale;
        (0..SIDES).map(move |side| {
            let (sin, cos) = (std::f32::consts::TAU * side as f32 / SIDES as f32).sin_cos();
            Vec3::new(axis.x + radius * cos, p.y, axis.z + radius * sin)
        })
    }).collect()
}

fn cinematic_extent(rect: Rect, limit: u32) -> (u32, u32) {
    let scale = (limit as f32 / rect.w.max(rect.h)).min(1.);
    ((rect.w * scale).round().max(1.) as u32, (rect.h * scale).round().max(1.) as u32)
}

fn cinematic_model(world: &[f32; 16], stance: [f32; 3], feet: [f32; 3], yaw: f32) -> Result<[f32; 16], String> {
    let [x, z] = actor_forward(world)?;
    let rotation = glam::Mat4::from_rotation_y(yaw - x.atan2(z)).to_cols_array();
    let rotated = mul4(world, &rotation);
    let stance = transform_point(stance, &rotation);
    Ok(translate(&rotated, std::array::from_fn(|axis| feet[axis] - stance[axis])))
}

/// `axis`: the body centre in preview axes ([`body_axis`]). A turn keeps it in place,
/// so the body turns on the spot instead of swinging around a tail or wing tip.
fn cinematic_actor_models(world: &[f32; 16], stance: [f32; 3], authored_yaw: f32, input_yaw: f32, axis: Option<[f32; 3]>)
    -> Result<([f32; 16], [f32; 16]), String>
{
    let framing = cinematic_model(world, stance, [0.; 3], authored_yaw)?;
    let mut posed = if input_yaw == 0. { framing } else {
        cinematic_model(world, stance, [0.; 3], authored_yaw + input_yaw)?
    };
    if let Some(axis) = axis.filter(|_| input_yaw != 0.) {
        let from_preview = Mat4::from_cols_array(world).inverse();
        let at = |model: &[f32; 16]| (Mat4::from_cols_array(model) * from_preview).transform_point3(Vec3::from_array(axis));
        let shift = at(&framing) - at(&posed);
        posed[12] += shift.x;
        posed[14] += shift.z;
    }
    Ok((framing, posed))
}

#[derive(Default, Clone, Copy, Debug)]
struct Proof {
    phase: Option<f32>,
    bare: bool,
    unshadowed: bool,
    no_hair: bool,
    friendly_curse_target: bool,
    no_front_fill: bool,
    turn_body: bool,
    skull_variant: Option<usize>,
    appearance: AppearanceProof,
    legacy_wraith_variant: bool,
    wraith_bloom_off: bool,
    /// Verification aid: draw the selected unit with the Ghostly visibility state at any rank.
    ghostly: bool,
}

impl Proof {
    fn wraith_bloom(self, effects: Option<&fx::PreparedEffects>) -> bool {
        !self.bare && !self.wraith_bloom_off && self.appearance != AppearanceProof::Base
            && effects.is_some_and(|effects| effects.color_variant.is_some())
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum AppearanceProof {
    #[default]
    Full,
    Material,
    Effects,
    Base,
}

impl AppearanceProof {
    fn emissive(self) -> bool { matches!(self, Self::Full | Self::Material) }
    fn effects(self) -> bool { matches!(self, Self::Full | Self::Effects) }
}

enum PreviewLoadFailure {
    Model(String),
    Worker(String),
}

#[derive(Default)]
pub struct BestiaryView {
    /// Format of the overlay pass target (the composite's).
    format: Option<wgpu::TextureFormat>,
    root: PathBuf,
    key: Option<Key>,
    pending: Option<(Key, mpsc::Receiver<(OfferedParts, Result<Loaded, String>)>)>,
    /// The part choices of the last loaded (or failed) subject, published to the part selector even
    /// when a selection draws nothing, so every choice stays recoverable.
    model_parts: Option<(PartsKey, OfferedParts)>,
    loaded: Option<Loaded>,
    failed: Option<PreviewLoadFailure>,
    /// A rejected replacement leaves the old actor visible, but cannot certify a capture.
    retained_load_error: Option<String>,
    gpu: Option<UnitGpu>,
    boss_pipeline: Option<StandardPipeline>,
    /// Shared shadow caster pipelines reused across selections for the matching depth policy.
    caster_shared: Option<(sh::DepthPolicy, Arc<d2r_render::map_actor_shadow::CasterShared>)>,
    /// Cancels a superseded load's remaining preparation.
    load_ticket: select_prep::LoadTicket,
    liquid_program: Arc<fx::ProgramCache>,
    liquid_receiver: fx::Receiver,
    targets: Option<Targets>,
    composite: Option<Composite>,
    ui: Option<(wgpu::TextureFormat, d2r_ui::gpu::Renderer)>,
    /// The second UI renderer, built on a helper thread when the overlay starts (its
    /// pipeline compile took 133-165 ms on the first unit frame); `composite` takes it.
    ui_pending: Option<(wgpu::TextureFormat, std::sync::mpsc::Receiver<d2r_ui::gpu::Renderer>)>,
    /// The composite (shader, seed pipeline and the overlay format's pipeline), built on
    /// the same helper thread; the first unit draw and composite took 75-140 ms to compile it.
    composite_pending: Option<std::sync::mpsc::Receiver<Composite>>,
    drawn: Option<Drawn>,
    clock: Option<(u64, Instant)>,
    orbit_lens: Option<(OrbitLensKey, OrbitLens)>,
    scene_started: Option<Instant>,
    /// The scripted headless frame timestamp. Window previews use their live clock.
    pub(crate) capture_now: Option<Instant>,
    fit_default_helm: bool,
    pub(crate) cinematic_experiment: Option<CinematicExperiment>,
    pub(crate) cinematic_ordinary_fixture: bool,
    pub(crate) cinematic_fixture_phase: Option<f32>,
    pub(crate) cinematic_receipt: Option<serde_json::Value>,
    frame: u64,
    ui_frames: u64,
    script_at: usize,
    script_shift: u64,
    proof: Proof,
    logged: Vec<String>,
    /// slice 6b: the stage (prerendered spot, cached on the host).
    stage: Stage,
    chaos: ChaosStage,
    cinematic: cinematic::CinematicStage,
    cinematic_act: Option<u8>,
    stone_drawn: bool,
    cinematic_viewport: Option<CinematicViewport>,
    cinematic_fit: Option<(CinematicFitKey, [u32; 3], i32)>,
    /// Minimum dolly ticks that keep the turning actor clear of the near plane.
    cinematic_near: Option<(CinematicFitKey, [u32; 3], i32)>,
    cinematic_paved_site: Option<(CinematicFitKey, cinematic::ActorSite)>,
    cinematic_act1_fit: Option<(CinematicFitKey, Option<cinematic::ActorSite>)>,
    cinematic_lens: Option<(CinematicLensSettings, bool)>,
    chaos_site: Option<(u64, bool, Result<ChaosSite, String>)>,
    chaos_close_proof: Option<(u64, Vec<d2r_render::map_streaming_gpu::WindowLeaseProbe>)>,
    stone: StoneStage,
    showing_stone: bool,
    menu_open: bool,
    activity: Option<Activity>,
    receiver: Option<ReceiverRead>,
    skill_sources: SkillSources,
    skill_source_actor: Option<String>,
    nr_colour: Option<wgpu::Texture>,
    nr_output: Option<wgpu::Texture>,
    nr_main_frame: u64,
    #[cfg(feature = "dlss-nr")]
    nr_actor_requested: bool,
    #[cfg(feature = "dlss-nr")]
    nr_actor_sample: Option<crate::bestiary_nr_motion::ActorSample>,
    projectile_render: Option<projectile_render::Job>,
    projectile_assets: projectile_render::AssetsCache,
    orbit: Option<Orbit>,
    orbit_start_failed: bool,
}

impl BestiaryView {
    /// Correlate a submitted overlay and readback with the view's draw traces.
    pub fn ui_frame(&self) -> u64 {
        self.ui_frames
    }

    /// Check the selected Act scenery after a frame. The caller must separately
    /// check that the requested actor was drawn and enforce its own deadline.
    pub fn capture_scene_ready(&self) -> Result<bool, String> {
        self.cinematic.capture_scene_ready()
    }

    /// A drawn actor may still belong to the previous selection. Only the
    /// checker needs this receipt. Leave the interactive status unchanged.
    pub fn capture_replacement_ready(&self) -> Result<bool, String> {
        if let Some(error) = &self.retained_load_error {
            return Err(format!("Bestiary replacement failed, previous actor retained: {error}"));
        }
        Ok(self.pending.is_none())
    }

    /// `format`: the overlay pass target format (the swapchain's, or the dump texture's).
    pub fn new(format: wgpu::TextureFormat) -> Self {
        BestiaryView { format: Some(format), ..Default::default() }
    }

    /// Headless equipment comparison. Include the default helm in the initial camera
    /// sample even if the default-helm draw switch is off. Set before the first load.
    pub fn with_default_helm_fit(mut self) -> Self {
        self.fit_default_helm = true;
        self
    }

    /// Starts building the composite and the renderer for the page's quads over the unit
    /// off the frame thread. Without it (or when the thread fails) the first unit frame builds them
    /// in place as before.
    pub fn prepare_ui(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let Some(format) = self.format else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let (ctx, crx) = std::sync::mpsc::channel();
        let (device, queue) = (device.clone(), queue.clone());
        let spawned = std::thread::Builder::new().name("bestiary ui renderer".into()).spawn(move || {
            let mut composite = Composite::new(&device);
            composite.pipeline(&device, format);
            let _ = ctx.send(composite);
            let _ = tx.send(d2r_ui::gpu::Renderer::new(&device, &queue, format));
        });
        if spawned.is_ok() {
            self.ui_pending = Some((format, rx));
            self.composite_pending = Some(crx);
        }
    }

    /// The prepared composite (waits only while it still compiles), else a new one.
    /// (Takes the two fields, not `self`: the cinematic draw holds its live scene borrowed.)
    fn ensure_composite(composite: &mut Option<Composite>, pending: &mut Option<std::sync::mpsc::Receiver<Composite>>, device: &wgpu::Device) {
        if composite.is_none() {
            let ready = pending.take().and_then(|rx| rx.recv().ok());
            *composite = Some(ready.unwrap_or_else(|| Composite::new(device)));
        }
    }

    fn say(&mut self, k: &str, line: String) {
        if !self.logged.iter().any(|x| x == k) {
            self.logged.push(k.to_string());
            println!("906 bestiary view {line}");
        }
    }

    /// Releases only selection resources; the page may still be open.
    fn release_unit(&mut self) {
        if self.key.is_some() || self.targets.is_some() {
            println!("906 bestiary view released (unit, ring, targets)");
        }
        sound(None);
        self.clear_activity();
        self.receiver = None;
        self.clear_skill_sources();
        self.skill_source_actor = None;
        self.stone.reset_actor();
        self.key = None;
        self.load_ticket.release();
        self.pending = None;
        self.model_parts = None;
        self.loaded = None;
        self.failed = None;
        self.retained_load_error = None;
        self.gpu = None;
        self.targets = None;
        self.drawn = None;
        self.nr_colour = None;
        self.nr_output = None;
        self.nr_main_frame = 0;
        self.clock = None;
        self.orbit_lens = None;
        self.cinematic_fit = None;
        self.cinematic_near = None;
        self.cinematic_paved_site = None;
        self.cinematic_act1_fit = None;
    }

    fn close(&mut self, stage_inputs: &StageInputs<'_>) {
        if !std::mem::take(&mut self.menu_open) { return; }
        if native_drag_trace() {
            let probes = self.chaos.resident_probes();
            if !probes.is_empty() {
                trace_backdrop_leases("loaded-close", &probes, stage_inputs);
                self.chaos_close_proof = Some((self.ui_frames + 30, probes));
            }
        }
        self.release_unit();
        self.projectile_render = None;
        self.boss_pipeline = None;
        self.caster_shared = None;
        self.liquid_program = Default::default();
        self.liquid_receiver = Default::default();
        self.scene_started = None;
        self.stage.release();
        self.chaos = ChaosStage::default();
        self.cinematic.close(stage_inputs.uploads);
        self.cinematic = cinematic::CinematicStage::default();
        self.cinematic_act = None;
        self.cinematic_viewport = None;
        self.cinematic_lens = None;
        self.cinematic_receipt = None;
        self.chaos_site = None;
        self.stone = StoneStage::default();
        self.orbit = None;
        self.orbit_start_failed = false;
        self.showing_stone = false;
        #[cfg(feature = "dlss-nr")]
        {
            self.nr_actor_sample = None;
        }
        println!("906 bestiary stage session closed");
    }
}

fn trace_backdrop_leases(label: &str, probes: &[d2r_render::map_streaming_gpu::WindowLeaseProbe], stage: &StageInputs<'_>) {
    let clients: usize = probes.iter().map(|probe| probe.clients()).sum();
    let allocator = stage.uploads.actual_allocator_report().map(|r| (r.total_allocated_bytes, r.total_reserved_bytes));
    println!("906 bestiary Chaos residency {label} stage_windows={} active_leases={clients} world_windows={} device={allocator:?}",
        probes.len(), stage.world_windows);
}

/// The frame step, before the scene frame: follows the page's view request, loads off-thread, renders the unit
/// into the view's targets (own encoder, submitted here). `focus` = the player's feet (lighting place).
type ViewInputs<'a> = (&'a wgpu::Device, &'a wgpu::Queue, &'a MapEnvironment, &'a StandardPipeline, &'a BTreeMap<String, StandardWindow>, &'a TerrainWindows, &'a MapLightSources, &'a d2r_render::map_display::MapDisplay);

pub fn frame(u: &mut BestiaryUi, root: &Path, inputs: ViewInputs<'_>, casting: CasterInputs<'_>, stage_inputs: StageInputs<'_>, focus: [f32; 3], nr_actor_requested: bool) {
    let on = enabled();
    u.ov.bestiary.view_attached = on;
    u.ov.bestiary.set_hero_showcase_available(on);
    if on {
        u.ov.bestiary.set_preview_skill_filter(supported_skill);
        u.ov.bestiary.enable_cinematic_preview();
        if stage_override().is_none() { u.ov.bestiary.enable_stone_preview(); }
    }
    script(u);
    let open = on && u.ov.screen == d2r_ui::overlay::Screen::Bestiary;
    let request = open.then(|| u.ov.bestiary.preview_request().cloned()).flatten();
    let cinema = u.ov.bestiary.cinematic_viewport();
    let act = cinema.and_then(|viewport| viewport.backdrop.act()).map(|act| act as u8 + 1);
    #[cfg(feature = "map-audio")]
    crate::audio::cinematic_scene(act.filter(|_| open));
    let bv = &mut u.bestiary_view;
    if let Some((_, probes)) = bv.chaos_close_proof.take_if(|(frame, _)| bv.ui_frames >= *frame) {
        trace_backdrop_leases("after-close", &probes, &stage_inputs);
    }
    let serial = u.ov.bestiary.preview_serial();
    bv.stone_drawn = false;
    bv.cinematic.begin_frame();
    bv.drawn = None;
    bv.cinematic_receipt = None;
    bv.cinematic_lens = None;
    bv.cinematic_viewport = cinema.filter(|_| open);
    bv.nr_output = None;
    #[cfg(feature = "dlss-nr")]
    {
        bv.nr_actor_requested = nr_actor_requested;
        bv.nr_actor_sample = None;
    }
    #[cfg(not(feature = "dlss-nr"))]
    let _ = nr_actor_requested;
    u.ov.bestiary.view_drawn = false;
    if !open {
        bv.close(&stage_inputs);
        return;
    }
    bv.menu_open = true;
    bv.stage.tick();
    if bv.root.as_os_str().is_empty() {
        bv.root = root.to_path_buf();
    }
    let preview_targets = cinema.and_then(|viewport| {
        let extent = cinematic_extent(viewport.rect, inputs.0.limits().max_texture_dimension_2d);
        bv.targets.as_ref().filter(|target| target.size == extent).map(|target| (&target._hdr[0], &target.depth_v))
    });
    bv.cinematic.select(act, root, inputs.0, inputs.1, &stage_inputs, preview_targets);
    u.ov.bestiary.set_cinematic_zoom_min(bv.cinematic.live.as_deref().map_or(1., |scene| {
        let rect = cinema.expect("live Cinematic View has a viewport").rect;
        scene.zoom_min((rect.w as u32, rect.h as u32))
    }));
    let changed = std::mem::replace(&mut bv.cinematic_act, act) != act;
    if changed {
        bv.cinematic_fit = None;
        bv.cinematic_near = None;
        bv.cinematic_paved_site = None;
        bv.cinematic_act1_fit = None;
        bv.clear_activity();
        if let Some(gpu) = &mut bv.gpu { gpu.caster = None; }
    }
    let Some(request) = request else {
        if let Some(cinema) = cinema.filter(|_| act.is_some()) {
            sound(None);
            skill_audio_frame(None);
            let serial = u.ov.bestiary.preview_serial();
            let result = bv.cinematic_only(inputs.0, inputs.1, cinema, serial);
            bv.publish_cinematic_lens(&mut u.ov.bestiary, cinema, serial);
            let status = result.or_else(|| bv.cinematic.status());
            u.ov.bestiary.view_error = bv.finish_reveal(status);
        } else {
            bv.release_unit();
        }
        return;
    };
    let mut view = RenderView::from(&request);
    view.source_flying = view.monster.zip(u.ov.bestiary.catalogue()).is_some_and(|(monster, catalogue)| {
        source_flying(catalogue, &monster.monstats_id)
    });
    view.material_variant = view.monster.zip(u.ov.bestiary.catalogue())
        .and_then(|(monster, catalogue)| elite_appearance::select(catalogue, monster));
    view.part_row = view.monster.zip(u.ov.bestiary.catalogue())
        .and_then(|(monster, catalogue)| parts::catalogue_row2(catalogue, &monster.monstats_id));
    if view.serial != u.ov.bestiary.preview_serial() {
        sound(None);
        return;
    }
    let mut r = bv.step(&view, inputs, casting, stage_inputs, focus);
    let actor_drawn = bv.drawn.is_some();
    if let Some(monster) = view.monster {
        bv.publish_model_check(&mut u.ov.bestiary, monster);
        // The current subject's part choices; another subject's (still loading) publishes none.
        let parts_key: PartsKey = (view.subject.clone(), view.part_row.clone());
        let parts = bv.model_parts.as_ref().filter(|(key, _)| *key == parts_key).map_or(&[][..], |(_, parts)| parts.as_slice());
        u.ov.bestiary.set_model_parts_for(monster, parts);
        if let Some(loaded) = &bv.loaded {
            let default = view.material_variant.and_then(|value| value.random_default);
            // Random elite branch only: a cached list, sampled once off the frame thread.
            let choices = loaded.appearance.as_ref().filter(|_| default.is_some())
                .and_then(|appearance| appearance.swatches.as_deref())
                .map_or(&[][..], |job| job.choices());
            let default_choice = default.and_then(|roll| loaded.appearance.as_ref()?.distinct_choice(roll));
            u.ov.bestiary.set_elite_appearances(monster, choices, default_choice);
            let resolved = loaded.appearance.as_ref().map(|appearance| match appearance.encounter {
                boss_appearance::Encounter::SourceVariant(selector) => selector,
                _ => appearance.entry as u8,
            }).or_else(|| view.material_variant.map(|variant| variant.selector));
            u.ov.bestiary.set_resolved_palette(monster, resolved);
            // A kept actor awaiting its reload publishes no stale equipment.
            if bv.pending.is_none() {
                u.ov.bestiary.add_source_weapons(&monster.hd_dir, &loaded.source_weapons, loaded.selected_weapon.as_ref());
                u.ov.bestiary.set_mounted_weapon(monster, loaded.selected_weapon.as_ref(), loaded.mounted_weapon.as_ref());
            }
            if monster.block.is_some() && bv.pending.is_none() {
                u.ov.bestiary.set_block_shields(&monster.hd_dir, &loaded.source_shields, loaded.shield.as_ref().map(|(code, _)| code.as_str()));
            }
        }
    }
    if !actor_drawn {
        sound(None); // loading, failed or scrolled out of view: silent
        skill_audio_frame(None);
        if let Some(cinema) = cinema && bv.cinematic.live.is_some() {
            r = bv.cinematic_only(inputs.0, inputs.1, cinema, view.serial).or(r);
        }
    }
    if let Some(cinema) = cinema {
        bv.publish_cinematic_lens(&mut u.ov.bestiary, cinema, view.serial);
    }
    u.ov.bestiary.view_error = bv.finish_reveal(r);
    u.ov.bestiary.view_drawn = actor_drawn && bv.drawn.is_some();
}

/// Verification aid: `<ui frame>:<name>|mode|phase|bare-unshadowed-or-ghostly|stage-or-monster|yaw-deg|shield-code|skull-variant|tilt-deg|zoom`.
fn script(u: &mut BestiaryUi) {
    static SCRIPT: std::sync::OnceLock<Vec<(u64, String)>> = std::sync::OnceLock::new();
    let s = SCRIPT.get_or_init(|| {
        let v = std::env::var("D2R_BESTIARY_SCRIPT").unwrap_or_default();
        v.split(';').filter_map(|x| {
            let (f, n) = x.split_once(':')?;
            Some((f.trim().parse().ok()?, n.trim().to_string()))
        }).collect()
    });
    u.bestiary_view.ui_frames += 1;
    let n = u.bestiary_view.ui_frames;
    // steps run in order; while one waits (catalogue still loading), the later ones move by the same frames
    let at = u.bestiary_view.script_at;
    let Some((f, name)) = s.get(at) else { return };
    if n < *f + u.bestiary_view.script_shift {
        return;
    }
    let done = format!("script {f}");
    if u.ov.screen != d2r_ui::overlay::Screen::Bestiary {
        u.ov.open(d2r_ui::overlay::Screen::Bestiary);
        println!("906 bestiary script frame {n}: Bestiary opened");
    }
    let mut fields = name.split('|').map(str::trim);
    let name = fields.next().unwrap_or_default();
    let anim = fields.next().filter(|s| !s.is_empty());
    let phase = fields.next().and_then(|s| s.parse::<f32>().ok()).filter(|t| (0.0..1.0).contains(t));
    let proof = fields.next();
    let orbit_yaw = fields.next() == Some("stage");
    let yaw = fields.next().and_then(|s| s.parse::<f32>().ok()).map(f32::to_radians).unwrap_or(0.);
    let shield = fields.next().filter(|s| !s.is_empty());
    let skull_variant = fields.next().and_then(|s| s.parse::<usize>().ok()).filter(|&i| i < 4);
    let tilt = fields.next().and_then(|s| s.parse::<f32>().ok()).filter(|t| t.is_finite());
    let zoom = fields.next().and_then(|s| s.parse::<f32>().ok()).filter(|z| z.is_finite() && *z > 0.);
    if u.ov.bestiary.select_by_name(name) {
        let picked = anim.map(|a| (a, u.ov.bestiary.pick_anim(a)));
        if let Some(code) = shield {
            let yes = u.ov.bestiary.pick_block_shield(code);
            println!("906 bestiary script frame {n}: shield {code} picked={yes}");
        }
        let appearance = match proof {
            Some("authored-material" | "wraith-material-no-bloom") => AppearanceProof::Material,
            Some("authored-effects") => AppearanceProof::Effects,
            Some("authored-base") => AppearanceProof::Base,
            _ => AppearanceProof::Full,
        };
        u.bestiary_view.proof = Proof { phase, bare: proof == Some("bare"), unshadowed: proof == Some("unshadowed"),
            no_hair: proof == Some("nohair"), friendly_curse_target: proof == Some("friendly_target"),
            no_front_fill: proof == Some("unfilled"), turn_body: proof == Some("turn-body"), skull_variant, appearance,
            legacy_wraith_variant: proof == Some("wraith-legacy"), ghostly: proof == Some("ghostly"),
            wraith_bloom_off: matches!(proof, Some("wraith-legacy" | "wraith-no-bloom" | "wraith-material-no-bloom")) };
        if orbit_yaw {
            u.ov.bestiary.set_preview_yaw(yaw);
            if let Some(request) = u.ov.bestiary.preview_request() {
                let viewport = request.viewport();
                let pitch_delta = tilt.map(|angle| (angle - viewport.tilt_deg) * viewport.rect.h / 108.);
                let zoom_delta = zoom.map(|scale| (scale / viewport.zoom).ln());
                if let Some(delta) = pitch_delta { u.ov.bestiary.drag_preview(0., delta); }
                if let Some(delta) = zoom_delta { u.ov.bestiary.zoom_preview(delta); }
            }
        }
        println!("906 bestiary script frame {n}: selected {name}{}, phase {phase:?}, proof {proof:?}", picked.map_or(String::new(), |(a, ok)| format!(", animation {a}{}", if ok { "" } else { " (no such entry)" })));
        u.bestiary_view.logged.push(done);
        u.bestiary_view.script_at += 1;
    } else if u.bestiary_view.script_shift > 1200 {
        println!("906 bestiary script frame {n}: {name} not found (step skipped)");
        u.bestiary_view.script_at += 1;
    } else {
        u.bestiary_view.script_shift += 1;
    }
}

impl BestiaryView {
    fn clear_activity(&mut self) {
        self.chaos_site = None;
        if let Some(activity) = self.activity.take() {
            if matches!(activity.skill, ActivityChoice::Hero(_)) && native_drag_trace() {
                println!("906 Bestiary Inferno serial={} released", activity.serial);
            }
            #[cfg(feature = "map-audio")]
            crate::audio::bestiary_skill_sound(activity.serial, crate::audio::BestiarySkillSound::CancelSkill);
            self.skill_sources.retain(activity);
        }
        skill_audio_frame(None);
        self.discard_finished_projectile();
    }

    fn clear_skill_sources(&mut self) {
        self.skill_sources.0.clear();
        self.projectile_assets = Default::default();
    }

    fn discard_finished_projectile(&mut self) {
        // Keep a cancelled worker in this single slot until it exits. Rapid
        // selection changes cannot queue overlapping pipeline builds.
        if self.projectile_render.as_ref().is_some_and(|job| job.is_finished()) {
            self.projectile_render = None;
        }
    }

    fn prepare_projectile_render(&mut self, gpu_context: (&wgpu::Device, &wgpu::Queue), projection: [f32; 16], focus: [f32; 3]) -> Result<bool, String> {
        let Some(Activity { serial, direction, projectile_target, state: SkillRead::Ready(prepared), .. }) = self.activity.as_mut()
            else { return Ok(true) };
        let targets = self.targets.as_ref().ok_or("Bestiary projectile targets unavailable")?;
        let request = projectile_render::Request { serial: *serial, extent: targets.size.into(), depth: &targets.depth_v, projection };
        if projectile_target.as_ref().is_some_and(|target| target.matches(&request)) {
            return Ok(true);
        }
        *projectile_target = None;
        let (label, sources) = match prepared.as_mut() {
            PreparedSkill::Glacial(_, resources, preview) => {
                *preview = None;
                ("Glacial", resources.sources())
            }
            PreparedSkill::Reuse(_, resources, preview) => {
                *preview = None;
                ("reuse", resources.sources())
            }
            PreparedSkill::Projectile(_, resources, preview) => {
                *preview = None;
                ("projectile", resources.sources())
            }
            PreparedSkill::FrostNova(_, resources, _, preview) => {
                *preview = None;
                ("Frost Nova", resources.sources())
            }
            PreparedSkill::Curse(mode, _, preview) => {
                *preview = None;
                let sources = match mode {
                    CurseMode::Named(_, resources) => resources.sources(),
                    CurseMode::Variants(group, _) => group.sources(),
                };
                ("curse", sources)
            }
            PreparedSkill::Andariel(_, resources, preview) => {
                *preview = None;
                ("Andariel", &resources.sources)
            }
            PreparedSkill::DurielFreeze(cast, preview) => {
                *preview = None;
                ("MonHolyFreeze",&cast.sources)
            }
            PreparedSkill::Duriel(cast, preview) => {
                *preview = None;
                (cast.label(), &cast.sources)
            }
            PreparedSkill::Mephisto(_, resources, preview) => {
                *preview = None;
                ("Mephisto", &resources.sources)
            }
            PreparedSkill::Diablo(cast) => {
                cast.preview = None;
                cast.prisons.clear();
                ("Diablo", cast.resources.sources())
            }
            PreparedSkill::Inferno(source, preview) => {
                *preview = None;
                ("Inferno", source.resources.sources())
            }
            _ => return Ok(true),
        };
        if let Some(job) = self.projectile_render.take_if(|job| job.is_finished())
            && job.matches(&request)
        {
            let (lease, gpu, assets) = job.finish()?;
            self.projectile_assets.remember(assets);
            let center = [focus[0], focus[2]];
            let target = std::array::from_fn(|i| center[i] + direction[i] * skills::DEFAULT_TARGET_HD);
            match prepared.as_mut() {
                PreparedSkill::Glacial(cast, resources, preview) => {
                    *preview = Some(skills::glacial::fx::GlacialPreview::new(cast, resources, *serial, center, target, gpu)?);
                }
                PreparedSkill::Reuse(cast, resources, preview) => {
                    *preview = Some(skills::reuse::fx::ReusePreview::new(cast, resources, *serial, center, target, gpu)?);
                }
                PreparedSkill::Projectile(cast, resources, preview) => {
                    *preview = Some(skills::succubus::fx::ProjectilePreview::new(cast, resources, *serial, center, target, gpu)?);
                }
                PreparedSkill::FrostNova(_, resources, _, preview) => {
                    *preview = Some(skills::frost_nova::fx::FrostNovaPreview::new(resources, *serial, gpu)?);
                }
                PreparedSkill::Curse(mode, _, preview) => {
                    use skills::curse::fx::CursePreview;
                    *preview = Some(match mode {
                        CurseMode::Named(_, resources) => CursePreview::new(resources, *serial, gpu)?,
                        CurseMode::Variants(group, _) => CursePreview::new_group(group, *serial, gpu)?,
                    });
                }
                PreparedSkill::Andariel(_, resources, preview) => {
                    *preview = Some(skills::andariel::Preview::new(resources, gpu)?);
                }
                PreparedSkill::DurielFreeze(cast,preview) => {
                    *preview=Some(skills::duriel::freeze::Preview::new(cast,gpu)?);
                }
                PreparedSkill::Duriel(cast,preview) => {
                    *preview = Some(skills::duriel::Preview::new(cast,*serial,gpu)?);
                }
                PreparedSkill::Mephisto(_, resources, preview) => {
                    *preview = Some(skills::mephisto::Preview::new(resources, gpu)?);
                }
                PreparedSkill::Diablo(cast) => {
                    cast.preview = Some(skills::diablo::DiabloPreview::new(&cast.resources, *serial, gpu)?);
                }
                PreparedSkill::Inferno(source, preview) => {
                    *preview = Some(skills::inferno::InfernoPreview::new(&source.resources, *serial, gpu)?);
                }
                _ => return Err("Bestiary projectile selection changed while preparing".into()),
            }
            *projectile_target = Some(lease);
            return Ok(true);
        }
        if self.projectile_render.is_none() {
            self.projectile_render = Some(projectile_render::Job::start(
                &self.root, label, sources, gpu_context, &request, &self.projectile_assets,
            )?);
        }
        Ok(false)
    }

    fn prepare_receiver(&mut self, limits: wgpu::Limits) -> Option<String> {
        let state = self.receiver.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let root = self.root.clone();
            match std::thread::Builder::new().name("Bestiary Skeleton receiver".into()).spawn(move || {
                let _ = tx.send(curse_target::Receiver::load(&root, &limits));
            }) {
                Ok(_) => ReceiverRead::Loading(rx),
                Err(error) => ReceiverRead::Failed(error.to_string()),
            }
        });
        if let ReceiverRead::Loading(rx) = state {
            *state = match rx.try_recv() {
                Ok(Ok(receiver)) => ReceiverRead::Ready(Box::new(receiver)),
                Ok(Err(error)) => ReceiverRead::Failed(error),
                Err(mpsc::TryRecvError::Empty) => return Some("Loading the Skeleton target...".into()),
                Err(mpsc::TryRecvError::Disconnected) => ReceiverRead::Failed("loader disconnected".into()),
            };
        }
        match state {
            ReceiverRead::Failed(error) => Some(format!("Skeleton target unavailable ({error})")),
            _ => None,
        }
    }

    fn prepare_activity(&mut self, view: &View, actor: &Loaded) -> Option<String> {
        let Some(skill) = activity_choice(&view.monstats_id, &view.mode, view.selected_skill) else {
            self.clear_activity();
            return None;
        };
        if let ActivityChoice::Named(skill) = skill
            && !skills::glacial::supports(&view.monstats_id, skill.skill_id)
            && skills::reuse::slot(&view.monstats_id, skill.skill_id).is_none()
            && skills::succubus::slot(&view.monstats_id, skill.skill_id).is_none()
            && !skills::frost_nova::supports(&view.monstats_id, skill.skill_id)
            && skills::curse::slot(&view.monstats_id, skill.skill_id).is_none()
            && skills::andariel::slot(&view.monstats_id, skill.skill_id).is_none()
            && !skills::duriel::freeze::supports(&view.monstats_id, skill.skill_id, skill.monstats_slot)
            && !skills::duriel::jab::supports(&view.monstats_id, skill.skill_id, skill.monstats_slot)
            && !skills::duriel::charge::supports(&view.monstats_id, skill.skill_id, skill.monstats_slot)
            && !skills::duriel::supports(&view.monstats_id, skill.skill_id, skill.monstats_slot)
            && skills::mephisto::slot(&view.monstats_id, skill.skill_id).is_none()
            && skills::diablo::slot(&view.monstats_id, skill.skill_id).is_none()
        {
            self.discard_finished_projectile();
        }
        if self.activity.as_ref().is_some_and(|active| active.monster != view.monstats_id
            || active.entity != actor.entity_path || active.skill != skill)
        {
            self.clear_activity();
        }
        let framing_yaw = view.yaw;
        let direction = if let Some(scene) = self.cinematic.live.as_deref() {
            let (x, z) = (scene.placement().1 + framing_yaw).sin_cos();
            Ok([x, z])
        } else {
            actor_forward(&actor.world0)
        };
        let direction = match direction {
            Ok(direction) => direction,
            Err(error) => return Some(error),
        };
        if let Some(active) = self.activity.as_mut() && active.serial != view.serial {
            skill_audio_frame(None);
            active.restart(view.serial, direction, framing_yaw);
        }
        if self.activity.is_none() {
            let cached = self.skill_sources.take(&view.monstats_id, &actor.entity_path, skill, view.serial);
            let state = cached.unwrap_or_else(|| self.start_skill_source(view, actor, skill));
            self.activity = Some(Activity { serial: view.serial, monster: view.monstats_id.clone(),
                entity: actor.entity_path.clone(), skill, state, direction, framing_yaw,
                projectile_fit: None, projectile_target: None, previous_elapsed: None, skull: None, receiver_hit: Default::default() });
        }
        let activity = self.activity.as_mut()?;
        if self.cinematic.live.is_some() {
            // Keep the receiver and new casts on the live heading. The
            // selection clock and the paths of existing projectiles stay live.
            activity.direction = direction;
        }
        if let SkillRead::Loading(rx) = &activity.state {
            activity.state = match rx.try_recv() {
                Ok(Ok(prepared)) => SkillRead::Ready(Box::new(prepared)),
                Ok(Err(error)) => SkillRead::Failed(error),
                Err(mpsc::TryRecvError::Empty) => return Some("Loading the skill preview...".into()),
                Err(mpsc::TryRecvError::Disconnected) => SkillRead::Failed("loader disconnected".into()),
            };
        }
        if let SkillRead::Failed(error) = &activity.state {
            return Some(format!("Skill preview unavailable ({error})"));
        }
        None
    }

    fn start_skill_source(&mut self, view: &View, actor: &Loaded, skill: ActivityChoice) -> SkillRead {
        let (tx, rx) = mpsc::channel();
        let root = self.root.clone();
        let set = actor.set.clone();
        let serial = view.serial;
        let (monster, entity) = (view.monstats_id.clone(), actor.entity_path.clone());
        let prep = std::thread::Builder::new().name("Bestiary skill preview".into()).spawn(move || {
            let legacy = root.join(".local/extracted");
            let read = |path: &str| d2r_assets::gamefiles::read_under(&legacy, path).map_err(|e| format!("{path}: {e}"));
            let result = (|| -> Result<PreparedSkill, String> {
                let skill = match skill {
                    ActivityChoice::Named(skill) => skill,
                    ActivityChoice::Mode(entry) => {
                        use skills::mode_missile::{Host, host, missile};
                        let name = missile(&read, &monster, entry)?;
                        return match host(&read, &name)? {
                            Host::Arrow => skills::arrow::ArrowCast::load_mode(&root, &read, &monster, entry, &entity, &set)
                                .map(|cast| PreparedSkill::Arrow(cast, None)),
                            Host::Reuse => {
                                let cast = skills::reuse::ReuseCast::load_mode(&read, &monster, entry, &entity, &set)?;
                                let resources = skills::reuse::fx::ReuseResources::load(&root, &cast)?;
                                Ok(PreparedSkill::Reuse(cast, resources, None))
                            }
                        };
                    }
                    ActivityChoice::GenericS2 | ActivityChoice::Hero(_) => {
                        let group = skills::curse::fx::CurseGroup::load(&root, &read, &monster, &entity, &set)?;
                        let clip = group.selection(0, 0.)?.cast.clip.clone();
                        return Ok(PreparedSkill::Curse(CurseMode::Variants(group, clip), Vec::new(), None));
                    }
                };
                if skills::duriel::freeze::supports(&monster,skill.skill_id,skill.monstats_slot) {
                    return Ok(PreparedSkill::DurielFreeze(skills::duriel::freeze::Cast::load(&root,&read,&monster,&entity,&set)?,None));
                }
                if skills::duriel::jab::supports(&monster, skill.skill_id, skill.monstats_slot) {
                    let cast = skills::duriel::jab::Cast::load(&read, &monster, skill.monstats_slot, &entity, &set)?;
                    return Ok(PreparedSkill::DurielJab(cast, skills::duriel::jab::Playback::new(serial)));
                }
                if skills::duriel::charge::supports(&monster, skill.skill_id, skill.monstats_slot) || skills::duriel::supports(&monster, skill.skill_id, skill.monstats_slot) {
                    let cast = skills::duriel::Cast::load(&root, &read, &monster, skill.monstats_slot, &entity, &set)?;
                    return Ok(PreparedSkill::Duriel(cast, None));
                }
                if skills::andariel::slot(&monster, skill.skill_id).is_some() {
                    let cast = skills::andariel::Cast::load(&read, &monster, skill.skill_id, skill.monstats_slot, &entity, &set)?;
                    let resources = skills::andariel::Resources::load(&root, &cast)?;
                    return Ok(PreparedSkill::Andariel(cast, resources, None));
                }
                if skills::mephisto::slot(&monster, skill.skill_id).is_some() {
                    let cast = skills::mephisto::Cast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    let resources = skills::mephisto::Resources::load(&root, &cast, &set)?;
                    return Ok(PreparedSkill::Mephisto(cast, resources, None));
                }
                if view_skill_is_run(skill) {
                    return skills::DiabRun::load(&read, &monster, &set).map(PreparedSkill::Run);
                }
                if let Some(slot) = skills::diablo::slot(&monster, skill.skill_id) {
                    if slot != skill.monstats_slot { return Err("selected Diablo skill slot differs from the source".into()); }
                    let cast = skills::diablo::DiabloCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    let resources = skills::diablo::DiabloResources::load(&root, &cast, &set)?;
                    return Ok(PreparedSkill::Diablo(PreparedDiablo {
                        cast, resources, preview: None, prisons: Default::default(),
                    }));
                }
                if skill.skill_id == skills::arrow::QUICK_STRIKE || skill.skill_id == skills::arrow::MON_BOW {
                    let cast = skills::arrow::ArrowCast::load(&root, &read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err(format!("selected monstats skill slot differs from {}", cast.name)); }
                    return Ok(PreparedSkill::Arrow(cast, None));
                }
                if skills::glacial::supports(&monster, skill.skill_id) {
                    let cast = skills::glacial::GlacialCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err("selected monstats skill slot differs from Glacial Spike".into()); }
                    let resources = skills::glacial::fx::GlacialResources::load(&root, &cast)?;
                    return Ok(PreparedSkill::Glacial(cast, resources, None));
                }
                if skills::reuse::slot(&monster, skill.skill_id).is_some() {
                    let cast = skills::reuse::ReuseCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err(format!("selected monstats skill slot differs from {}", cast.name)); }
                    let resources = skills::reuse::fx::ReuseResources::load(&root, &cast)?;
                    return Ok(PreparedSkill::Reuse(cast, resources, None));
                }
                if skills::succubus::slot(&monster, skill.skill_id).is_some() {
                    let cast = skills::succubus::ProjectileCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err("selected monstats skill slot differs from the installed projectile".into()); }
                    let resources = skills::succubus::fx::ProjectileResources::load(&root, &cast)?;
                    return Ok(PreparedSkill::Projectile(cast, resources, None));
                }
                if skills::frost_nova::supports(&monster, skill.skill_id) {
                    let cast = skills::frost_nova::FrostNovaCast::load(&read, &monster, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err("selected monstats skill slot differs from Frost Nova".into()); }
                    let resources = skills::frost_nova::fx::FrostNovaResources::load(&root, &cast)?;
                    let framing = FrostNovaFraming::load(&cast, &set)?;
                    return Ok(PreparedSkill::FrostNova(cast, resources, framing, None));
                }
                if skills::curse::slot(&monster, skill.skill_id).is_some() {
                    if skill.skill_id == skills::curse::MON_CURSE {
                        let group = skills::curse::fx::CurseGroup::load_knight(&root, &read, &monster, &entity, &set)?;
                        let clip = group.selection(0, 0.0)?.cast.clip.clone();
                        return Ok(PreparedSkill::Curse(CurseMode::Variants(group, clip), Vec::new(), None));
                    }
                    let cast = skills::curse::CurseCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err("selected monstats curse slot differs from the source".into()); }
                    let resources = skills::curse::fx::CurseResources::load(&root, &cast, &set)?;
                    let mounts = curse_target::necklace_mounts(&set, &cast.clip, cast.necklace_mount())?;
                    return Ok(PreparedSkill::Curse(CurseMode::Named(cast, resources), mounts, None));
                }
                if skills::shaman::skill_name(skill.skill_id).is_some() {
                    let cast = skills::shaman::ShamanCast::load(&read, &monster, skill.skill_id, &entity, &set)?;
                    if cast.slot != skill.monstats_slot { return Err("selected monstats skill slot differs from Shaman fire".into()); }
                    let resources = skills::shaman::fx::ShamanResources::load(&root, &cast, &set)?;
                    return Ok(PreparedSkill::Shaman(cast, resources, None));
                }
                let cast = skills::skull::SkullCast::load(&read, &monster, &entity)?;
                if cast.slot != skill.monstats_slot { return Err("selected monstats skill slot differs from the source cast".into()); }
                let resources = skills::skull::fx::LoadedSkulls::load(&root, &cast)?;
                Ok(PreparedSkill::Skull(cast, resources))
            })();
            let _ = tx.send(result);
        });
        match prep {
            Ok(_) => SkillRead::Loading(rx),
            Err(e) => SkillRead::Failed(e.to_string()),
        }
    }

    fn prepare_hero(&mut self, view: &RenderView<'_>, actor: &Loaded, showcase: HeroShowcase) -> Option<String> {
        let skill = ActivityChoice::Hero(showcase);
        if self.activity.as_ref().is_some_and(|active| active.serial == view.serial && active.skill == skill) {
            return self.activity.as_ref().and_then(|active| match &active.state {
                SkillRead::Failed(error) => Some(format!("Skill preview unavailable ({error})")),
                _ => None,
            });
        }
        self.clear_activity();
        let Some(source) = actor.inferno.as_ref() else { return Some("Inferno source unavailable.".into()); };
        let direction = match actor_forward(&actor.world0) {
            Ok(direction) => direction,
            Err(error) => return Some(error),
        };
        self.activity = Some(Activity {
            serial: view.serial, monster: String::new(), entity: actor.entity_path.clone(), skill,
            state: SkillRead::Ready(Box::new(PreparedSkill::Inferno(source.clone(), None))),
            direction, framing_yaw: view.yaw, projectile_fit: None, projectile_target: None,
            previous_elapsed: None, skull: None, receiver_hit: Default::default(),
        });
        None
    }

    fn publish_model_check(&self, bestiary: &mut d2r_ui::bestiary::Bestiary, view: &View) {
        if !bestiary.needs_default_model_check(view) { return; }
        if let Some(loaded) = &self.loaded {
            let clips: Vec<_> = loaded.clouds.keys().chain(loaded.clip_aliases.iter()
                .filter(|(_, clip)| loaded.clouds.contains_key(*clip)).map(|(alias, _)| alias)).cloned().collect();
            bestiary.record_default_model_check(view, Ok(&clips));
        } else if let Some(PreviewLoadFailure::Model(error)) = &self.failed {
            bestiary.record_default_model_check(view, Err(error));
        }
    }

    // Both actor and scenery-only submissions reach this point before NR and
    // composite consume drawn. Leave the live scene and its jobs intact.
    fn finish_reveal(&mut self, status: Option<String>) -> Option<String> {
        let Some(reason) = self.cinematic.hold_reveal(self.drawn.is_some()) else {
            return status;
        };
        self.drawn = None;
        self.cinematic_receipt = None;
        sound(None);
        skill_audio_frame(None);
        status.filter(|s| !s.starts_with("Loading ") && !s.starts_with("Preparing "))
            .or(Some(reason))
    }

    /// Returns the page's render view line (None = drawn).
    fn cinematic_only(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, viewport: CinematicViewport, serial: u64) -> Option<String> {
        let scene = self.cinematic.live.as_deref_mut()?;
        let area = viewport.rect;
        if area.w < 1. || area.h < 1. {
            return None;
        }
        let (width, height) = cinematic_extent(area, device.limits().max_texture_dimension_2d);
        let (view, projection) = if let Some(mode) = viewport.camera
            && self.cinematic_experiment.is_none()
        {
            let (lens, settings) = scene.controlled_camera((width, height), mode, 0, 1., None, 0);
            self.cinematic_lens = Some((settings, mode == CinematicCameraMode::Auto));
            lens.matrices
        } else {
            scene.camera((width, height))
        };
        Self::ensure_composite(&mut self.composite, &mut self.composite_pending, device);
        if self.targets.as_ref().map(|t| t.size) != Some((width, height)) {
            self.targets = Some(Targets::new(device, width, height));
            if let Some(gpu) = &mut self.gpu { gpu.hair = None; }
        }
        let tg = self.targets.as_ref()?;
        self.frame += 1;
        let frame = AuthoredFrame { width, height, seconds: 0., view, projection };
        let result = (|| {
            scene.prepare(device, queue, &frame, self.frame, true, cinematic::PadLighting::default())?;
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bestiary cinematic scene") });
            let prepass = scene.prepass(&mut enc, &tg.depth_v)?;
            scene.record(&mut tg.opaque(&mut enc, false, prepass))?;
            scene.foreground(device, queue, &mut enc, &tg._hdr[0], &tg.hdr_v[0], &tg.hdr_v[1], &tg.depth_v, |_, _| {})?;
            let displayed = scene.present(device, queue, &mut enc, &tg._hdr[0], &tg.depth_v, self.frame)?;
            queue.submit([enc.finish()]);
            Ok::<_, String>(displayed)
        })();
        match result {
            Ok(displayed) => {
                self.drawn = Some(Drawn { area, visible: area, quads_from: viewport.quads_from, strip: (0., 1.),
                    stage: None, effects: None, displayed: Some(displayed), view, projection, serial, history_serial: preview_history_id(serial, 4 + u64::from(scene.act), None) });
                None
            }
            Err(error) => Some(format!("Character-select scene unavailable ({error})")),
        }
    }

    fn publish_cinematic_lens(&self, bestiary: &mut d2r_ui::bestiary::Bestiary, viewport: CinematicViewport, serial: u64) {
        if let Some((lens, ordinary_zoom)) = self.cinematic_lens && let Some(act) = viewport.backdrop.act() {
            bestiary.set_cinematic_lens(act, serial, lens);
            if !ordinary_zoom {
                bestiary.set_cinematic_zoom_min(1.);
            }
        }
    }

    fn step(&mut self, view: &RenderView<'_>, (device, queue, env, pipeline, windows, terrain, lights, display): ViewInputs<'_>, casting: CasterInputs<'_>, stage_inputs: StageInputs<'_>, focus: [f32; 3]) -> Option<String> {
        let cinematic_act = self.cinematic_act;
        let local = self.cinematic_viewport.and_then(|viewport| viewport.backdrop.local_stage());
        let local_kind = local.map(|stage| if stage == PreviewStage::Stone { StageKind::Stone } else { StageKind::Chaos });
        let mut backdrop = local_kind.or_else(stage_override).unwrap_or(if view.stage == PreviewStage::Stone { StageKind::Stone } else { StageKind::Chaos });
        if local.is_none() && backdrop == StageKind::Chaos && (matches!(view.mode(), "WL" | "RN") || view.monster.is_some_and(|v| v.selected_skill.is_some_and(|s|
            view_skill_is_run(s) || skills::duriel::charge::supports(&v.monstats_id,s.skill_id,s.monstats_slot)))) {
            backdrop = StageKind::Stone;
        }
        let stone = cinematic_act.is_none() && backdrop == StageKind::Stone;
        if std::mem::replace(&mut self.showing_stone, stone) != stone {
            self.chaos_site = None;
            self.stone.reset_actor();
            self.clear_activity();
            if let Some(gpu) = self.gpu.as_mut() { gpu.caster = None; }
        }
        if stone { self.stone.poll(&self.root, device, queue); }
        if cinematic_act.is_none() && backdrop == StageKind::Chaos {
            self.chaos.poll(&self.root, device, queue, &stage_inputs);
        }
        let actor_id = view.trace_id();
        if self.skill_source_actor.as_deref() != Some(actor_id) {
            // Alternate catalogue entries can share a model while using different source skills.
            self.clear_activity();
            self.clear_skill_sources();
            self.skill_source_actor = Some(actor_id.to_string());
        }
        // Every unit on the shared Zombie model (Zombie, Hungry Dead, Ghoul, Drowned Carcass, Plague
        // Bearer and their superuniques) carries the same alpha-cut VariantMaterial cloth; the
        // Standard path would draw its alpha-0 rag cards opaque.
        let zombie = matches!(&view.subject, Subject::Monster(dir, _) if dir == "zombie1");
        let appearance = view.monster.and_then(|v| boss_appearance::Encounter::from_monstats(&v.monstats_id))
            .or_else(|| view.material_variant
                .map(|variant| boss_appearance::Encounter::SourceVariant(variant.selector)));
        let parts = PartRequest {
            row2: view.part_row.clone(),
            overrides: view.monster.map(|v| v.part_overrides.clone()).unwrap_or_default(),
        };
        let key: Key = (view.subject.clone(), equipped_weapon(view.monster.and_then(|v| v.weapon.clone())), view.block().cloned(), appearance, zombie, parts);
        if self.key.as_ref().is_some_and(|previous| previous.0 == key.0 && previous.1.is_none() && previous.2 == key.2 && previous.3 == key.3 && previous.4 == key.4 && previous.5 == key.5)
            && self.loaded.as_ref().is_some_and(|unit| key.1 == unit.selected_weapon)
        {
            // The catalogue just learned about the source weapon already bound by the loader.
            self.key = Some(key.clone());
        }
        if let Some(previous) = &self.key
            && previous.0 == key.0 && previous.1 == key.1 && previous.2 == key.2 && previous.4 == key.4 && previous.5 == key.5
            && self.pending.is_none() && self.failed.is_none()
            && let (Some(boss_appearance::Encounter::SourceVariant(old)), Some(boss_appearance::Encounter::SourceVariant(next))) = (previous.3, key.3)
            && old != next
            && let Some(loaded) = &mut self.loaded
            && loaded.update_source_palette(next, view.monster.is_some_and(|monster| monster.hd_dir == "wraith1"))
        {
            self.key = Some(key.clone());
        }
        // Resident Equipment: a pick on the shown entry selects among its preloaded parts in place.
        if let Some(previous) = self.key.clone()
            && previous != key
            && previous.0 == key.0 && previous.3 == key.3 && previous.4 == key.4 && previous.5.row2 == key.5.row2
            && self.pending.is_none() && self.failed.is_none()
            && let Subject::Monster(dir, _) = &key.0
            && let Some(loaded) = self.loaded.as_mut()
            && loaded.resident.as_ref().is_some_and(|resident| {
                resident.class == npc_animation_class(dir, part_weapon(key.1.clone(), &key.5).0.as_ref())
            })
        {
            let started = Instant::now();
            let mut resident = loaded.resident.take().expect("resident entry");
            let note = resident.apply(loaded, key.1.clone(), key.2.as_ref(), &key.5);
            let extras: Vec<_> = loaded.extras.iter().map(|(part, code, _)| format!("{part}={code}")).collect();
            println!("906 bestiary view {} resident equipment in {:.2} ms (no reload): weapon {:?}, shield {:?}, parts {:?}, attachments [{}], body {}{}",
                key.0.label(), started.elapsed().as_secs_f64() * 1e3, loaded.selected_weapon,
                loaded.shield.as_ref().map(|(code, _)| code), key.5.overrides, extras.join(", "),
                if resident.hidden.all { "hidden" } else if resident.hidden.any { "partly hidden" } else { "drawn" },
                if note.is_empty() { String::new() } else { format!("; {note}") });
            loaded.resident = Some(resident);
            self.key = Some(key.clone());
        }
        if self.key.as_ref() != Some(&key) {
            if self.key.as_ref().is_none_or(|previous| previous.0 != key.0) { self.stone.reset_actor(); }
            // A change on the shown entry that needs a reload keeps drawing the shown actor until
            // the new load arrives (no loading frame; a failed load keeps it).
            let keep_shown = self.key.as_ref().is_some_and(|previous| previous.0 == key.0) && self.loaded.is_some() && self.failed.is_none();
            if !keep_shown {
                // new unit: drop the old unit now (one unit at a time), load the new one off-thread
                self.clear_activity();
                self.clear_skill_sources();
                self.loaded = None;
                self.gpu = None;
            }
            self.failed = None;
            self.retained_load_error = None;
            self.pending = None;
            self.key = Some(key.clone());
            let (tx, rx) = mpsc::channel();
            let root = self.root.clone();
            let k = key.clone();
            let fit_default_helm = self.fit_default_helm;
            let limits = device.limits();
            // The unit's GPU preparation also runs here, off the frame thread
            let caster_policy = self.caster_shared.as_ref().is_none_or(|(policy, _)| *policy != casting.2).then_some(casting.2);
            let gpu = select_prep::LoadGpu { owner: casting.0.clone(), device: device.clone(), queue: queue.clone(),
                variant: self.boss_pipeline.is_none(), caster_policy, cancel: self.load_ticket.next() };
            let spawned = std::thread::Builder::new().name("bestiary load".into()).spawn(move || {
                let label = k.0.label().to_owned();
                // The part choices come from the unit definition alone: a selection that fails to
                // load (every part None) still publishes them.
                let offered = match &k.0 {
                    Subject::Monster(dir, row) => {
                        let legacy = root.join(".local/extracted");
                        let read = move |rel: &str| d2r_assets::gamefiles::read_under(&legacy, rel).map_err(|e| format!("{rel}: {e}"));
                        parts::offered_parts(dir, row.as_deref(), &k.5, &read)
                    }
                    Subject::Hero(_) => Vec::new(),
                };
                let result = match k.0 {
                    Subject::Monster(dir, row) => load_monster_preview_parts(&root, &dir, row.as_deref(), k.1, k.2.as_ref(), k.3, k.4, &k.5, &limits, fit_default_helm),
                    Subject::Hero(HeroShowcase::SorceressInferno) => load_inferno(&root, &limits),
                };
                let result = result.and_then(|mut l| select_prep::prepare(&mut l, &gpu, &root, &label).map(|()| l));
                let _ = tx.send((offered, result));
            });
            match spawned {
                Ok(_) => self.pending = Some((key, rx)),
                Err(e) => self.failed = Some(PreviewLoadFailure::Worker(format!("Render view: load thread not started ({e})"))),
            }
        }
        if let Some((k, rx)) = &self.pending {
            match rx.try_recv() {
                Ok((offered, Ok(l))) => {
                    self.model_parts = Some(((k.0.clone(), k.5.row2.clone()), offered));
                    println!(
                        "906 bestiary view loaded {} ({} clips, {} textures, scale {:?}, weapon {}{}) in {:.0} ms off the frame thread; entity {}, animation {}",
                        k.0.label(),
                        l.clouds.len(),
                        l.set.textures.metadata().len(),
                        l.scale,
                        l.selected_weapon.as_ref().map_or("none".to_string(), |w| {
                            let rest = l.weapon.as_ref().is_some_and(|weapon| weapon.source_rest_pose);
                            format!("{} {}{}", w.0, w.1, if rest { " (source rest pose)" } else { "" })
                        }),
                        if l.note.is_empty() { String::new() } else { format!("; {}", l.note) },
                        l.ms,
                        l.entity_path,
                        l.animation_path.as_deref().unwrap_or("unavailable; source rest pose")
                    );
                    if let Some((code, _)) = l.shield.as_ref() {
                        println!("906 bestiary view {} offhand shield {code} loaded", k.0.label());
                    }
                    if !k.5.overrides.is_empty() || !l.extras.is_empty() {
                        let extras: Vec<_> = l.extras.iter().map(|(part, code, _)| format!("{part}={code}")).collect();
                        let body = match &l.resident {
                            Some(resident) if resident.hidden.all => "hidden (resident parts)",
                            Some(resident) if resident.hidden.any => "partly hidden (resident parts)",
                            Some(_) => "drawn (resident parts)",
                            None if l.body_hidden => "hidden (default body kept as the rig reference)",
                            None => "drawn",
                        };
                        println!("906 bestiary view {} model parts {:?} (row {}); body {body}; part attachments [{}]",
                            k.0.label(), k.5.overrides, k.5.row2.as_deref().unwrap_or("unit"), extras.join(", "));
                    }
                    if let Some(resident) = &l.resident {
                        println!("906 bestiary view {} resident equipment: {} body meshes, {} part attachments ({} failed), {} Block shields preloaded",
                            k.0.label(), l.set.preview_sources.meshes.len(), resident.items.len(), resident.attachments_failed(), resident.shields.len());
                    }
                    if self.loaded.is_some() {
                        // The kept actor of the same entry is replaced now.
                        self.clear_activity();
                        self.gpu = None;
                    }
                    self.loaded = Some(l);
                    self.pending = None;
                }
                Ok((offered, Err(e))) => {
                    self.model_parts = Some(((k.0.clone(), k.5.row2.clone()), offered));
                    let context = format!("{}/{}", if self.cinematic_viewport.is_some() { "cinematic" } else { "compact" }, view.mode());
                    timed_fx::report(view.trace_id(), &context, k.0.label(), None, &e);
                    if self.loaded.is_some() {
                        // A failed choice never blanks the shown actor of the same entry.
                        println!("906 bestiary view {}: not loaded: {e}; the shown actor stays", k.0.label());
                        self.retained_load_error = Some(e);
                    } else {
                        println!("906 bestiary view {}: not loaded: {e}", k.0.label());
                        self.failed = Some(PreviewLoadFailure::Model(e));
                    }
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) if self.loaded.is_some() => {}
                Err(mpsc::TryRecvError::Empty) => return Some("Loading the model...".into()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.loaded.is_none() {
                        self.failed = Some(PreviewLoadFailure::Worker("Render view: the load thread stopped".into()));
                    } else {
                        self.retained_load_error = Some("the load thread stopped".into());
                    }
                    self.pending = None;
                }
            }
        }
        if let Some(f) = &self.failed {
            return Some(match f {
                PreviewLoadFailure::Model(error) => format!("Render view: the model did not load ({error})"),
                PreviewLoadFailure::Worker(error) => error.clone(),
            });
        }
        let Some(mut l) = self.loaded.take() else { return Some("Loading the model...".into()) };
        let status = match (&view.subject, view.monster) {
            (Subject::Hero(showcase), _) => self.prepare_hero(view, &l, *showcase),
            (_, Some(monster)) => self.prepare_activity(monster, &l),
            _ => unreachable!("monster render request has its catalogue view"),
        };
        // Only local demonstration stages load a practice opponent.
        let needs_receiver = practice_receiver_stage(cinematic_act, backdrop) && !self.proof.bare && self.activity.as_ref().is_some_and(|activity| match &activity.state {
            SkillRead::Loading(_) => !matches!(activity.skill, ActivityChoice::Named(skill) if view_skill_is_run(skill)),
            SkillRead::Ready(skill) => skill.requires_receiver(),
            SkillRead::Failed(_) => false,
        });
        let target_status = if needs_receiver {
            self.prepare_receiver(device.limits())
        } else { None };
        let r = if cinematic_act.is_some() && self.cinematic.live.is_none() {
            self.cinematic.status()
        } else {
            status.or(target_status).or_else(|| {
                self.render(&mut l, view, (device, queue, env, pipeline, windows, terrain, lights, display), casting, backdrop, focus)
            })
        };
        self.loaded = Some(l);
        r
    }

    fn render(&mut self, l: &mut Loaded, view: &RenderView, (device, queue, env, pipeline, windows, terrain, lights, display): ViewInputs<'_>, casting: CasterInputs<'_>, backdrop: StageKind, lighting_focus: [f32; 3]) -> Option<String> {
        let shield_cleared = view.monster.is_some_and(|monster| monster.part_overrides.get("shield")
            .is_some_and(|code| code.is_empty() || parts::nil_code(code)));
        if self.pending.is_none() && view.block().is_some() && l.shield.is_none() && !shield_cleared {
            return Some("Block preview unavailable. No compatible source shield could be mounted.".into());
        }
        let active = self.activity.is_some();
        let cinematic_placement = self.cinematic.live.as_deref().map(|scene| scene.placement());
        let cinematic = cinematic_placement.is_some();
        let full_screen = self.cinematic_viewport.is_some();
        let fit_epoch = self.cinematic_viewport.map_or(0, |viewport| viewport.fit_epoch);
        let clear_x = self.cinematic_viewport.map_or(1., |viewport| {
            (viewport.safe_scene.w / viewport.rect.w.max(1.)).clamp(0.1, 1.)
        });
        let live_chaos = !cinematic && backdrop == StageKind::Chaos;
        let mut focus = if let Some((feet, _)) = cinematic_placement {
            feet
        } else if live_chaos {
            let Some(star) = self.chaos.star() else { return self.chaos.status(); };
            star
        } else { lighting_focus };
        if active && self.showing_stone && self.stone.gpu.is_none() { return self.stone.notice(); }
        let deferred_projectile = self.activity.as_ref().and_then(|activity| match &activity.state {
            SkillRead::Ready(prepared) => prepared.deferred_render_name(),
            _ => None,
        });
        let requested = match self.activity.as_ref().map(|a| &a.state) {
            Some(SkillRead::Ready(prepared)) => match prepared.as_ref() {
                PreparedSkill::Run(run) => run.first_clip(),
                PreparedSkill::Skull(cast, _) => &cast.clip,
                PreparedSkill::Arrow(cast, _) => cast.clip(),
                PreparedSkill::Shaman(cast, _, _) => cast.clip(),
                PreparedSkill::Glacial(cast, _, _) => cast.clip(),
                PreparedSkill::Reuse(cast, _, _) => cast.clip(),
                PreparedSkill::Projectile(cast, _, _) => cast.clip.as_str(),
                PreparedSkill::FrostNova(..) => d2r_render::map_units::UnitMode::Cast.clip(),
                PreparedSkill::Curse(mode, ..) => mode.clip(),
                PreparedSkill::Andariel(cast,..) => &cast.clip,
                PreparedSkill::DurielFreeze(..) => "neutral",
                PreparedSkill::DurielJab(cast, _) => &cast.clip,
                PreparedSkill::Duriel(cast, _) => &cast.clip,
                PreparedSkill::Mephisto(cast,..) => &cast.clip,
                PreparedSkill::Diablo(cast) => cast.cast.clip(),
                PreparedSkill::Inferno(source, _) => source.cast.pose(source.resources.timeline(), 0.).0,
            },
            _ => view.clip(),
        };
        let mapped = l.clip_aliases.get(requested).map_or(requested, String::as_str);
        let mut clip = if l.rest_pose { "rest_pose" } else if l.clouds.contains_key(mapped) { mapped } else { l.clip_aliases.get("neutral").map_or("neutral", String::as_str) }.to_owned();
        let Ok(mut dur) = l.set.duration(&clip) else { return Some(format!("Render view: no HD clip {} (and no neutral clip)", view.clip())) };
        let missing_clip = clip != mapped && !l.rest_pose;
        let detonate = !active && !missing_clip && l.layer_visibility.is_some()
            && view.monster.is_some_and(|monster| monster.hd_dir == d2r_bestiary::page::SUICIDE_MINION_HD) && view.mode() == "DT";
        // A projected event owns exactly its ordinary activity and original clip.
        let ground_effect = !active && !missing_clip && !self.proof.bare && self.proof.appearance.effects()
            && ((view.monster.is_some_and(|monster| monster.hd_dir == "fallen1") && view.mode() == "DT" && clip == "death")
                || l.timeline.as_ref().is_ok_and(|timeline|
                    fx::fallen_decals::activity(&timeline.reference) == Some((view.mode(), clip.as_str()))));
        let mut timed = None;
        if view.monster.is_some() {
            let context = format!("{}/{}", if cinematic { "cinematic" } else { "compact" }, view.mode());
            if l.reported_models.insert((view.trace_id().into(), context.clone())) {
                for withheld in l.set.withheld.iter().chain(&l.set.caster_withheld) {
                    let model = withheld["model"].as_str().unwrap_or(&l.entity_path);
                    let mesh = withheld["mesh"].as_str().unwrap_or("");
                    let first = withheld["first"].as_u64().map_or_else(String::new, |i| format!("@{i}"));
                    timed_fx::report(view.trace_id(), &context, &format!("{model}#{mesh}{first}"), None,
                        withheld["status"].as_str().unwrap_or("unavailable source model draw"));
                }
            }
            if missing_clip {
                let reference = l.animation_path.as_deref().unwrap_or(&l.entity_path);
                let reason = l.clip_failures.get(mapped).map(String::as_str).unwrap_or("requested clip unavailable; neutral shown");
                timed_fx::report(view.trace_id(), &context, &format!("{reference}#{mapped}"), None, reason);
            }
            if !active && !self.proof.bare && self.proof.appearance.effects() && !l.rest_pose && !missing_clip {
                let key = (view.trace_id().into(), context.clone(), clip.clone());
                let load = l.timed_effects.entry(key).or_insert_with(|| {
                    let mut events = match &l.timeline {
                        Ok(timeline) => timeline.placements(view.trace_id(), &context, &clip),
                        Err((reference, reason)) => {
                            timed_fx::report(view.trace_id(), &context, reference, None, reason);
                            Vec::new()
                        }
                    };
                    if ground_effect {
                        events.retain(|event| {
                            if event.program == fx::fallen_decals::SPRAY {
                                timed_fx::report(view.trace_id(), &context, &event.program, Some(event.time),
                                    "original bloodspray liquid unavailable; projected decal uses terrain receiver");
                            }
                            if fx::fallen_decals::projected(&event.program) {
                                if !cinematic && !self.showing_stone {
                                    timed_fx::report(view.trace_id(), &context, &event.program, Some(event.time),
                                        "projected decal requires a resident terrain receiver");
                                }
                                return false;
                            }
                            true
                        });
                    }
                    let cold = detonate.then(|| d2r_bestiary::page::suicide_detonation_cold(view.trace_id()));
                    timed_fx::Load::start(&self.root, l.set.clone(), view.trace_id().into(), context.clone(), events, cold, self.liquid_program.clone(), device.clone(), queue.clone())
                });
                load.poll();
                match load {
                    timed_fx::Load::Pending(_) => return Some("Loading animation effects...".into()),
                    timed_fx::Load::Ready(effects) => timed = Some((effects.clone(), context)),
                    timed_fx::Load::Unavailable => {}
                }
            }
        }
        if missing_clip {
            self.say(&format!("clip {}", view.clip()), format!("{}: no HD clip {:?} for mode {}; neutral shown", view.subject.label(), view.clip(), view.mode()));
        }
        let now = self.capture_now.unwrap_or_else(Instant::now);
        let scene_started = *self.scene_started.get_or_insert(now);
        let previous_start = self.clock.filter(|(serial, _)| *serial == view.serial).map(|(_, start)| start);
        let t0 = previous_start.unwrap_or(now);
        let elapsed = (now - t0).as_secs_f64();
        let scene_origin = t0.saturating_duration_since(scene_started).as_secs_f64();
        let mut t = if l.rest_pose || self.cinematic_experiment.is_some() {
            0.
        } else if self.cinematic_ordinary_fixture {
            self.cinematic_fixture_phase.unwrap_or(0.) * dur
        } else {
            self.proof.phase.map_or_else(|| {
                if detonate { (elapsed as f32).min(dur.next_down().max(0.)) }
                else if dur > 0. { (elapsed % dur as f64) as f32 }
                else { 0. }
            }, |phase| phase * dur)
        };
        let (effect_time, effect_cycle) = if detonate { (elapsed, 0) } else if dur > 0. {
            let sampled = self.cinematic_ordinary_fixture || self.proof.phase.is_some() || self.cinematic_experiment.is_some();
            (f64::from(t), if sampled { 0 } else { (elapsed / f64::from(dur)) as u64 })
        } else { (0., 0) };
        let inset = (view.rect.w / 950. * 3.).round().max(2.);
        let area = if full_screen { view.rect } else {
            Rect::new(view.rect.x + inset, view.rect.y + inset, view.rect.w - 2. * inset, view.rect.h - 2. * inset)
        };
        let visible = area.intersect(&view.visible);
        if visible.w < 1. || visible.h < 1. {
            if view.block().is_some() {
                self.clock = None;
            }
            return None; // scrolled out of view: nothing rendered
        }
        if self.proof.bare || deferred_projectile.is_none() {
            skill_audio_frame(active.then_some(view.serial));
        }
        let framing_clip = clip.clone();
        let mut skill_motion = None;
        let mut cast_pose = None;
        let mut gameplay_bloom = detonate && timed.is_some();
        if let Some(activity) = self.activity.as_mut() && let SkillRead::Ready(prepared) = &activity.state {
            match prepared.as_ref() {
                PreparedSkill::Run(run) => {
                    let distance = run_target();
                    let sample = run.sample(elapsed as f32, distance);
                    clip = sample.clip.to_owned();
                    t = sample.seconds;
                    dur = sample.duration;
                    skill_motion = Some(SkillDisplacement { serial: view.serial,
                        offset: sample.displacement_hd(activity.direction, distance) });
                    for event in run.events(activity.previous_elapsed, elapsed as f32, distance) {
                        match event {
                            skills::RunEvent::Start { sound } => {
                                #[cfg(feature = "map-audio")]
                                if let Some(name) = sound {
                                    crate::audio::bestiary_skill_sound(view.serial,
                                        crate::audio::BestiarySkillSound::OneShot { name: name.into(), world: focus });
                                }
                                #[cfg(not(feature = "map-audio"))]
                                let _ = sound;
                            }
                            skills::RunEvent::Strike { sequence_frame } => {
                                println!("906 bestiary DiabRun serial={} cycle={} strike={sequence_frame}", view.serial, sample.cycle);
                            }
                        }
                    }
                    activity.previous_elapsed = Some(elapsed as f32);
                }
                PreparedSkill::Skull(..) => cast_pose = Some(activity.skull.as_ref().map_or(Default::default(), |p| p.repeat).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Arrow(_, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.1).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Shaman(_, _, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Glacial(_, _, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat()).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Reuse(_, _, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat()).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Projectile(cast, _, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat).actor_pose(elapsed, cast.duration, dur)),
                PreparedSkill::FrostNova(_, _, _, p) => cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat()).actor_pose(elapsed, dur, dur)),
                PreparedSkill::Curse(mode, ..) => match mode.actor_pose(view.serial, elapsed) {
                    Ok(pose) => cast_pose = Some(pose),
                    Err(error) => return Some(format!("Skill preview unavailable ({error})")),
                },
                PreparedSkill::Diablo(cast) => {
                    gameplay_bloom = true;
                    let (sample, at) = cast.preview.as_ref().map_or_else(|| cast.cast.pose(elapsed), |p| p.pose(&cast.cast, elapsed));
                    clip = l.clip_aliases.get(sample).map_or(sample, String::as_str).to_owned();
                    t = at;
                    dur = l.set.duration(&clip).unwrap_or(dur);
                }
                PreparedSkill::Andariel(cast, _, p) => {
                    gameplay_bloom = cast.name == d2r_render::andariel::SPRAY;
                    cast_pose = Some(p.as_ref().map_or(Default::default(), |p| p.repeat()).actor_pose(elapsed, dur, dur));
                }
                PreparedSkill::DurielFreeze(..) => t = elapsed.rem_euclid(f64::from(dur)) as f32,
                PreparedSkill::DurielJab(cast, _) => {
                    let (sample, at) = cast.pose(elapsed);
                    clip = sample.to_owned();
                    t = at;
                    dur = l.set.duration(&clip).unwrap_or(dur);
                }
                PreparedSkill::Duriel(cast, _) => {
                    let (sample, at) = cast.pose(elapsed);
                    clip = sample.to_owned();
                    t = at;
                    dur = l.set.duration(&clip).unwrap_or(dur);
                }
                PreparedSkill::Mephisto(cast, _, p) => cast_pose = Some(p.as_ref().map_or(skills::CastPose::Casting(0.), |p| p.actor_pose(cast, elapsed))),
                PreparedSkill::Inferno(source, _) => {
                    let (sample, at) = source.cast.pose(source.resources.timeline(), elapsed);
                    clip = sample.to_owned();
                    t = at;
                    dur = l.set.duration(&clip).unwrap_or(dur);
                }
            }
        }
        match cast_pose {
            Some(skills::CastPose::Casting(seconds)) => t = seconds,
            Some(skills::CastPose::Neutral { elapsed: idle }) => {
                let neutral = l.clip_aliases.get("neutral").map_or("neutral", String::as_str);
                if let Ok(length) = l.set.duration(neutral) && length.is_finite() && length > 0. {
                    clip = neutral.to_owned();
                    dur = length;
                    t = idle.rem_euclid(f64::from(length)) as f32;
                } else {
                    t = dur.next_down().max(0.);
                }
            }
            None => {}
        }
        let (panel_extent, strip) = if full_screen {
            (cinematic_extent(area, device.limits().max_texture_dimension_2d), (0., 1.))
        } else {
            target_size(area.w, area.h)
        };
        let (w, h) = if !cinematic && gameplay_bloom && panel_extent.1 < 1080 { (1920, 1080) } else { panel_extent };
        // Frame the selected clip's skinned extent at the player's feet.
        let Some(bounds) = l.clouds.get(&framing_clip) else { return Some("Render view: no clip bounds".into()) };
        let reference_time = bounds.reference_time;
        let (locked_focus, focus_from_head) = (bounds.focus, bounds.head_joint);
        let receiver = if practice_receiver_stage(self.cinematic_act, backdrop) && !self.proof.bare
            && let Some(activity) = self.activity.as_ref()
            && let SkillRead::Ready(skill) = &activity.state
            && skill.requires_receiver()
            && let Some(ReceiverRead::Ready(receiver)) = self.receiver.as_ref()
        {
            Some((receiver.as_ref(), activity.direction, skill.as_ref()))
        } else { None };
        let model_stance = model_stance(l.stance, view.source_flying);
        let experiment = self.cinematic_experiment.unwrap_or_default();
        let camera_mode = if experiment.auto_placement() {
            Some(CinematicCameraMode::Auto)
        } else if self.cinematic_experiment.is_none() {
            self.cinematic_viewport.and_then(|viewport| viewport.camera)
        } else {
            None
        };
        let mut cinematic_site = None;
        let fit_key = |act| CinematicFitKey { act, selection: view.serial, extent: (w, h), clear_x: clear_x.to_bits(), fit_epoch };
        let mut cinematic_preview_to_world = Mat4::IDENTITY;
        let mut cinematic_framing_to_world = Mat4::IDENTITY;
        // The neutral pose's body centre is the turn axis on every Act stage.
        let turn_axis = l.clouds.get(l.clip_aliases.get("neutral").map_or("neutral", String::as_str)).unwrap_or(bounds).body;
        let cinematic_model = if let Some(scene) = self.cinematic.live.as_deref() {
            let (_, authored_yaw) = scene.placement();
            let (framed, centered) = match cinematic_actor_models(&l.world0, model_stance, authored_yaw, view.yaw, turn_axis) {
                Ok(models) => models,
                Err(error) => return Some(error),
            };
            let from_preview = Mat4::from_cols_array(&l.world0).inverse();
            cinematic_preview_to_world = Mat4::from_cols_array(&centered) * from_preview;
            // Turning only rotates the actor. Solve its site, lens and head
            // aim in the scene's authored heading, even on first selection.
            cinematic_framing_to_world = Mat4::from_cols_array(&framed) * from_preview;
            let neutral = l.clip_aliases.get("neutral").map_or("neutral", String::as_str);
            let neutral = l.clouds.get(neutral).unwrap_or(bounds);
            let contacts: Vec<_> = neutral.feet.iter().filter(|_| !view.source_flying).map(|offset| {
                let p = cinematic_framing_to_world.transform_vector3(Vec3::new(offset[0], 0., offset[1]));
                Vec2::new(p.x, p.z)
            }).collect();
            let site = if scene.act == 1 && camera_mode == Some(CinematicCameraMode::Auto) && self.cinematic_experiment.is_none() {
                let key = fit_key(scene.act);
                let footprint = (!view.source_flying).then_some(contacts.as_slice());
                let fit = self.cinematic_act1_fit.filter(|(cached, _)| *cached == key).map_or_else(|| {
                    scene.act1_auto_fit((w, h), clear_x, footprint, &bounds.envelope, cinematic_framing_to_world)
                }, |(_, fit)| fit);
                self.cinematic_act1_fit = Some((key, fit));
                let Some(site) = fit else { return Some("This Act I stage cannot frame the whole model. Choose Stone or Chaos Sanctuary.".into()) };
                site
            } else if matches!(scene.act, 2 | 3) && camera_mode == Some(CinematicCameraMode::Auto) {
                let footprint = (!view.source_flying).then_some(contacts.as_slice());
                let key = fit_key(scene.act);
                let site = self.cinematic_paved_site.filter(|(cached, _)| *cached == key)
                    .map(|(_, site)| site)
                    .unwrap_or_else(|| {
                        if scene.act == 2 {
                            scene.act2_auto_site((w, h), clear_x, footprint, &bounds.envelope, cinematic_framing_to_world)
                        } else {
                            let axis = turn_axis.map(|axis| cinematic_framing_to_world.transform_point3(Vec3::from_array(axis)));
                            scene.act3_auto_site_turning((w, h), clear_x, footprint, &bounds.envelope, cinematic_framing_to_world, axis)
                        }
                    });
                self.cinematic_paved_site = Some((key, site));
                site
            } else if let CinematicExperiment::Centered(fraction) = experiment {
                let (view_matrix, projection) = scene.camera((w, h));
                scene.centered_site(fraction, &contacts, view.source_flying, |anchor| {
                    let mut horizontal = 0_f32;
                    let mut vertical = 0_f32;
                    for &point in &bounds.reference {
                        let point = cinematic_framing_to_world.transform_point3(Vec3::from_array(point)) + anchor;
                        let [x, y] = project_point(point.to_array(), &view_matrix, &projection)?;
                        horizontal = horizontal.max(x.abs());
                        vertical = vertical.max(y.abs());
                    }
                    Some(horizontal + (vertical - 1.).max(0.))
                })
            } else if cinematic::visible_footing_act(scene.act) {
                // The visible-footing search is per selection, not per frame.
                let key = fit_key(scene.act);
                // A5.tall-boss-placement: the Act V Auto camera places an actor its wheel
                // range cannot frame at the authored site deeper on supported stage. A cached site is
                // reused only for the same camera mode.
                let act5_auto = scene.act == 5 && camera_mode == Some(CinematicCameraMode::Auto) && self.cinematic_experiment.is_none();
                let site = self.cinematic_paved_site.filter(|(cached, site)| *cached == key && site.act5_auto == act5_auto)
                    .map(|(_, site)| site)
                    .unwrap_or_else(|| if act5_auto {
                        let footprint = (!view.source_flying).then_some(contacts.as_slice());
                        scene.act5_auto_site((w, h), clear_x, footprint, &bounds.envelope, cinematic_framing_to_world)
                    } else {
                        scene.actor_site(experiment, &contacts, view.source_flying)
                    });
                self.cinematic_paved_site = Some((key, site));
                site
            } else {
                scene.actor_site(experiment, &contacts, view.source_flying)
            };
            focus = site.anchor.to_array();
            cinematic_preview_to_world.w_axis += site.anchor.extend(0.);
            cinematic_framing_to_world.w_axis += site.anchor.extend(0.);
            cinematic_site = Some(site);
            Some(translate(&centered, focus))
        } else { None };
        let initial_stance = if cinematic || live_chaos || self.showing_stone { focus } else { add(focus, model_stance) };
        let world_for_stance = |stance: [f32; 3]| translate(&l.world0, std::array::from_fn(|i| stance[i] - model_stance[i]));
        let placement = if let Some(floor) = self.chaos.floor().filter(|_| live_chaos) {
            if self.chaos_site.as_ref().is_none_or(|site| (site.0, site.1) != (view.serial, receiver.is_some())) {
                let locate = receiver.map(|(receiver, heading, skill)| {
                    (receiver, move |stance| receiver.place_for_skill(stance, heading, &world_for_stance(stance), skill))
                });
                let site = chaos_site(floor, initial_stance, &bounds.feet, locate);
                if native_drag_trace() && let Ok((caster, target)) = &site {
                    println!("906 bestiary Chaos supported feet serial={} entry={} caster={caster:?} target={:?}",
                        view.serial, view.trace_id(), target.map(|p| p.position));
                }
                self.chaos_site = Some((view.serial, receiver.is_some(), site));
            }
            match &self.chaos_site.as_ref()?.2 {
                Ok((caster, placement)) => { focus = *caster; *placement }
                Err(error) => return Some(error.clone()),
            }
        } else if let Some((receiver, direction, skill)) = receiver {
            match receiver.place_for_skill(initial_stance, direction, &world_for_stance(initial_stance), skill) {
                Ok(placement) => Some(placement),
                Err(error) => return Some(format!("Skeleton position unavailable ({error})")),
            }
        } else { None };
        let origin = if let Some(model) = cinematic_model { [model[12], model[13], model[14]] }
            else if self.showing_stone || live_chaos { std::array::from_fn(|i| focus[i] - model_stance[i]) } else { focus };
        let stance = add(origin, model_stance);
        // Plan against the fixed receiver after placement. The stage and camera keep their
        // original anchors; only the caster and its attachments follow the path.
        let travel = if let Some(SkillRead::Ready(skill)) = self.activity.as_ref().map(|a| &a.state)
            && let PreparedSkill::Duriel(cast, _) = skill.as_ref() {
            let goal = if let Some(target) = placement {
                Some((target.position, target.size))
            } else if let Some(model) = cinematic_model {
                actor_forward(&model).ok().map(|[x, z]| {
                    ([stance[0] + x * cast.distance(), stance[1], stance[2] + z * cast.distance()], 0)
                })
            } else { None };
            goal.and_then(|(at, size)| cast.route(stance, at, size)).map(|route| {
                let (sample,seconds,offset) = cast.moving_pose(&route,elapsed);
                clip = sample.to_owned();
                t = seconds;
                dur = l.set.duration(&clip).unwrap_or(dur);
                (route,offset)
            })
        } else { None };
        let caster_offset = travel.as_ref().map_or([0.;3],|(_,offset)| *offset);
        let local_yaw = view.yaw + placement.filter(|_| live_chaos).map_or(0., |target| {
            (target.position[0] - stance[0]).atan2(stance[2] - target.position[2]) - 28_f32.to_radians()
        });
        let (receiver_placement, joint_envelope, receiver_head) = if let Some((receiver, _, _)) = receiver && let Some(placement) = placement {
            let local_bounds: Vec<_> = receiver.points(placement)
                .map(|point| std::array::from_fn(|axis| point[axis] - origin[axis])).collect();
            let mut joint = bounds.envelope.clone();
            if let Some((route,_)) = &travel {
                let end = route.end_offset();
                joint.extend(bounds.envelope.iter().map(|p| add(*p,end)));
            }
            joint.extend(local_bounds);
            (Some(placement), Some(joint), Some(receiver.reference_head(placement)))
        } else { (None, None, None) };
        let envelope = joint_envelope.as_deref().unwrap_or(&bounds.envelope);
        let (pivot, composition) = preview_composition(origin, locked_focus, receiver_head, &bounds.reference);
        let framing = OrbitFit {
            envelope, origin, stance, focus: std::array::from_fn(|i| pivot[i] - stance[i]),
            strip: if full_screen && !cinematic { clear_x } else { strip.1 - strip.0 },
            fill: FILL, target_h: h, floor_only: self.showing_stone || live_chaos,
        };
        let body_axis = bounds.body;
        let lens = if cinematic || receiver_placement.is_some() {
            None
        } else {
            let lens_key = OrbitLensKey { serial: view.serial, backdrop, extent: (w, h), origin, strip: framing.strip, fit_epoch };
            if self.orbit_lens.as_ref().is_none_or(|(key, _)| *key != lens_key) {
                self.orbit_lens = OrbitLens::new(&framing, composition, w, h, body_axis, focus_from_head).map(|lens| (lens_key, lens));
            }
            self.orbit_lens.as_ref().map(|(_, lens)| *lens)
        };
        let camera_at = |yaw, tilt, zoom| {
            if receiver_placement.is_some() {
                targeted_preview_camera(&framing, w, h, yaw, tilt, zoom)
            } else {
                lens.map(|lens| lens.camera(yaw, tilt, zoom))
            }
        };
        let cinematic_lens = self.cinematic.live.as_deref().zip(cinematic_site.as_ref()).map(|(scene, site)| {
            // Zoom aims at head height on the turn axis. The point stays fixed while the
            // actor turns, and the head stays within its horizontal offset from the axis.
            let head = cinematic_framing_to_world.transform_point3(Vec3::from_array(locked_focus));
            let axis = turn_axis.map(|axis| cinematic_framing_to_world.transform_point3(Vec3::from_array(axis)));
            let head = axis.map_or(head, |axis| Vec3::new(axis.x, head.y, axis.z));
            // Bound a full turn about that axis. No visible part may reach the near plane.
            let near_key = (fit_key(scene.act), site.anchor.to_array().map(f32::to_bits));
            let near_ticks = match self.cinematic_near.filter(|(key, at, _)| (*key, *at) == near_key) {
                Some((_, _, ticks)) => ticks,
                None => {
                    let points = axis.map(|axis| turn_circles(&bounds.envelope, cinematic_framing_to_world, axis)).unwrap_or_default();
                    let ticks = scene.near_clear_ticks((w, h), &points, head);
                    self.cinematic_near = Some((near_key.0, near_key.1, ticks));
                    ticks
                }
            };
            if self.cinematic_viewport.is_some()
                && let Some(mode) = camera_mode
            {
                let mut automatic = 0;
                if mode == CinematicCameraMode::Auto && !matches!(scene.act, 1 | 2) {
                    let key = fit_key(scene.act);
                    let anchor = site.anchor.to_array().map(f32::to_bits);
                    let (_, _, fit) = self.cinematic_fit.filter(|(cached, at, _)| *cached == key && *at == anchor).unwrap_or_else(|| {
                        let points = bounds.envelope.iter().map(|&p| {
                            cinematic_framing_to_world.transform_point3(Vec3::from_array(p))
                        });
                        let fit = if scene.act == 3 {
                            let axis = axis.unwrap_or(site.anchor);
                            let sweep = turn_circles(&bounds.envelope, cinematic_framing_to_world, axis);
                            scene.initial_camera_fit((w, h), clear_x, sweep.into_iter())
                        } else {
                            scene.initial_camera_fit((w, h), clear_x, points)
                        };
                        let result = (key, anchor, fit);
                        self.cinematic_fit = Some(result);
                        result
                    });
                    automatic = fit;
                }
                let ordinary_zoom = mode != CinematicCameraMode::Auto || automatic == 0;
                let zoom = if ordinary_zoom { view.zoom } else { 1. };
                let (lens, settings) = scene.controlled_camera((w, h), mode, automatic, zoom, Some(head), near_ticks);
                self.cinematic_lens = Some((settings, ordinary_zoom));
                return lens;
            }
            scene.actor_camera((w, h), site, view.zoom, head, experiment, near_ticks)
        });
        let cinematic_camera = cinematic_lens.map(|lens| lens.matrices);
        // Trace only: the nearest body point along the lens, at the drawn heading.
        let cinematic_body_depth = cinematic_lens.filter(|_| native_drag_trace()).map(|lens| bounds.envelope.iter()
            .map(|&p| (cinematic_preview_to_world.transform_point3(Vec3::from_array(p)) - lens.eye).dot(lens.forward))
            .fold(f32::INFINITY, f32::min));
        let local_camera = cinematic_camera.or_else(|| camera_at(local_yaw, view.tilt_deg, view.zoom));
        let local_camera_fit = local_camera.is_some();
        let mut cam = local_camera.unwrap_or_else(|| {
            let (vm, pm, _) = camera(envelope, origin, framing.strip, w as f32 / h as f32);
            (vm, pm)
        });
        if (self.showing_stone || live_chaos) && !self.proof.bare
            && let Some(activity) = self.activity.as_mut()
            && let SkillRead::Ready(prepared) = &activity.state
            && matches!(prepared.as_ref(),
                PreparedSkill::Shaman(..) | PreparedSkill::Glacial(..) | PreparedSkill::FrostNova(..)
                | PreparedSkill::Curse(..) | PreparedSkill::Inferno(..))
        {
            let viewport = (w, h, framing.strip);
            if activity.projectile_fit.as_ref().is_none_or(|fit| fit.viewport != viewport) {
                let center = [focus[0], focus[2]];
                let aim = |distance| std::array::from_fn(|i| center[i] + activity.direction[i] * distance);
                let world = translate(&l.world0, origin);
                let points = match prepared.as_ref() {
                    PreparedSkill::Shaman(cast, resources, _) => {
                        resources.framing_points(cast, &world, center, aim(cast.target_hd))
                    }
                    PreparedSkill::Glacial(cast, resources, _) => {
                        let target = aim(skills::DEFAULT_TARGET_HD);
                        resources.framing_points(cast, [world[12], world[13], world[14]], center, target, focus[1])
                    }
                    PreparedSkill::FrostNova(_, resources, nova, _) => Ok(nova.points(resources, &world, focus[1])),
                    PreparedSkill::Inferno(source, _) => source.resources.framing_points(&source.cast, &world),
                    PreparedSkill::Curse(mode, mounts, _) => receiver_placement.map(|placement| {
                        curse_target::curse_points(placement, &world, mode.framing_extents(), mounts, focus[1])
                    })
                        .ok_or_else(|| "missing curse target fit".to_owned()),
                    _ => unreachable!("only source-fitted skills enter the framing branch"),
                };
                let distance_scale = match (points, camera_at(activity.framing_yaw, 0., 1.)) {
                    (Ok(mut points), Some((view_m, projection))) => {
                        points.extend(envelope.iter().map(|&point| add(origin, point)));
                        projectile_distance_scale(&points, pivot, &view_m, &projection, framing.strip).unwrap_or(1.)
                    }
                    (Err(e), _) => {
                        println!("906 bestiary projectile framing unavailable: {e}");
                        1.
                    }
                    _ => 1.,
                };
                if native_drag_trace() {
                    println!("906 bestiary projectile fit serial={} distance_scale={distance_scale:.5} strip={:.5}", view.serial, framing.strip);
                }
                activity.projectile_fit = Some(ProjectileFit { viewport, distance_scale });
            }
            if let Some(fit) = &activity.projectile_fit {
                extend_orbit(&mut cam.0, &cam.1, pivot, fit.distance_scale);
            }
        }
        let reached = projected_fill(&bounds.envelope, origin, &cam.0, &cam.1, framing.strip)
            .map(|(_, _, fill, wide)| (fill, wide));
        let fill_line = reached.map_or("fill unknown (a corner behind the eye)".to_string(), |(f, wide)| format!("fill {:.0} % ({} limits)", f * 100., if wide { "width" } else { "height" }));
        let mut stage = None;
        let mut stage_notice = None;
        let travel_before = self.stone.motion.travel;
        let stone_correction = if self.showing_stone {
            let mode = if l.rest_pose || missing_clip || travel.is_some() { "NU" } else { view.mode() };
            stage_notice = self.stone.notice();
            Some(self.stone.movement(&l.set, view.trace_id(), mode, &clip, view.serial, elapsed, t,
                &l.world0, skill_motion))
        } else { None };
        if !cinematic && backdrop == StageKind::Camp { match self.stage.step(focus, &self.root) {
            Status::Off => {}
            Status::Wait(line) => stage_notice = Some(line),
            Status::Failed => stage_notice = Some("Chaos backdrop unavailable. See the viewer log.".into()),
            Status::Ready(m) => {
                let [x, y, z] = m.request.s;
                let s = [x, if m.request.chaos { y } else { m.s_floor.unwrap_or(y) }, z];
                let stage_origin = std::array::from_fn(|i| s[i] - model_stance[i]);
                // Keep the lighting donor at the player. Translate actor and attachments together
                // into stage coordinates before applying the shared camera and crop.
                let o = std::array::from_fn(|i| stage_origin[i] - focus[i]);
                let mut live = None;
                let requested_tilt = view.tilt_deg;
                let framing = OrbitFit { origin: stage_origin, stance: s, floor_only: m.request.chaos, ..framing };
                let source_index = framing.source_level(&m.levels, composition, PREVIEW_ZOOM_MIN);
                let source = &m.levels[source_index];
                if m.request.chaos {
                    let desired = OrbitCamera { yaw: view.yaw, half: framing.orbit_half(source, composition, PREVIEW_ZOOM_MIN),
                        tilt_deg: requested_tilt, focus: framing.focus };
                    if self.orbit.is_none() && !self.orbit_start_failed && self.stage.orbit_slot_available() {
                        match Orbit::start(&self.root) {
                            Ok(orbit) => self.orbit = Some(orbit),
                            Err(e) => {
                                self.orbit_start_failed = true;
                                self.say("orbit startup", format!("rotating stage unavailable ({e})"));
                            }
                        }
                    }
                    if let Some(orbit) = self.orbit.as_mut() {
                        orbit.update(device, queue, desired, |pose| framing.limit_tilt(source, composition, pose, view.zoom));
                        if let Some((meta, _)) = &orbit.shown
                            && meta.request.camera.focus == desired.focus
                            && let Some(crop) = framing.crop(&meta.level, composition, meta.request.camera.tilt_deg, view.zoom)
                        {
                            live = Some((meta.level.clone(), crop));
                        }
                    }
                }
                let orbit_failed = self.orbit_start_failed || self.orbit.as_ref().is_some_and(|orbit| orbit.failure.is_some());
                if orbit_failed {
                    stage_notice = Some(if live.is_some() {
                        "Backdrop rotation stopped. Showing the last rendered angle."
                    } else {
                        "Backdrop orbit unavailable."
                    }.into());
                } else if live.is_none() && m.request.chaos {
                    stage_notice = Some("Preparing backdrop orbit...".into());
                }
                // Until a matching live frame arrives, the cached camera and both
                // layers stay together at the neutral angle.
                let selected = live.as_ref().map(|(level, crop)| (level, *crop, usize::MAX)).or_else(|| {
                    Some((source, framing.crop(source, composition, 0., view.zoom)?, source_index))
                });
                match selected {
                    Some((lv, c, level)) => {
                        let line = format!("{}: stage level {level} (half height {:.1} HD), crop half {:.3}, pixel scale {:.2} target px per stage px{}", view.subject.label(), lv.half, c.half, c.scale, if c.scale > 1. { " (sampled up)" } else { "" });
                        self.say(&format!("stage {} {level}", view.subject.label()), line);
                        let gpu = if level == usize::MAX { Ok(self.stage_texture(level)) } else { self.stage.level_gpu(device, queue, level) };
                        match gpu {
                            Ok(Some(_)) => {
                                cam = (mul4(&translation(o), &lv.view), c.projection(&lv.projection));
                                let shadow = lv.key.as_ref().filter(|_| !self.proof.bare && !self.proof.unshadowed).and_then(|key| {
                                    let direction = sh::key_slice_forward(key.direction, sh::DEFAULT_SHADOW_PITCH);
                                    let slice = sh::fit_slice(direction, s, &lv.view, &lv.projection, sh::DIRECTIONAL_RESOLUTION, true).ok()?;
                                    Some(ShadowDraw {
                                        caster_clip: mul4(&translation(o), &slice.clip),
                                        screen_to_world: sh::inverse(&mul4(&lv.view, &lv.projection))?,
                                        world_to_shadow: slice.texture,
                                        platform: [s[0], s[2], key.receiver_radius.powi(2), sh::RECEIVER_NORMAL_OFFSET],
                                    })
                                });
                                stage = Some(StageDraw { level, crop_uv: c.uv(), stage_size: (lv.width, lv.height), shadow });
                                self.say(&format!("contact {} {clip}", view.subject.label()), format!("{}: stance {:?}, model origin {stage_origin:?}, stage contact {s:?}, crop {:?}, preview {:?}, strip {:?}", view.subject.label(), model_stance, c.uv(), [area.x, area.y, area.w, area.h], strip));
                            }
                            Ok(None) => stage_notice = Some("Loading the Chaos backdrop...".into()),
                            Err(e) => {
                                stage_notice = Some("Chaos backdrop unavailable. See the viewer log.".into());
                                self.say(&format!("stage err {e}"), format!("stage level {} not loaded: {e}", c.level));
                            }
                        }
                    }
                    None => {
                        stage_notice = Some("The Chaos backdrop does not fit this preview.".into());
                        self.say(&format!("stage none {}", view.subject.label()), format!("{}: no stage level sees the unit", view.subject.label()));
                    }
                }
            }
        } }
        Self::ensure_composite(&mut self.composite, &mut self.composite_pending, device);
        if self.targets.as_ref().map(|t| t.size) != Some((w, h)) {
            self.targets = Some(Targets::new(device, w, h));
            if let Some(gpu) = &mut self.gpu { gpu.hair = None; }
        }
        let wraith_bloom = self.proof.wraith_bloom(l.effects.as_ref());
        if (gameplay_bloom || wraith_bloom) && !cinematic && let Some(target) = self.targets.as_mut() && target.bloom.is_none() {
            match env.bloom_fields().and_then(|fields| display.preview_bloom(device, &target._hdr[0], fields)) {
                Ok(bloom) => target.bloom = Some(bloom),
                Err(error) => return Some(format!("Preview bloom preparation failed ({error})")),
            }
        }
        if !self.proof.bare && let Some(name) = deferred_projectile {
            match self.prepare_projectile_render((device, queue), cam.1, focus) {
                Ok(true) => skill_audio_frame(Some(view.serial)),
                Ok(false) => return Some(format!("Preparing {name} rendering...")),
                Err(error) => {
                    let message = format!("Skill preview unavailable ({error})");
                    if let Some(activity) = self.activity.as_mut() {
                        activity.state = SkillRead::Failed(error);
                    }
                    return Some(message);
                }
            }
        }
        if l.ring.is_none() {
            // Resident entries stage any combination of their pooled equipment.
            let equipment_models = l.weapon.iter().chain(l.shield.iter().map(|(_, w)| w))
                .chain(l.extras.iter().map(|(_, _, w)| w))
                .map(|w| w.model_count as u32).sum::<u32>() + l.resident.as_ref().map_or(0, Resident::pool_models);
            match BankRing::new(device, 3, preview_bank_slots(equipment_models)) {
                Ok(ring) => l.ring = Some(ring),
                Err(e) => return Some(format!("Render view: bank ring ({e:?})")),
            }
        }
        let light_tracking = l.clouds.get(&clip).map_or(bounds.light_head, |body| body.light_head);
        let mut cinematic_receipt = if (self.cinematic_experiment.is_some() || self.cinematic_ordinary_fixture)
            && let Some((scene, (lens, site))) = self.cinematic.live.as_deref().zip(cinematic_lens.zip(cinematic_site.as_ref()))
            && scene.capture_ready()
        {
            let mut lo = [f32::INFINITY; 2];
            let mut hi = [f32::NEG_INFINITY; 2];
            let mut near_cut = 0;
            // An explicit animation-phase fixture reports the exact skinned body
            // at that phase, including the moving wing tips, and every near cut.
            let actual_pose = if self.cinematic_fixture_phase.is_some() {
                let (rows, _) = match l.set.skin(&clip, t) {
                    Ok(pose) => pose,
                    Err(error) => return Some(format!("Cinematic phase capture: {error}")),
                };
                Some(rows.iter().flat_map(|row| row.chunks_exact(20))
                    .map(|v| transform_point(raw20_position(v), &l.world0)).collect::<Vec<_>>())
            } else { None };
            let silhouette = actual_pose.as_deref().unwrap_or(&bounds.reference);
            for &point in silhouette {
                let p = cinematic_preview_to_world.transform_point3(Vec3::from_array(point));
                if let Some([x, y]) = project_point(p.to_array(), &cam.0, &cam.1) {
                    lo = [lo[0].min(x), lo[1].min(y)];
                    hi = [hi[0].max(x), hi[1].max(y)];
                } else { near_cut += 1; }
            }
            Some(serde_json::json!({
                "actor_id": view.trace_id(), "act": scene.act, "extent": [w, h], "clip": clip, "pose_s": t,
                "zoom": view.zoom, "camera": scene.camera_metrics(lens, site), "anchor_hd": site.anchor.to_array(),
                "requested_site_hd": site.requested.to_array(), "displacement_hd": site.displacement.to_array(),
                "placement_status": site.status, "jetty_width_hd": site.jetty_width,
                "floor": site.support, "silhouette_ndc": [lo, hi], "near_cut_samples": near_cut,
                "silhouette_samples": silhouette.len(), "flying": view.source_flying,
                "pose_phase": self.cinematic_fixture_phase,
                "head_is_joint": focus_from_head,
            }))
        } else { None };
        let pad_lighting = cinematic::PadLighting::for_actor(self.cinematic_act, camera_mode == Some(CinematicCameraMode::Auto),
            cinematic_site.map_or(Vec3::ZERO, |site| site.displacement), experiment);
        let decal_ground = cinematic || stone_correction.is_some();
        let r = self.draw(l, &clip, t, (elapsed, scene_origin), w, h, view, (device, queue, env, pipeline, windows, terrain, lights, display),
            casting, (focus, stance), travel.as_ref().map(|(route,_)| route.as_ref()), caster_offset, lighting_focus, cam, &mut stage, live_chaos, stone_correction, receiver_placement, light_tracking, model_stance, cinematic_model, pad_lighting,
            (ground_effect && decal_ground).then_some(((view.serial, effect_cycle), effect_time)),
            timed.as_ref().map(|(effects, context)| timed_fx::Draw { effects, context, time: effect_time, cycle: effect_cycle, detonate }));
        match r {
            Ok((effects, displayed)) => {
                if let Some((receipt, scene)) = cinematic_receipt.as_mut().zip(self.cinematic.live.as_deref()) {
                    let (seconds, ambient_drawn) = scene.capture_time();
                    receipt["scene_time_s"] = serde_json::json!(seconds);
                    receipt["ambient_ready"] = serde_json::json!(ambient_drawn);
                    if let Some(rim) = scene.capture_sky_rim() {
                        receipt["sky_rim"] = rim;
                    }
                    if let Some(pad) = scene.capture_pad_lighting() {
                        receipt["act2_pad_lighting"] = pad;
                    }
                }
                self.cinematic_receipt = cinematic_receipt;
                if native_drag_trace() && view.monster.is_some_and(|m| m.hd_dir == arach_visibility::HD)
                    && let Some(visibility) = &l.layer_visibility
                {
                    println!("906 Bestiary Arachnid layers ui_frame={} actor={} clip={clip} pose={t:.6} mask={}",
                        self.ui_frames, view.trace_id(), visibility.mask(&clip, t));
                }
                let start_after_draw = detonate || (ground_effect && decal_ground) || timed.is_some() || self.activity.as_ref().is_some_and(|a| {
                    matches!(&a.state, SkillRead::Ready(prepared) if prepared.requires_receiver())
                });
                self.clock = Some((view.serial, preview_start(previous_start, t0, self.capture_now.unwrap_or_else(Instant::now), start_after_draw)));
                if native_drag_trace() && self.frame % 2 == 0 {
                    if let Some((route,_)) = &travel && let Some(receiver) = placement {
                        println!("906 Duriel Charge motion serial={} clip={clip} elapsed={elapsed:.6} from={stance:?} at={:?} receiver={:?} arrival={:.6}",view.serial,add(stance,caster_offset),receiver.position,route.arrival());
                    }
                    let live = stage.as_ref().filter(|s| s.level == usize::MAX)
                        .and_then(|_| self.orbit.as_ref()?.shown.as_ref())
                        .map(|(meta, _)| meta.request);
                    let stone_active = self.showing_stone && self.stone.gpu.is_some();
                    let applied = (-cam.0[2]).atan2(cam.0[10]).rem_euclid(std::f32::consts::TAU);
                    let applied_tilt = preview_tilt_from_view(&cam.0);
                    let camera = if cinematic_camera.is_some() { "cinematic" } else if stage.is_some() { "staged" } else if local_camera_fit { "local" } else { "envelope" };
                    let stage_yaw = if stone_active || live.is_some() || live_chaos { applied } else { 0. };
                    let generation = live.map_or(0, |request| request.generation);
                    let elapsed = (now - t0).as_secs_f32();
                    let orbit_ready = self.orbit.as_ref().is_some_and(|o| o.shown.is_some());
                    let backdrop = if cinematic_camera.is_some() { "cinematic" } else if live_chaos { "chaos-live" } else if stone_active { "stone" } else { stage.as_ref().map_or("none", |s| if s.level == usize::MAX { "orbit" } else { "cached" }) };
                    if let Some(act) = self.cinematic_act {
                        let lights = view.lighting;
                        println!("906 bestiary cinematic frame={} act={act} entry={} extent={w}x{h} monster_brightness={} light_distance={} environment=original",
                            self.frame, view.trace_id(), lights.monster_brightness_pct, lights.monster_distance_hd);
                    }
                    if let (Some(site), Some(lens), Some(min_depth)) = (cinematic_site.as_ref(), cinematic_lens, cinematic_body_depth) {
                        let axis = turn_axis.map(|axis| cinematic_preview_to_world.transform_point3(Vec3::from_array(axis)).to_array());
                        let near_ticks = self.cinematic_near.map_or(0, |(_, _, ticks)| ticks);
                        println!("906 bestiary body focus frame={} ui_frame={} entry={} yaw={:.5} zoom={:.5} anchor={:?} requested={:?} status={} support={:?} turn_axis={axis:?} near_ticks={near_ticks} eye={:?} min_body_depth={min_depth:.4}",
                            self.frame, self.ui_frames, view.trace_id(), view.yaw, view.zoom, site.anchor.to_array(), site.requested.to_array(),
                            site.status, site.support.map(|s| [s.min, s.median, s.max]), lens.eye.to_array());
                    }
                    let screen = |p| project_point(add(origin, p), &cam.0, &cam.1).map_or([f32::NAN; 2], |[x, y]| {
                        [area.x + (1. + x / (strip.1 - strip.0)) * area.w * 0.5, area.y + (1. - y) * area.h * 0.5]
                    });
                    let [head_x, head_y] = screen(locked_focus);
                    let [_, foot_y] = screen(model_stance);
                    if view.source_flying {
                        println!("906 bestiary flight frame={} entry={} clip={clip} pose={t:.6} backdrop={backdrop} authored_neutral_min_y={:.6} model_base_y={:.6} floor_y={:.6}",
                            self.frame, view.trace_id(), l.stance[1], origin[1], stance[1]);
                    }
                    if stage.is_none() && let Some(focus) = lens.map(|lens| lens.pivot(view.zoom)).or(
                        receiver_placement.is_some().then_some(pivot),
                    ) {
                        let depth = transform_point(focus, &cam.0)[2];
                        let [x, y] = project_point(focus, &cam.0, &cam.1).unwrap_or([f32::NAN; 2]);
                        println!("906 bestiary orbit lens frame={} serial={} pivot={focus:?} depth={depth:.5} focal={:.5},{:.5} pivot_ndc={x:.6},{y:.6} scale={:.6} reference_time={reference_time:.5}",
                            self.frame, view.serial, cam.1[0], cam.1[5], cam.1[5] / depth);
                    }
                    if let Some(head) = receiver_head {
                        println!("906 bestiary cast camera frame={} serial={} caster_head={:?} receiver_head={head:?} orbit_midpoint={pivot:?}",
                            self.frame, view.serial, add(origin, locked_focus));
                    }
                    let [anchor_x, anchor_y, anchor_z] = locked_focus;
                    let source = if focus_from_head { "head" } else { "upper_body" };
                    println!("906 bestiary native frame={} entry={} serial={} clip={clip} elapsed={elapsed:.6} pose={t:.6} duration={dur:.6} requested_yaw={:.6} applied_yaw={applied:.6} orbit_ready={orbit_ready} backdrop={backdrop} generation={generation} requested_tilt={:.6} applied_tilt={applied_tilt:.6} stage_yaw={stage_yaw:.6} head_x={head_x:.3} head_y={head_y:.3} foot_y={foot_y:.3} anchor_x={anchor_x:.6} anchor_y={anchor_y:.6} anchor_z={anchor_z:.6} focus_source={source} zoom={:.5} camera={camera}",
                        self.frame, view.trace_id(), view.serial, view.yaw, view.tilt_deg, view.zoom);
                    if stone_active {
                        let travel = self.stone.motion.travel;
                        let [dx, dz] = std::array::from_fn(|i| (travel[i] - travel_before[i]) as f32);
                        let [fx, fz] = actor_forward(&l.world0).unwrap_or_default();
                        let project_dir = |x: f32, z: f32| {
                            let length = x.hypot(z);
                            if length <= 1e-6 { return [0.; 2]; }
                            let from = project_point(focus, &cam.0, &cam.1);
                            let to = project_point(add(focus, [x / length, 0., z / length]), &cam.0, &cam.1);
                            from.zip(to).map_or([0.; 2], |(p, q)| {
                                [(q[0] - p[0]) * area.w / (strip.1 - strip.0), (p[1] - q[1]) * area.h]
                            })
                        };
                        println!("906 bestiary stone frame={} serial={} travel={travel:?} motion={} world_forward=[{fx:.6},{fz:.6}] world_delta=[{dx:.6},{dz:.6}] screen_forward={:?} screen_travel={:?}",
                            self.frame, view.serial, self.stone.motion.path_kind(view.mode()), project_dir(fx, fz), project_dir(dx, dz));
                    }
                }
                let backdrop = match stage {
                    Some(stage) if stage.level == usize::MAX => 3,
                    Some(_) => 2,
                    None if live_chaos => 4,
                    None if self.showing_stone && self.stone.gpu.is_some() => 1,
                    None if let Some(act) = self.cinematic_act => 4 + u64::from(act),
                    None => 0,
                };
                let cvi = l.effects.as_ref().and_then(|effects| effects.color_variant);
                let applied_palette = l.appearance.as_ref().and_then(|appearance| match appearance.encounter {
                    boss_appearance::Encounter::SourceVariant(selector) => Some(selector),
                    _ => None,
                }).or_else(|| cvi.and_then(|selector| u8::try_from(selector).ok()));
                if native_drag_trace() && self.frame % 8 == 0 && let Some(monster) = view.monster {
                    let material = l.appearance.as_ref().map(|appearance| (appearance.table.as_str(), appearance.entry));
                    println!("906 Bestiary elite appearance frame={} ui_frame={} serial={} id={} rank={:?} subtype={:?} difficulty={} superunique={:?} requested={:?} selected={:?} material={material:?} particle_cvi={cvi:?} cinematic={:?} clip={clip} pose_s={t:.6} elapsed_s={elapsed:.6}",
                        self.frame, self.ui_frames, view.serial, view.trace_id(), monster.rank, monster.champion_subtype,
                        monster.difficulty, monster.superunique_row, monster.elite_appearance,
                        view.material_variant.map(|value| value.selector), self.cinematic_act);
                }
                self.drawn = Some(Drawn { area, visible, quads_from: view.quads_from, strip, stage, effects, displayed,
                    view: cam.0, projection: cam.1, serial: view.serial,
                    history_serial: preview_history_id(view.serial, backdrop, applied_palette) });
                let block = (view.block().is_some() && !self.proof.bare && dur > 0.).then(|| {
                    if previous_start.is_none() {
                        // Initial bindings can take longer than a whole Block cycle.
                        // Playback starts with the first successfully drawn pose.
                        self.clock = Some((view.serial, self.capture_now.unwrap_or_else(Instant::now)));
                    }
                    if self.proof.phase.is_some() { 0 } else { (elapsed / dur as f64) as u64 }
                });
                let source_categories = self.activity.as_ref().is_some_and(|a| {
                    matches!(&a.state, SkillRead::Ready(prepared) if
                        matches!(prepared.as_ref(), PreparedSkill::Arrow(..) | PreparedSkill::Shaman(..)
                            | PreparedSkill::Glacial(..) | PreparedSkill::Reuse(..) | PreparedSkill::Projectile(..) | PreparedSkill::FrostNova(..)
                            | PreparedSkill::Curse(..) | PreparedSkill::Andariel(..) | PreparedSkill::Mephisto(..) | PreparedSkill::Duriel(..) | PreparedSkill::DurielJab(..) | PreparedSkill::Diablo(..)))
                });
                sound((!l.rest_pose && !missing_clip && (!active || source_categories))
                    .then(|| view.monster.map(|monster| (monster, clip.as_str(), t, dur, add(focus,caster_offset), block))).flatten());
                self.say(&format!("drawn {} {clip}", view.subject.label()), format!("drawing {} clip {clip} into {w}x{h} px (16:9; the centre strip {:.3}..{:.3}, its visible part composited); {fill_line}{}", view.subject.label(), strip.0, strip.1, if stage.is_some() { " before the stage crop" } else { "" }));
                if stage_notice.is_some() {
                    stage_notice
                } else if l.rest_pose {
                    Some("Rest pose. Source animations are unavailable.".into())
                } else if missing_clip {
                    Some(format!("{} unavailable. Showing {}.", view.clip(), clip))
                } else {
                    None
                }
            }
            Err(e) => {
                if view.block().is_some() {
                    self.clock = None;
                }
                self.say(&format!("err {} {e}", view.subject.label()), format!("{}: not drawn: {e}", view.subject.label()));
                Some(format!("Render view: {e}"))
            }
        }
    }

    fn stage_texture(&self, level: usize) -> Option<&crate::bestiary_stage::LevelGpu> {
        if level == usize::MAX {
            self.orbit.as_ref()?.shown.as_ref().map(|(_, texture)| texture)
        } else {
            self.stage.gpu().filter(|g| g.level == level)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(&mut self, l: &mut Loaded, clip: &str, t: f32, (elapsed, scene_origin): (f64, f64), w: u32, h: u32, view: &RenderView, (device, queue, env, pipeline, windows, terrain, lights, display): ViewInputs<'_>, casting: CasterInputs<'_>, (focus, caster_feet): ([f32; 3], [f32; 3]), charge_route: Option<&skills::duriel::charge::Route>, caster_offset:[f32;3], lighting_focus: [f32; 3], (view_m, proj): ([f32; 16], [f32; 16]), stage: &mut Option<StageDraw>, live_chaos: bool, stone_correction: Option<[f32; 3]>,
        receiver_placement: Option<curse_target::Placement>, light_tracking: PreviewHead,
        model_stance: [f32; 3],
        cinematic_model: Option<[f32; 16]>,
        pad_lighting: cinematic::PadLighting,
        fallen_clock: Option<((u64, u64), f64)>,
        timed: Option<timed_fx::Draw<'_>>,
    ) -> Result<(Option<EffectComposite>, Option<wgpu::TextureView>), String> {
        let e = |e: d2r_render::Error| format!("{e:?}");
        // A hidden body masks every layer: no body group, Ghostly cover or body caster is drawn,
        // while the skeleton still poses the selected attachments.
        let body_hidden = l.body_hidden;
        // bestiaryreuse BE6: a mounted helm's ChangeMeshLayersOnAttach on top of the timeline mask.
        let actor_layers = if body_hidden { Some(0) } else {
            l.attach_layers.mask(l.layer_visibility.as_ref().map(|visibility| visibility.mask(clip, t)),
                l.extras.iter().map(|(part, code, _)| (part.as_str(), code.as_str())))
        };
        let mut hidden_groups = actor_layers.map_or_else(Vec::new, |mask| l.set.preview_hidden_layers(mask));
        // Resident part variants not selected now (before the timeline exclusions are counted, so
        // the Ghostly passes exclude them too).
        if let Some(resident) = l.resident.as_ref().filter(|_| !body_hidden) {
            hidden_groups.extend_from_slice(&resident.hidden.draws);
        }
        let ring = l.ring.as_mut().ok_or("preview bank ring")?;
        self.frame += 1;
        ring.begin_frame(self.frame);
        // The local stage and the actor use the same world-space stance.
        let correction = stone_correction.or(live_chaos.then_some([0.; 3]));
        let origin = correction.map_or(focus, |correction| std::array::from_fn(|i| focus[i] - model_stance[i] + correction[i]));
        let world = if let Some(model) = cinematic_model {
            model
        } else if self.proof.turn_body && view.mode() == "NU" {
            // Matched lighting capture: turn the neutral rig about its locked
            // head with the same camera and floor. Stock input never sets this.
            let rotation = [-1., 0., 0., 0., 0., 1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1.];
            let head = l.clouds.get(clip).ok_or("neutral head for lighting capture")?.focus;
            let rotated = d2r_animation::multiply(&l.world0, &rotation);
            let correction = add(origin, [2. * head[0], 0., 2. * head[2]]);
            translate(&rotated, correction)
        } else {
            translate(&l.world0, origin)
        };
        let world = if charge_route.is_some() { translate(&world,caster_offset) } else { world };
        let frame = AuthoredFrame { width: w, height: h, seconds: t, view: view_m, projection: proj };
        let settings = view.lighting;
        let stone_ground = self.stone.gpu.is_some() && stone_correction.is_some();
        let fallen_clock = fallen_clock.filter(|_| self.cinematic.live.is_some() || stone_ground);
        let decal_frames = l.fallen_decals.frames(fallen_clock, &world, &frame.view)?;
        if native_drag_trace() && let Some(((serial, cycle), seconds)) = fallen_clock
            && let Some(f) = decal_frames.iter().find(|f| f.source.key == fx::fallen_decals::DURIEL_DEATH)
        {
            let handles = f.instance.decals().live().filter(|(_, _, enabled)| *enabled).count();
            println!("906 Bestiary Duriel death decal VM ui_frame={} actor={} mode=cinematic/DT serial={serial} cycle={cycle} time={seconds:.6} tick={} handles={handles}",
                self.ui_frames, view.trace_id(), f.instance.frame);
        } else if native_drag_trace() && let Some(((serial, cycle), seconds)) = fallen_clock
            && let Some(f) = decal_frames.iter().find(|f| f.source.key == fx::fallen_decals::VILE_BLOOD)
        {
            let handles = f.instance.decals().live().filter(|(_, _, enabled)| *enabled).count();
            println!("906 Bestiary Vile Mother decal VM ui_frame={} actor={} mode=cinematic/S1 serial={serial} cycle={cycle} time={seconds:.6} tick={} handles={handles}",
                self.ui_frames, view.trace_id(), f.instance.frame);
        } else if native_drag_trace() && let Some(((serial, cycle), seconds)) = fallen_clock
            && let Some(f) = decal_frames.first() && view.mode() == "DT"
            && fx::fallen_decals::death::for_program(&f.source.key).is_some()
        {
            let handles = f.instance.decals().live().filter(|(_, _, enabled)| *enabled).count();
            println!("906 Bestiary death decal VM ui_frame={} actor={} mode=cinematic/DT serial={serial} cycle={cycle} time={seconds:.6} program={} tick={} handles={handles}",
                self.ui_frames, view.trace_id(), f.source.key, f.instance.frame);
        } else if native_drag_trace() && let Some(((serial, cycle), seconds)) = fallen_clock && view.mode() == "DT"
            && view.monster.is_some_and(|monster| monster.hd_dir == "fallen1")
        {
            let state = |program: &str| decal_frames.iter().find(|f| f.source.key == program).map_or((0, 0), |f| {
                (f.instance.frame, f.instance.decals().live().filter(|(_, _, enabled)| *enabled).count())
            });
            let (spray_tick, spray_handles) = state(fx::fallen_decals::SPRAY);
            let (arc_tick, arc_handles) = state(fx::fallen_decals::ARC);
            println!("906 Bestiary Fallen decal VM ui_frame={} actor={} mode=cinematic/DT serial={serial} cycle={cycle} time={seconds:.6} spray_tick={spray_tick} spray_handles={spray_handles} arc_tick={arc_tick} arc_handles={arc_handles}",
                self.ui_frames, view.trace_id());
        }
        let projections = decal_frames.iter().map(|f| cinematic::ground_decals::Event {
            program: &f.source.key, instance: f.instance, plans: &f.source.plans, world: f.world,
        }).collect::<Vec<_>>();
        if let Some(scene) = self.cinematic.live.as_deref_mut() {
            scene.prepare_with_decals(device, queue, &frame, self.frame, self.cinematic_experiment.unwrap_or_default().extend_sky(), pad_lighting, &projections)?;
        }
        let cinema = self.cinematic.live.as_deref();
        let (windows, terrain) = cinema.map_or((windows, terrain), |scene| scene.model_windows());
        let receiver_kind = if view.monster.is_some_and(|monster| monster.level_enemy)
            && l.entity_path.starts_with("data/hd/character/enemy/") {
            cinematic::Receiver::LevelEnemy
        } else { cinematic::Receiver::PreviewActor };
        let directional_count = cinema.map_or(1, |scene| scene.actor_directional_count(receiver_kind));
        let pose = l.set.pose_matrices(clip, t).map_err(e)?;
        let light_head = light_tracking.at(&pose.world, &world);
        let bank = |x: &[u8]| match cinema {
            Some(scene) => scene.bank(x, &frame, receiver_kind),
            None => env.bank_unit(x, &frame, STANDARD_UNIT_LIGHT),
        };
        let auxiliary_bank = |x: &[u8]| match cinema {
            Some(scene) => scene.bank(x, &frame, cinematic::Receiver::PreviewActor),
            None => env.bank_unit(x, &frame, STANDARD_UNIT_LIGHT),
        };
        let auxiliary_count = cinema.map_or(1, |scene| scene.actor_directional_count(cinematic::Receiver::PreviewActor));
        // bind on the first frame (or a new donor)
        let key = match cinema {
            Some(scene) => format!("cinematic-act-{}", scene.act),
            None => donor(lighting_focus, self.gpu.as_ref().map(|g| g.donor.as_str()), windows, terrain)
                .ok_or("no bound window near the player for the lighting")?,
        };
        let emissive_on = self.proof.appearance.emissive();
        let appearance = l.appearance.as_ref().filter(|appearance| appearance.needs_variant_pipeline());
        let ghostly = !self.proof.bare && (self.proof.ghostly || view.monster.is_some_and(|monster|
            monster.rank == d2r_bestiary::modifiers::Rank::Champion && monster.champion_subtype.is_some_and(|id| id.0 == 36)));
        // A Ghostly toggle keeps the bound unit; the requested state's surfaces
        // are prepared off the frame thread and swapped in below once complete.
        let ghost_state = l.ghost_prep.ghost(casting.0, &self.root, &l.set, ghostly || ghostly_prep::speculative() && l.first_drawn);
        let ghost_ready = match &ghost_state {
            ghostly_prep::Ghost::Failed(why) if ghostly => return Err(why.clone()),
            ghostly_prep::Ghost::Ready(..) => true,
            _ => false,
        };
        if self.boss_pipeline.is_none() && let Some(compiled) = l.variant_pipeline.take() {
            self.boss_pipeline = Some(d2r_render::map_cold::variant_body_shared(compiled, pipeline));
        }
        if let Some((policy, shared)) = l.caster_shared.take()
            && self.caster_shared.as_ref().is_none_or(|(cached, _)| *cached != policy)
        {
            self.caster_shared = Some((policy, shared));
        }
        if self.gpu.as_ref().is_none_or(|g| g.donor != key || g.emissive_on != emissive_on || g.uses_variant != appearance.is_some()) {
            let t_bind = Instant::now();
            let (donor, images) = match cinema {
                Some(scene) => scene.donor().actor_donor(),
                None => donor_inputs(&key, windows, terrain),
            }.map_err(e)?;
            let previous = self.gpu.take();
            let variant_only = previous.as_ref().is_some_and(|g| g.donor == key && g.emissive_on == emissive_on);
            let scene_shadows = cinema.and_then(|scene| scene.actor_shadow_bindings());
            let (views, light, spot_lights, prev_zombie, prev_zombie_parked, prev_caster, prev_hair, prev_effects, prev_timed) = match previous {
                Some(g) if variant_only => (
                    g.views, g.light, g.spot_lights,
                    g.zombie, g.zombie_parked, g.caster, g.hair, g.effects, g.timed_effects,
                ),
                Some(g) => (
                    g.views, light::PointGrid::new(device), scene_shadows.map(|_| light::PointGrid::new(device)),
                    None, None, None, None, None, None,
                ),
                None => {
                    let views = match l.uploaded_views.take() {
                        Some(views) => views,
                        None => {
                            let textures = l.set.textures.snapshot().map_err(e)?;
                            let mut views = upload_textures(device, queue, textures.as_slice()).map_err(|x| format!("textures: {x:?}"))?;
                            if let Some(appearance) = &l.appearance {
                                views.extend(upload_textures(device, queue, &appearance.masks).map_err(e)?);
                            }
                            views
                        }
                    };
                    (views, light::PointGrid::new(device), scene_shadows.map(|_| light::PointGrid::new(device)),
                        None, None, None, None, None, None)
                }
            };
            let sb = actor_source_bank(&donor, &world).map_err(e)?;
            let mut first = bank(&sb).map_err(e)?;
            let unmasked_first = appearance.filter(|variant| !variant.unmasked_groups.is_empty()).map(|_| first.clone());
            let mut pose = l.set.pose(clip, t).map_err(|x| format!("pose: {x:?}"))?;
            if !emissive_on {
                for group in pose.meshes.iter_mut().flat_map(|mesh| std::sync::Arc::make_mut(&mut mesh.groups)) {
                    group.block[3] = 0;
                }
            }
            let shadow_grid = spot_lights.as_ref().map_or(&light.buffers, |grid| &grid.buffers);
            let shadow_pipeline = scene_shadows.map_or(pipeline, |(pipe, _)| pipe);
            let shadows = scene_shadows.map(|(_, resources)| resources);
            let actor_pipeline = if let Some(appearance) = appearance {
                appearance.write_palette(&mut first);
                if self.boss_pipeline.is_none() {
                    self.boss_pipeline = Some(match l.variant_pipeline.take() {
                        Some(compiled) => d2r_render::map_cold::variant_body_shared(compiled, pipeline),
                        None => d2r_render::map_cold::variant_body_pipeline(device, &appearance.program, pipeline)?,
                    });
                }
                println!("906 bestiary actor palette {} {:?} entry={} table={} extra_masks={} masked_groups={} unmasked_groups={}",
                    view.trace_id(), appearance.encounter, appearance.entry, appearance.table, appearance.masks.len(),
                    appearance.masked_groups.len(), appearance.unmasked_groups.len());
                self.boss_pipeline.as_ref().ok_or("boss variant material pipeline")?
            } else { shadow_pipeline };
            let actor = ActorGpu::bind_preview_views(device, actor_pipeline, ring, &pose, sb, &first, &images, &views,
                if appearance.is_some() { &light.buffers } else { shadow_grid }, &l.set, shadows.filter(|_| appearance.is_none()))
                .map_err(|x| format!("bind: {x:?}"))?;
            let unmasked_actor = unmasked_first.as_ref().map(|bank| {
                actor.bind_preview_shared_geometry(device, shadow_pipeline, ring, &pose, bank, &images, &views, shadow_grid, &l.set, shadows)
            }).transpose().map_err(e)?;
            println!("906 bestiary view bound {} donor {key} in {:.1} ms", view.subject.label(), t_bind.elapsed().as_secs_f64() * 1e3);
            let t_surface = Instant::now();
            let ghost = match &ghost_state {
                ghostly_prep::Ghost::Ready(plan, prepared) if ghostly =>
                    Some(d2r_render::map_ghostly::Gpu::bind(casting.0, plan, prepared, &actor, emissive_on, &views, &light.buffers, &first, &images, [w,h]).map_err(e)?),
                _ => None,
            };
            let existing_zombie = prev_zombie.or(prev_zombie_parked);
            let (zombie, zombie_parked) = if ghost.is_some() {
                (None, existing_zombie)
            } else {
                let zombie = match existing_zombie {
                    Some(zombie) => Some(zombie),
                    None => l.zombie.as_ref().map(|programs| d2r_render::map_zombie_surface::Gpu::bind(casting.0, &self.root, programs, &l.set, &views, shadow_grid, &first, &images, shadows)).transpose().map_err(e)?,
                };
                (zombie, None)
            };
            println!("906 bestiary ghostfreeze unit surfaces bound {} ghostly={} in {:.1} ms (bind total {:.1} ms)", view.subject.label(), ghost.is_some(),
                t_surface.elapsed().as_secs_f64() * 1e3, t_bind.elapsed().as_secs_f64() * 1e3);
            self.gpu = Some(UnitGpu {
                ghostly: ghost.is_some(), ghost, zombie, ghost_parked: None, zombie_parked, bind_bank: first.clone(), donor_images: images.to_vec(), ghost_request: None,
                views, actor, unmasked_actor, light, spot_lights, donor: key, skinned: Some((clip.to_string(), t.to_bits())), emissive_on,
                uses_variant: appearance.is_some(),
                caster: prev_caster, hair: prev_hair, hair_drawn: false, effects: prev_effects, layered_transmission: None, timed_effects: prev_timed,
                #[cfg(feature = "dlss-nr")]
                nr_velocity: None,
            });
        }
        let g = self.gpu.as_mut().ok_or("bound unit")?;
        // Ghostly <-> Normal swap. The shown state stays drawn until the requested
        // one is complete; only buffers and bind groups are made here (programs, pipelines, the
        // lookup and the maps were prepared off-thread), and the other state stays parked.
        if g.ghost.as_ref().is_some_and(|ghost| ghost.extent() != [w,h]) || g.ghost_parked.as_ref().is_some_and(|ghost| ghost.extent() != [w,h]) {
            let shown = g.ghost.is_some();
            g.ghost = None;
            g.ghost_parked = None;
            if shown { g.zombie = g.zombie_parked.take(); g.ghostly = false; }
        }
        if ghostly != g.ghostly {
            if g.ghost_request.is_none_or(|(state, _)| state != ghostly) { g.ghost_request = Some((ghostly, Instant::now())); }
        } else { g.ghost_request = None; }
        let swap = ghostly_prep::swap(ghostly, g.ghostly, ghost_ready, || match (&l.zombie, &g.zombie_parked) {
            (Some(programs), None) => match l.ghost_prep.zombie(casting.0, programs, &l.set) {
                ghostly_prep::Ready::Failed(why) => Err(why),
                ghostly_prep::Ready::Ready => Ok(true),
                ghostly_prep::Ready::Pending => Ok(false),
            },
            _ => Ok(true),
        })?;
        if swap == ghostly_prep::Swap::ShowGhostly {
            let ghostly_prep::Ghost::Ready(plan, prepared) = l.ghost_prep.ghost(casting.0, &self.root, &l.set, false) else { return Err("Ghostly surfaces not prepared".into()) };
            let t_swap = Instant::now();
            let (ghost, how) = match g.ghost_parked.take() {
                Some(ghost) => (ghost, "parked"),
                None => (d2r_render::map_ghostly::Gpu::bind(casting.0, plan, prepared, &g.actor, emissive_on, &g.views, &g.light.buffers, &g.bind_bank, &g.donor_images, [w,h]).map_err(e)?, "bound"),
            };
            g.zombie_parked = g.zombie.take().or(g.zombie_parked.take());
            g.ghost = Some(ghost);
            g.ghostly = true;
            println!("906 bestiary ghostfreeze Ghostly shown ({how}, view frame {}, frame-thread {:.1} ms, requested {:.1} ms ago, off-thread preparation {:.1} ms)",
                self.frame, t_swap.elapsed().as_secs_f64() * 1e3, g.ghost_request.take().map_or(0., |(_, at)| at.elapsed().as_secs_f64() * 1e3), prepared.ms);
        } else if swap == ghostly_prep::Swap::ShowNormal {
            {
                let t_swap = Instant::now();
                let (zombie, how) = match (&l.zombie, g.zombie_parked.take()) {
                    (_, Some(zombie)) => (Some(zombie), "parked"),
                    (Some(programs), None) => {
                        let scene_shadows = cinema.and_then(|scene| scene.actor_shadow_bindings());
                        let shadow_grid = g.spot_lights.as_ref().map_or(&g.light.buffers, |grid| &grid.buffers);
                        (Some(d2r_render::map_zombie_surface::Gpu::bind(casting.0, &self.root, programs, &l.set, &g.views, shadow_grid, &g.bind_bank, &g.donor_images,
                            scene_shadows.map(|(_, resources)| resources)).map_err(e)?), "bound")
                    }
                    (None, None) => (None, "none needed"),
                };
                g.ghost_parked = g.ghost.take();
                g.zombie = zombie;
                g.ghostly = false;
                println!("906 bestiary ghostfreeze Normal shown (Zombie surfaces {how}, view frame {}, frame-thread {:.1} ms, requested {:.1} ms ago)",
                    self.frame, t_swap.elapsed().as_secs_f64() * 1e3, g.ghost_request.take().map_or(0., |(_, at)| at.elapsed().as_secs_f64() * 1e3));
            }
        }
        if emissive_on {
            g.actor.write_preview_emissive(queue, &l.set, clip, t, elapsed);
            if let Some(actor) = &mut g.unmasked_actor { actor.write_preview_emissive(queue, &l.set, clip, t, elapsed); }
        }
        if g.skinned.as_ref() != Some(&(clip.to_string(), t.to_bits())) {
            let raw = l.set.skin(clip, t).map_err(|x| format!("skin: {x:?}"))?.0;
            g.actor.write_vertices(queue, &raw).map_err(e)?;
            g.skinned = Some((clip.to_string(), t.to_bits()));
        }
        let mut source_fb = bank(&actor_source_bank(g.actor.source_bank(), &world).map_err(e)?).map_err(e)?;
        if let Some(actor) = &g.unmasked_actor { actor.write_root16(queue, &source_fb).map_err(e)?; }
        // The dedicated Zombie programs consume the actor's palette even for the identity row.
        let surface_palette = if l.zombie.is_some() || g.ghost.is_some() { l.appearance.as_ref() } else { appearance };
        if let Some(appearance) = surface_palette {
            appearance.write_palette(&mut source_fb);
        }
        let fb = &source_fb;
        if let Some(ghost) = &mut g.ghost { ghost.stage(queue, fb, g.actor.source_bank(), &pose.skin, surface_palette.is_some()).map_err(e)?; }
        if let Some(zombie) = &mut g.zombie { zombie.stage(queue, fb, g.actor.source_bank(), &pose.skin, surface_palette.is_some()).map_err(e)?; }
        let stone_light = if stone_correction.is_some() && self.stone.gpu.is_some() && !self.proof.bare && !self.proof.unshadowed {
            sh::FrameLight::try_from_bank(&source_fb, focus, &view_m, &proj, sh::shadow_quality()).map_err(e)?
        } else { None };
        let chaos_shadow = if live_chaos && !self.proof.bare && !self.proof.unshadowed && settings.map_brightness_pct > 0 {
            self.chaos.ready().and_then(|scene| scene.shadow(&frame))
        } else { None };
        let brightness = if self.proof.no_front_fill { 0 } else { settings.monster_brightness_pct };
        let distance = settings.monster_distance_hd;
        let source = if cinema.is_some() {
            g.light.set_head(&view_m, light_head, brightness, distance)?
        } else {
            g.light.stage_head(queue, &view_m, light_head, brightness, distance)?
        };
        standard_directional_set_guards(fb, directional_count).map_err(e)?;
        if native_drag_trace() && self.frame % 8 == 0 {
            let ray = [view_m[2], view_m[6], view_m[10]];
            println!("906 bestiary actor key frame={} serial={} head={light_head:?} ray={ray:?} brightness={brightness} distance={distance} body_control={} point={source:?} view={view_m:?} projection={proj:?}",
                self.frame, view.serial, self.proof.turn_body);
        }
        g.actor.write_root16(queue, fb).map_err(e)?;
        let off = ring.stage(fb).map_err(e)?;
        let shadow = stage.as_ref().and_then(|s| s.shadow);
        let previous_reaction = self.activity.as_ref().map(|activity| activity.receiver_hit).unwrap_or_default();
        let mut reaction = previous_reaction;
        let mut receiver = receiver_placement.and_then(|placement| {
            let ReceiverRead::Ready(receiver) = self.receiver.as_mut()? else { return None };
            Some((receiver.as_mut(), placement))
        });
        let hit_duration = receiver.as_ref().map(|(receiver, _)| receiver.hit_duration);
        let receiver_hit_time = hit_duration.and_then(|duration| reaction.age(elapsed, duration));
        use skills::skull::PreviewTarget;
        let target = receiver_placement.map(|placement| PreviewTarget {
            position_hd: placement.position, size: placement.size, alive: true,
            hostile: !self.proof.friendly_curse_target, attackable: true,
        });
        let ground_aim = if self.activity.is_some() {
            let [x, z] = actor_forward(&world)?;
            let reach = skills::DEFAULT_TARGET_HD;
            [world[12] + x * reach, caster_feet[1], world[14] + z * reach]
        } else { caster_feet };
        let cast_target = target.unwrap_or_else(|| PreviewTarget::ground(ground_aim));
        let (receiver_clock, tint) = if let Some(activity) = self.activity.as_mut()
            && let SkillRead::Ready(prepared) = &mut activity.state
            && let PreparedSkill::DurielFreeze(cast, Some(preview)) = prepared.as_mut() {
            preview.update(cast, elapsed, caster_feet, cast_target, |cue,at| skill_one_shot(activity.serial,cue,at))?
        } else { (elapsed,None) };
        let head_shift_hd = if let Some((receiver, placement)) = receiver.as_mut() {
            let shift = receiver.stage(*placement, receiver_clock, tint, receiver_hit_time, self.frame, device, queue, pipeline, &auxiliary_bank,
                &view_m, [brightness, distance], windows, terrain, cinema)?;
            if native_drag_trace() && self.frame % 8 == 0 {
                let [size_x, size_y, height] = [placement.size, placement.size_y, placement.height];
                println!("906 bestiary Skeleton receiver frame={} serial={} position={:?} yaw={:.6} head_shift={shift:?} hit_age={receiver_hit_time:?} weapon=scm shield=nil volume={size_x}x{size_y}x{height}",
                    self.frame, view.serial, placement.position, placement.heading_yaw());
            }
            shift
        } else { [0.; 3] };
        let mut curse = None;
        let mut diablo = None;
        let mut andariel = None;
        let mut freeze = None;
        let mut duriel = None;
        let mut jab = None;
        let mut mephisto = None;
        let mut inferno = None;
        let mut reuse = None;
        let (mut skull, arrow, mut shaman, mut glacial, mut succubus, mut frost_nova) = if let Some(activity) = self.activity.as_mut().filter(|_| !self.proof.bare)
            && let SkillRead::Ready(prepared) = &mut activity.state {
            match prepared.as_mut() {
                PreparedSkill::Skull(cast, resources) => (Some((activity.serial, activity.direction, &mut activity.skull, cast, resources)), None, None, None, None, None),
                PreparedSkill::Arrow(cast, preview) => (None, Some((activity.serial, activity.direction, cast, preview)), None, None, None, None),
                PreparedSkill::Shaman(cast, resources, preview) => (None, None, Some((activity.serial, activity.direction, cast, resources, preview)), None, None, None),
                PreparedSkill::Glacial(cast, resources, preview) => (None, None, None, Some((activity.serial, activity.direction, cast, resources, preview)), None, None),
                PreparedSkill::Projectile(cast, resources, preview) => (None, None, None, None, Some((activity.serial, cast, resources, preview)), None),
                PreparedSkill::FrostNova(cast, resources, _, preview) => (None, None, None, None, None, Some((activity.serial, cast, resources, preview))),
                PreparedSkill::Curse(mode, _, preview) => {
                    curse = Some((mode, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Diablo(cast) => {
                    diablo = Some((activity.serial, activity.direction, cast));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Inferno(source, preview) => {
                    inferno = Some((activity.serial, source, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Reuse(cast, resources, preview) => {
                    reuse = Some((activity.serial, cast, resources, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Andariel(cast, resources, preview) => {
                    andariel = Some((activity.serial, cast, resources, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::DurielFreeze(cast,preview) => {
                    freeze = Some((activity.direction, cast,preview));
                    (None,None,None,None,None,None)
                }
                PreparedSkill::DurielJab(cast, play) => {
                    jab = Some((activity.serial, cast, play));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Duriel(cast, preview) => {
                    duriel = Some((activity.serial, cast, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Mephisto(cast, resources, preview) => {
                    mephisto = Some((activity.serial, cast, resources, preview));
                    (None, None, None, None, None, None)
                }
                PreparedSkill::Run(_) => (None, None, None, None, None, None),
            }
        } else { (None, None, None, None, None, None) };
        let particle_mount = skull.is_some() || shaman.is_some() || glacial.is_some() || frost_nova.is_some() || curse.is_some() || diablo.is_some() || andariel.is_some() || mephisto.is_some() || duriel.is_some() || freeze.is_some() || inferno.is_some() || reuse.is_some();
        // Bind the other choices against the entry's actual donor on first presentation. Only the
        // selected items are recorded below. Each subsequent pick reuses its existing GPU buffers.
        if let Some(resident) = l.resident.as_mut().filter(|r| r.prepared_device.as_ref() != Some(device)) {
            let mut ready = true;
            let items = resident.items.values_mut().filter_map(|entry| entry.item.as_mut().ok()?.as_mut())
                .chain(resident.shields.values_mut());
            for item in items {
                let worlds: Vec<_> = (0..item.model_count).map(|m| (m, world)).collect();
                match item.models.stage_terrain_with_directional_count(device, queue, pipeline, ring, &bank, windows, terrain, &worlds, directional_count) {
                    Ok(()) => ready &= item.models.drawn_last_frame == item.model_count,
                    Err(error) => eprintln!("906 Bestiary equipment GPU preparation: {error:?}"),
                }
            }
            if ready { resident.prepared_device = Some(device.clone()); }
        }
        // Weapon, Block shield, then the attachments of explicitly chosen parts.
        let mut item_worlds = vec![None; 2 + l.extras.len()];
        let mut weapon_skip = None;
        let staged = [l.weapon.as_mut(), l.shield.as_mut().map(|(_, w)| w)].into_iter()
            .chain(l.extras.iter_mut().map(|(_, _, w)| Some(w)));
        for (index, item) in staged.enumerate() {
            if let Some(item) = item && let Some(socket) = pose.world.get(item.socket) {
                let item_world = d2r_animation::multiply(&d2r_animation::multiply(&item.local, socket), &world);
                let worlds: Vec<_> = (0..item.model_count).map(|m| (m, item_world)).collect();
                item.models.stage_terrain_with_directional_count(device, queue, pipeline, ring, &bank, windows, terrain, &worlds, directional_count)
                    .map_err(|error| format!("equipment: {error:?}"))?;
                if item.models.drawn_last_frame > 0 {
                    if let Some(bow) = item.animation.as_mut() && let Some((bow_clip, at)) = bow.sample(clip, t) {
                        let key = (bow_clip, at.to_bits());
                        if bow.drawn.as_ref() != Some(&key) {
                            let rows = bow.rig.rows(&key.0, at)?;
                            let meshes: Vec<_> = rows.iter().map(|(name, raw)| (name.as_str(), raw.as_slice())).collect();
                            let count = item.models.write_model_vertices(queue, &bow.rig.model, &meshes).map_err(e)?;
                            if count > 0 && (native_drag_trace() || bow.drawn.as_ref().is_none_or(|last| last.0 != key.0)) {
                                println!("906 bestiary bow {} frame={} body={clip} item={} at={at:.5} meshes={count} world={:?}",
                                    view.subject.label(), self.frame, key.0, &item_world[12..15]);
                            }
                            bow.drawn = Some(key);
                        }
                    }
                    item_worlds[index] = Some(item_world);
                } else {
                    weapon_skip = Some(format!("equipment {}: no instance staged (ring full {}, no donor {})", view.subject.label(), item.models.skipped_ring_full, item.models.skipped_no_donor));
                }
            }
        }
        if let Some((code, _)) = &l.shield && item_worlds[1].is_none() {
            return Err(format!("offhand shield {code} could not be drawn"));
        }
        let items: Vec<Option<&Weapon>> = [l.weapon.as_ref(), l.shield.as_ref().map(|(_, w)| w)].into_iter()
            .chain(l.extras.iter().map(|(_, _, w)| Some(w))).collect();
        let tg = self.targets.as_mut().ok_or("targets")?;
        let authored_effects = l.effects.as_ref().filter(|_| self.proof.appearance.effects());
        let effects_active = (particle_mount || succubus.is_some() || authored_effects.is_some() || timed.is_some()) && !self.proof.bare;
        let ground_donor = if effects_active || stone_correction.is_some() && self.stone.gpu.is_some() {
            let distance = |bounds: [f32; 4]| (focus[0] - (bounds[0] + bounds[2]) * 0.5).hypot(focus[2] - (bounds[1] + bounds[3]) * 0.5);
            Some(terrain.get_key_value(&g.donor).or_else(|| terrain.iter().min_by(|(_, a), (_, b)| {
                distance(a.bounds).total_cmp(&distance(b.bounds))
            })).ok_or("no terrain lighting donor for Chaos stone")?)
        } else { None };
        let lighting = if effects_active && let Some((key, donor)) = ground_donor {
            let (images, bytes, grid) = match cinema {
                Some(scene) => scene.effect_environment(&frame)?,
                None => (
                    donor.lit_images().map_err(e)?,
                    env.bank(donor.original_bank(), &frame).map_err(e)?,
                    d2r_render::map_lights::pack(&lights.points, lights.unit.as_ref(), &frame.view).map_err(e)?,
                ),
            };
            Some((key.clone(), images, bytes, grid))
        } else { None };
        use skills::skull::fx::{PreviewFrame, PreviewLighting, SkullPreview};
        let preview_frame = PreviewFrame { device, queue, authored: &frame, hdr: &tg._hdr[0], ground_aim,
            hdr_view: &tg.hdr_v[0], depth: &tg.depth_v, lighting: lighting.as_ref().map(|(donor, images, bank, lights)| {
                PreviewLighting { donor, images, bank, lights }
            }), target };
        let mut ambient = if let Some(source) = authored_effects.filter(|_| !self.proof.bare) {
            if g.effects.as_ref().is_none_or(|fx| fx.extent != [w, h]) {
                g.effects = Some(fx::EffectsGpu::new(&self.root, source, &preview_frame)?);
            }
            let fx = g.effects.as_mut().ok_or("actor effects")?;
            let helm_world = source.helm_world(&l.extras, &item_worlds);
            let stats = fx.stage(source, view.serial, elapsed, &pose, &world, &preview_frame, self.proof.legacy_wraith_variant, helm_world)?;
            if native_drag_trace() && self.frame % 36 == 0 && source.color_variant.is_some() {
                let selector = if self.proof.legacy_wraith_variant { None } else { source.color_variant };
                println!("906 Bestiary wraith appearance frame={} id={} selector={selector:?} compact_bloom={}",
                    self.frame, view.trace_id(), cinema.is_none() && self.proof.wraith_bloom(Some(source)));
            }
            if native_drag_trace() && self.frame % 36 == 0 {
                println!("906 bestiary ambient frame={} entry={} slots={} weighted={} additive={} refused={} lights={}",
                    self.frame, view.trace_id(), stats.slots_live, stats.weighted_draws, stats.additive_draws, stats.refused_draws, fx.points().len());
            }
            Some(stats)
        } else {
            if let Some(fx) = &mut g.effects { fx.retire_helm(); }
            None
        };
        let mut timed_stats = timed.and_then(|request| {
            let mut stage = || -> Result<_, String> {
                if g.timed_effects.as_ref().is_none_or(|(effects, gpu)| {
                    !Arc::ptr_eq(effects, request.effects) || gpu.extent != [w, h]
                }) {
                    let gpu = fx::EffectsGpu::new(&self.root, request.effects, &preview_frame)?;
                    g.timed_effects = Some((request.effects.clone(), gpu));
                }
                let (_, gpu) = g.timed_effects.as_mut().ok_or("timeline particle bank unavailable")?;
                gpu.stage_cycle(request.effects, view.serial, request.cycle, request.time, &pose, &world,
                    &preview_frame, view.material_variant.map(|v| i32::from(v.selector)), request.context)
            };
            match stage() {
                Ok(stats) => Some(stats),
                Err(reason) => {
                    timed_fx::report(view.trace_id(), request.context, clip, None, &reason);
                    None
                }
            }
        });
        if timed.is_none() { g.timed_effects = None; }
        if let (Some(request), Some((_, gpu)), Some(light)) = (timed, &mut g.timed_effects, &preview_frame.lighting)
            && request.detonate && timed_stats.is_some() && !gpu.points().is_empty()
        {
            let grid = if let Some(scene) = cinema {
                scene.timed_effect_lights(queue, &frame, gpu.points())
            } else {
                let points: Vec<_> = lights.points.iter().chain(gpu.points()).cloned().collect();
                d2r_render::map_lights::pack(&points, lights.unit.as_ref(), &frame.view).map_err(e)
            };
            if let Err(reason) = grid.and_then(|grid| gpu.update_lighting(queue, light.bank, &grid)) {
                timed_fx::report(view.trace_id(), request.context, clip, None, &reason);
            }
        }
        let static_points = g.effects.as_ref().filter(|_| ambient.is_some()).map_or(&[][..], |fx| fx.points());
        let timeline_points = g.timed_effects.as_ref().filter(|_| timed_stats.is_some()).map_or(&[][..], |(_, fx)| fx.points());
        let combined_points;
        let ambient_points = if static_points.is_empty() { timeline_points } else if timeline_points.is_empty() { static_points } else {
            combined_points = static_points.iter().chain(timeline_points).cloned().collect::<Vec<_>>();
            &combined_points
        };
        if cinema.is_none() && !ambient_points.is_empty() {
            g.light.with_cast_points(queue, &view_m, ambient_points)?;
        }
        let mut contact = |time: Option<f64>| {
            if let (Some(at), Some(duration)) = (time, hit_duration) {
                reaction.contact(at, duration);
            }
        };
        let mut andariel_draw = if let Some((serial, cast, resources, preview)) = andariel.as_mut() {
            Some(preview.as_mut().ok_or("Andariel preview absent")?.stage(cast, resources, &l.set, &world, elapsed, &preview_frame,
                |cue| contact(skull_audio(*serial, cue)))?)
        } else { None };
        if let (Some((serial, cast, playback)), Some(target)) = (jab, target) {
            playback.advance(cast, serial, elapsed, caster_feet, target, |at, sounds| {
                contact(Some(at));
                for name in sounds { skill_one_shot(serial, name, target.position_hd); }
                if native_drag_trace() { println!("906 Duriel Jab contact at={at:.6}"); }
            })?;
        }
        let mut freeze_draw = if let Some((direction,cast,preview))=freeze.as_mut() {
            let yaw=receiver_placement.map_or(0., |p| p.heading_yaw());
            Some(preview.as_mut().ok_or("Holy Freeze preview absent")?.stage(cast,elapsed,caster_feet,[direction[0],0.,direction[1]],yaw,&preview_frame)?)
        } else {None};
        let mut duriel_draw = if let Some((serial, cast, preview)) = duriel.as_mut() {
            let yaw = receiver_placement.map_or(0., |p| p.heading_yaw());
            Some(preview.as_mut().ok_or("Duriel preview absent")?.stage(cast, elapsed, if charge_route.is_some() { caster_feet } else { focus }, charge_route, yaw, &preview_frame,
                |t| contact(Some(t)), |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        let mut mephisto_draw = if let Some((serial, cast, resources, preview)) = mephisto.as_mut() {
            Some(preview.as_mut().ok_or("Mephisto preview absent")?.stage(cast, resources, &pose.skin, &world, elapsed, &preview_frame,
                |cue| contact(skull_audio(*serial, cue)), |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        let mut inferno_draw = if let Some((serial, source, preview)) = inferno.as_mut() {
            let preview = preview.as_mut().ok_or("Inferno preview state")?;
            Some(preview.stage(&source.cast, &source.resources, elapsed, &world, &preview_frame,
                |cue| inferno_audio(*serial, cue))?)
        } else { None };
        let mut diablo_draw = if let Some((serial, heading, skill)) = diablo.as_mut() {
            let preview = skill.preview.as_mut().ok_or("Diablo preview state")?;
            let stats = preview.stage(&skill.cast, &skill.resources, &l.set, &pose.skin, &world, *heading,
                &cast_target, elapsed, &preview_frame, |at, cue| contact(diablo_audio(*serial, cue).then_some(at)))?;
            skill.prisons.stage_preview(device, queue, pipeline, &auxiliary_bank, windows, terrain,
                preview.prisons(), preview.prison_age(elapsed), auxiliary_count);
            Some(stats)
        } else { None };
        // Stage the wrist before selecting this frame's actor lights.
        let mut reuse_draw = if let Some((serial, cast, resources, preview)) = reuse.as_mut() {
            Some(preview.as_mut().ok_or("reused skill preview state")?.stage(cast, resources, &world, &pose.world, elapsed,
                &preview_frame, |cue| contact(skull_audio(*serial, cue)), |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        // The reused flight's missile model (fire_arrow's arrow), staged as the arrow preview's.
        let reuse_models = if let Some((_, _, resources, preview)) = reuse.as_mut()
            && let (Some(models), Some(model)) = (resources.models.as_mut(), preview.as_ref().and_then(|p| p.model_world()))
        {
            models.stage_terrain_with_directional_count(device, queue, pipeline, ring, &auxiliary_bank, windows, terrain, &[model], auxiliary_count).map_err(e)?;
            true
        } else { false };
        let effect_lights = diablo.as_ref().and_then(|(_, _, skill)| skill.preview.as_ref().map(|p|p.world_lights()))
            .or_else(|| freeze.as_ref().and_then(|(_,_,p)|p.as_ref().map(|p|p.world_lights())))
            .or_else(|| mephisto.as_ref().and_then(|(_,_,_,p)|p.as_ref().map(|p|p.world_lights())))
            .or_else(|| andariel.as_ref().and_then(|(_,_,_,p)|p.as_ref().map(|p|p.world_lights())))
            .or_else(|| reuse.as_ref().and_then(|(_,_,_,p)|p.as_ref().map(|p|p.world_lights()))).unwrap_or_default();
        if let Some(scene) = cinema {
            let points = if effect_lights.is_empty() { ambient_points } else { effect_lights };
            if let Some(grid) = &g.spot_lights {
                scene.actor_shadow_lights(receiver_kind, queue, &grid.buffers, &frame, g.light.head.clone(), points)?;
            }
            scene.actor_lights(receiver_kind, queue, &g.light.buffers, &frame, g.light.head.clone(), points)?;
            if let Some((receiver, _)) = receiver.as_ref() {
                receiver.stage_cinematic_lights(queue, scene, &frame, effect_lights)?;
            }
        } else if !effect_lights.is_empty() {
            g.light.with_cast_points(queue, &view_m, effect_lights)?;
            if let Some((receiver, _)) = receiver.as_mut() {
                receiver.stage_cast_lights(queue, &view_m, effect_lights)?;
            }
        }
        let mut skull_draw = if let Some((serial, direction, preview, cast, resources)) = skull.as_mut() {
            let variant = self.proof.skull_variant;
            if preview.as_ref().is_none_or(|p| !p.matches(*serial, [w, h], variant)) {
                let at = [focus[0], focus[2]];
                let aim = std::array::from_fn(|i| at[i] + direction[i] * skills::DEFAULT_TARGET_HD);
                if let Some(existing) = preview.as_mut().filter(|p| p.has_extent([w, h])) {
                    existing.reselect(cast, *serial, variant, at, aim)?;
                } else {
                    **preview = Some(SkullPreview::new(&self.root, resources, cast, *serial, variant, at, aim, &preview_frame)?);
                }
            }
            let draw = preview.as_mut().ok_or("skull preview state")?.stage(resources, cast, &l.set, &world,
                &pose.world, elapsed, &preview_frame, |cue| contact(skull_audio(*serial, cue)))?;
            if let Some(core) = draw.core {
                resources.models.stage_terrain_with_directional_count(device, queue, pipeline, ring, &auxiliary_bank, windows, terrain, &[core], auxiliary_count).map_err(e)?;
            }
            Some(draw)
        } else { None };
        let arrow_models = if let Some((serial, direction, cast, preview)) = arrow {
            if preview.as_ref().is_none_or(|p| p.serial() != serial) {
                let center = [focus[0], focus[2]];
                let aim = std::array::from_fn(|i| center[i] + direction[i] * skills::DEFAULT_TARGET_HD);
                *preview = Some(skills::arrow::ArrowPreview::new(cast, serial, center, aim)?);
            }
            let model = preview.as_mut().ok_or("Quick Strike preview state")?
                .stage(cast, &l.set, &world, target, elapsed, |cue| contact(skull_audio(serial, cue)))?;
            if let Some(model) = model {
                cast.models.stage_terrain_with_directional_count(device, queue, pipeline, ring, &auxiliary_bank, windows, terrain, &[model], auxiliary_count).map_err(e)?;
                Some(&cast.models)
            } else { None }
        } else { None };
        let mut shaman_draw = if let Some((serial, direction, cast, resources, preview)) = shaman.as_mut() {
            if preview.as_ref().is_none_or(|p| !p.matches(*serial, [w, h])) {
                let center = [focus[0], focus[2]];
                let target = std::array::from_fn(|i| center[i] + direction[i] * cast.target_hd);
                **preview = Some(skills::shaman::fx::ShamanPreview::new(
                    &self.root, cast, resources, *serial, center, target, &preview_frame)?);
            }
            Some(preview.as_mut().ok_or("Shaman preview state")?.stage(cast, resources, &world,
                &pose.world, *direction, elapsed, &preview_frame, |cue| contact(skull_audio(*serial, cue)))?)
        } else { None };
        let mut glacial_draw = if let Some((serial, direction, cast, resources, preview)) = glacial.as_mut() {
            Some(preview.as_mut().ok_or("Glacial Spike preview state")?.stage(cast, resources, &world,
                &pose.world, *direction, elapsed, &preview_frame,
                |cue| contact(skull_audio(*serial, cue)), |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        let mut succubus_draw = if let Some((serial, cast, resources, preview)) = succubus.as_mut() {
            Some(preview.as_mut().ok_or("projectile preview state")?.stage(cast, resources, &l.set, &world, elapsed,
                &preview_frame, |cue| contact(skull_audio(*serial, cue)),
                |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        let mut frost_nova_draw = if let Some((serial, cast, resources, preview)) = frost_nova.as_mut() {
            // The actor's local forward is +Z. The model already includes its resting yaw.
            let heading = [world[8], world[10]];
            Some(preview.as_mut().ok_or("Frost Nova preview state")?.stage(cast, resources, &world,
                &pose.world, heading, elapsed, &preview_frame,
                |name, at| skill_one_shot(*serial, name, at))?)
        } else { None };
        let mut curse_draw = if let Some((mode, preview)) = curse.as_mut() {
            let target = skills::curse::CurseTarget {
                position_hd: cast_target.position_hd, head_shift_hd, yaw: receiver_placement.map_or(0., |p| p.heading_yaw()),
                alive: cast_target.alive, hostile: cast_target.hostile, can_be_attacked: cast_target.attackable,
                valid_target: target.is_some(), targetable: target.is_some(),
            };
            let preview = preview.as_mut().ok_or("curse preview state")?;
            let bones = &pose.world;
            Some(match mode {
                CurseMode::Named(cast, resources) => preview.stage(cast, resources, &world, bones, &pose.skin, target, (elapsed, scene_origin),
                    &preview_frame, skill_one_shot)?,
                CurseMode::Variants(group, _) => preview.stage_group(group, &world, bones, target, (elapsed, scene_origin),
                    &preview_frame, skill_one_shot)?,
            })
        } else { None };
        ring.flush(queue);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bestiary view") });
        let mut hair_note = None;
        let stage_ao = cinema.is_some_and(|scene| scene.act == 2);
        g.hair_drawn = false;
        g.layered_transmission = None;
        if let Some(programs) = l.hair_programs.as_mut().filter(|_| !self.proof.bare) {
            let bound = g.hair.get_or_insert_with(|| {
                let [hdr, normal] = d2r_render::formats::opaque_formats();
                let formats = [hdr, normal, scene_depth_format()];
                if programs.pipelines.as_ref().is_none_or(|p| p.device != *device || p.formats != formats) {
                    let shared = HairShared::new(casting.0, &self.root, &programs.hair, &l.set.hair, &l.set.reflectance).map_err(e)?;
                    programs.pipelines = Some(ActorHairPipelines { device: device.clone(), formats, shared: Arc::new(shared) });
                }
                let pipelines = programs.pipelines.as_ref().ok_or("missing actor hair pipelines")?;
                let gpu = HairGpu::bind_shared(casting.0, &programs.hair, &pipelines.shared, &l.set.hair,
                    &g.views, &g.light.buffers, fb).map_err(e)?;
                Ok(Hair { gpu })
            });
            match bound {
                Ok(hair) => {
                    if !stage_ao && tg.hair_ao.as_ref().is_none_or(|(quality, _)| *quality != programs.quality) {
                        // The original runs the stage ASSAO only on the Act II stage; here the hair
                        // needs only its t42 factor, so this instance must not multiply the stage HDR (its apply
                        // darkened the far Act I sky in zoom-dependent R16_FLOAT depth terraces).
                        match MapAssao::new_factor_only(device, queue, &self.root, programs.quality,
                            programs.ao.clone(), &tg._hdr[0], &tg.hdr_v[1], &tg.depth_v) {
                            Ok(ao) => tg.hair_ao = Some((programs.quality, ao)),
                            Err(error) => hair_note = Some(format!("hair AO bind withheld ({error})")),
                        }
                    }
                    hair.gpu.select_preview_material_sets(&l.set.hair, &clip, t, native_drag_trace());
                    if let Some(resident) = &l.resident {
                        hair.gpu.hide_meshes(&l.set.hair, &resident.hidden.hair);
                    }
                    let staged = if l.appearance.is_some() {
                        hair.gpu.stage_variant(queue, fb, g.actor.source_bank(), &pose.skin)
                    } else {
                        hair.gpu.stage(queue, fb, g.actor.source_bank(), &pose.skin)
                    };
                    let staged = staged.and_then(|()| {
                        if g.ghost.is_some() && !self.proof.no_hair {
                            let shaders = l.set.shaders.as_ref().ok_or_else(|| d2r_render::Error::Invalid("Ghostly hair source programs".into()))?;
                            hair.gpu.prepare_ghostly(casting.0, &self.root, shaders, &l.set.hair)?;
                        }
                        Ok(())
                    });
                    if let Err(why) = staged {
                        hair_note = Some(format!("hair matrices withheld ({why})"));
                    }
                }
                Err(why) => hair_note = Some(format!("hair bind withheld ({why})")),
            }
        }
        let mut shadow_result = None;
        if let Some(clip) = shadow.map(|s| s.caster_clip)
            .or_else(|| stone_light.as_ref().map(|s| s.slice0.clip)).or_else(|| chaos_shadow.as_ref().map(|s| s.clip)) {
            let item_casters = items.iter().map(|item| item.filter(|w| !w.caster_rules.is_empty())).zip(item_worlds.iter().copied())
                .map(|(item, world)| item.zip(world).map(|(w, world)| (&w.models, &w.caster_rules, world)));
            if l.caster_programs.is_some() || item_casters.clone().any(|item| item.is_some()) || receiver.is_some() {
                let depth = stone_light.as_ref().and_then(|_| self.stone.gpu.as_ref()).map(|gpu| gpu.shadow_depth());
                let shared_caster = self.caster_shared.as_ref().filter(|(policy, _)| *policy == casting.2).map(|(_, shared)| shared.as_ref());
                let caster = g.caster.get_or_insert_with(|| KeyCaster::new_shared(casting, &self.root, &l.set, l.caster_programs.as_ref(), shared_caster, &g.views, depth));
                shadow_result = Some(match caster {
                    Ok(c) => hide_casters(c, l.resident.as_ref()).draw_layers(casting, queue, &mut enc, &clip, &pose.skin, &source_fb, item_casters.flatten(), depth, false, actor_layers)
                        .map(|(body, items)| {
                            let extra = receiver.as_mut().map_or(Ok((0, 0)), |(receiver, _)| {
                                receiver.shadow(casting, &self.root, queue, &mut enc, &clip, depth.unwrap_or(&c.depth))
                            });
                            match extra {
                                Ok((a, b)) => (body + a, items + b),
                                Err(error) => {
                                    eprintln!("906 Bestiary Skeleton caster withheld: {error}");
                                    (body, items)
                                }
                            }
                        }),
                    Err(e) => Err(e.clone()),
                });
            }
            if !shadow_result.as_ref().is_some_and(|r| matches!(r, Ok((a, b)) if *a + *b > 0)) {
                if let Some(stage) = stage.as_mut() {
                    stage.shadow = None;
                }
            }
        }
        let stone_shadowed = stone_light.is_some() && shadow_result.as_ref().is_some_and(|r| matches!(r, Ok((a, b)) if *a + *b > 0));
        let stone_draw = if let Some(stone) = self.stone.gpu.as_mut().filter(|_| stone_correction.is_some())
            && let Some((key, donor)) = ground_donor {
            Some(stone.stage(device, queue, env, (key, donor), &frame, focus, self.stone.motion.travel, self.frame,
                stone_light.as_ref().filter(|_| stone_shadowed), settings.map_brightness_pct, settings.map_reflections_pct, ambient_points, &projections)?)
        } else { None };
        // slice 6b: the stage depth seeds the unit's depth (the platform edge hides the unit)
        let texture = stage.and_then(|sd| if sd.level == usize::MAX {
            self.orbit.as_ref()?.shown.as_ref().map(|(_, texture)| texture)
        } else {
            self.stage.gpu().filter(|g| g.level == sd.level)
        });
        let seeded = match (*stage, texture, self.composite.as_ref()) {
            (Some(sd), Some(lg), Some(comp)) if lg.level == sd.level => {
                queue.write_buffer(&comp.seed_params, 0, &stage_params(&[0.; 4], [0.; 4], sd, (w, h)));
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bestiary stage seed"),
                    layout: &comp.seed_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 2, resource: comp.seed_params.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&lg.depth_v) },
                    ],
                });
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bestiary stage seed"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &tg.depth_v, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(HOST_DEPTH.clear()), store: wgpu::StoreOp::Store }), stencil_ops: None }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&comp.seed_pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
                true
            }
            _ => false,
        };
        let chaos_started = live_chaos.then(Instant::now);
        let chaos = if live_chaos { self.chaos.ready() } else { None };
        let mut chaos = chaos;
        let chaos_under = if let Some(scene) = chaos.as_mut() {
            let receiver = chaos_shadow.as_ref().filter(|_| shadow_result.as_ref().is_some_and(|r| matches!(r, Ok((a, b)) if *a + *b > 0)))
                .zip(g.caster.as_ref().and_then(|c| c.as_ref().ok()).map(|c| &c.depth));
            // Ambient actor effects and cast effects belong to different preview activities.
            let points = if effect_lights.is_empty() { ambient_points } else { effect_lights };
            scene.prepare(device, queue, frame.clone(), self.frame, settings, receiver.is_some(), points)?;
            scene.opaque(&mut enc, &tg.hdr_v, &tg.depth_v);
            if let Some((light, key_depth)) = receiver {
                scene.resolve_shadow(device, queue, &mut enc, &tg.hdr_v, &tg.depth_v, key_depth, &frame, light);
            }
            true
        } else { false };
        let mut ground_draws = cinematic::ground_decals::GroundDraws::default();
        let timeline_exclusions = hidden_groups.len();
        let cinematic_depth = cinema.map(|scene| scene.prepass(&mut enc, &tg.depth_v)).transpose()?.unwrap_or(false);
        {
            let mut pass = tg.opaque(&mut enc, chaos_under, seeded || chaos_under || cinematic_depth);
            if let Some(scene) = cinema { ground_draws = scene.record_with_ground_counts(&mut pass)?; }
            if let Some(stone) = self.stone.gpu.as_ref() && let Some(draw) = stone_draw {
                ground_draws = stone.record_with_ground_counts(&mut pass, draw, stone_shadowed);
                self.stone_drawn = self.cinematic_viewport.is_some_and(|v| v.backdrop == d2r_ui::bestiary::CinematicBackdrop::Stone);
            }
            if skull_draw.as_ref().is_some_and(|draw| draw.core.is_some()) && let Some((_, _, _, _, resources)) = skull.as_ref() {
                resources.models.record(&mut pass);
            }
            if let Some(models) = arrow_models {
                models.record(&mut pass);
            }
            if reuse_models && let Some((_, _, resources, _)) = reuse.as_ref() && let Some(models) = resources.models.as_ref() {
                models.record(&mut pass);
            }
            if !self.proof.bare {
                if let Some(ghost) = &g.ghost { hidden_groups.extend_from_slice(&ghost.covers); }
                if let Some(zombie) = &g.zombie {
                    hidden_groups.extend_from_slice(&zombie.covers);
                }
                if let (Some(appearance), Some(unmasked)) = (appearance, &g.unmasked_actor) {
                    if hidden_groups.is_empty() {
                        g.actor.record_except(&mut pass, off, &appearance.unmasked_groups);
                        unmasked.record_except(&mut pass, off, &appearance.masked_groups);
                    } else {
                        let mut masked = appearance.unmasked_groups.clone();
                        masked.extend(&hidden_groups);
                        let mut plain = appearance.masked_groups.clone();
                        plain.extend(&hidden_groups);
                        g.actor.record_except(&mut pass, off, &masked);
                        unmasked.record_except(&mut pass, off, &plain);
                    }
                } else {
                    g.actor.record_except(&mut pass, off, &hidden_groups);
                }
                if let Some(zombie) = g.zombie.as_ref().filter(|_| !body_hidden) { zombie.record(&mut pass); }
                for (item, _) in items.iter().copied().zip(item_worlds.iter().copied()).filter_map(|(item, world)| item.zip(world)) {
                    item.models.record(&mut pass);
                }
                if let Some(Ok(hair)) = g.hair.as_ref().filter(|_| g.ghost.is_none() && hair_note.is_none() && !self.proof.no_hair) {
                    hair.gpu.record(&mut pass);
                }
                if let Some((receiver, _)) = receiver.as_ref() {
                    receiver.record(&mut pass);
                }
                if let Some((_, _, skill)) = diablo.as_ref() {
                    skill.prisons.record(&mut pass);
                }
            }
        }
        if cinematic::ground_decals::trace() {
            // The colour pass returns its count after encoding the ground draw.
            let stage = cinema.map(|scene| &scene.decal_stage)
                .or_else(|| self.stone.gpu.as_ref().filter(|_| stone_draw.is_some()).and_then(|s| s.decal_stage()));
            let mode = format!("{}/{}", if cinema.is_some() { "cinematic" } else if stone_draw.is_some() { "stone" } else { "compact" }, view.mode());
            println!("906 Bestiary terrain decal receiver {}", serde_json::json!({
                "ui_frame":self.ui_frames, "actor":view.trace_id(), "mode":mode, "serial":view.serial,
                "cycle":fallen_clock.map(|((_,cycle),_)|cycle), "time":fallen_clock.map_or(f64::from(t),|(_,seconds)|seconds),
                "events":stage.map_or(&[][..], |s| s.events.as_slice()), "packed_records":stage.map_or(0, |s| s.packed_records),
                "bank_bit16":stage.is_some_and(|s|s.bank_bit16), "terrain_draws_encoded":ground_draws.terrain, "receiver_draws_encoded":ground_draws.with_decals,
                "unshadowed_standard_receiver":ground_draws.unshadowed_receiver,
                "receiver_error":stage.and_then(|s|s.error.as_deref())}));
        }
        if let Some(scene) = self.cinematic.live.as_deref_mut() {
            scene.foreground(device, queue, &mut enc, &tg._hdr[0], &tg.hdr_v[0], &tg.hdr_v[1], &tg.depth_v, |encoder, linear| {
                if let Some(ghost) = &g.ghost {
                    let hair = g.hair.as_ref().and_then(|h| h.as_ref().ok()).filter(|_| hair_note.is_none() && !self.proof.no_hair);
                    ghost.dither(hair.map(|h| &h.gpu), queue, encoder, linear, &tg.depth_v, &hidden_groups[..timeline_exclusions]);
                }
            })?;
        }
        if let Some(scene) = chaos {
            let draws = scene.lava(device, queue, &mut enc, &tg.hdr_v, &tg.depth_v, [w, h], proj[14])?;
            if native_drag_trace() && self.frame % 8 == 0 {
                println!("906 bestiary live Chaos frame={} serial={} extent={w}x{h} lava={draws} seconds={:.4} encode_ms={:.3} map_brightness={} reflections={} effect_lights={}",
                    self.frame, view.serial, scene.elapsed(), chaos_started.map_or(0., |start| start.elapsed().as_secs_f64() * 1000.),
                    settings.map_brightness_pct, settings.map_reflections_pct, effect_lights.len() + ambient_points.len());
            }
        }
        let ghost_exclusions = &hidden_groups[..timeline_exclusions];
        let hair_ao = if !stage_ao && hair_note.is_none() && !self.proof.bare {
            g.hair.as_ref().and_then(|h| h.as_ref().ok()).and_then(|h| {
                let (_, ao) = tg.hair_ao.as_mut()?;
                Some(ao.encode_with_linear_depth(queue, &mut enc, &proj, |encoder, linear| {
                    if let Some(ghost) = &g.ghost { ghost.dither((!self.proof.no_hair).then_some(&h.gpu), queue, encoder, linear, &tg.depth_v, ghost_exclusions); }
                }))
            })
        } else { None };
        if let Some(ghost) = &g.ghost {
            let mut ghost_hair = None;
            if let Some(hair) = g.hair.as_mut().and_then(|h| h.as_mut().ok()).filter(|_| !self.proof.no_hair && hair_note.is_none()) {
                let ao = if stage_ao { self.cinematic.live.as_deref().and_then(|scene| scene.ambient_occlusion_mask()) }
                    else { tg.hair_ao.as_ref().and_then(|(_, ao)| ao.ao_view()) };
                if let Some(ao) = ao {
                    hair.gpu.bind_ghost_ao(device, ao).map_err(e)?;
                    ghost_hair = Some(&hair.gpu);
                } else {
                    hair_note = Some("Ghostly StandardHair needs the source AO factor texture".into());
                }
            }
            ghost.encode(ghost_hair, &mut enc, &tg._depth, &tg._hdr[0], &tg.hdr_v[0], ghost_exclusions).map_err(e)?;
        }
        if let Some(Ok(hair)) = g.hair.as_mut().filter(|_| g.ghost.is_none() && hair_note.is_none() && !self.proof.bare) {
            let ao_view = if stage_ao {
                Ok(self.cinematic.live.as_deref().and_then(|scene| scene.ambient_occlusion_mask()))
            } else if let Some(result) = hair_ao {
                result.map(|()| tg.hair_ao.as_ref().and_then(|(_, ao)| ao.ao_view()))
            } else {
                Ok(None)
            };
            let drawn = ao_view.and_then(|ao_view| {
                if self.proof.no_hair {
                    Ok(0)
                } else {
                    hair.gpu.encode_weighted(device, queue, &mut enc, &tg._hdr[0], &tg.hdr_v[0], &tg.depth_v, ao_view)
                }
            });
            match drawn {
                Ok(draws) if draws > 0 => {
                    g.hair_drawn = true;
                    hair_note = Some(format!("original hair weighted pass, {draws} draws"));
                }
                Ok(_) => {}
                Err(why) => hair_note = Some(format!("hair weighted pass withheld ({why})")),
            }
        }
        let timed_composite = if let (Some(request), Some((_, fx)), Some(stats)) =
            (timed, &g.timed_effects, &mut timed_stats)
        {
            if native_drag_trace() {
                fx.trace_liquid(request.effects, view.trace_id(), request.context, self.ui_frames, t);
            }
            match self.liquid_receiver.encode(&self.root, &mut enc, &preview_frame, fx, request.effects,
                stats, self.ui_frames, native_drag_trace()) {
                Ok(transmission) => {
                    let draws = stats.weighted_draws + stats.additive_draws;
                    if native_drag_trace() {
                        let references = request.effects.names().collect::<std::collections::BTreeSet<_>>()
                            .into_iter().collect::<Vec<_>>().join(",");
                        println!("906 Bestiary timeline draw frame={} ui_frame={} actor={} mode={} serial={} cycle={} pose={t:.6} elapsed={:.6} slots={} weighted={} additive={} refused={} lights={} references={references}",
                            self.frame, self.ui_frames, view.trace_id(), request.context, view.serial, request.cycle,
                            request.time, stats.slots_live, stats.weighted_draws, stats.additive_draws, stats.refused_draws, fx.points().len());
                    }
                    if native_drag_trace() && request.effects.names().any(|p| p == timed_fx::FINGER_ATTACK) {
                        println!("906 Bestiary connected draw frame={} ui_frame={} actor={} mode={} serial={} cycle={} pose={t:.6} slots={} weighted={} additive={} refused={} lights={}",
                            self.frame, self.ui_frames, view.trace_id(), request.context, view.serial, request.cycle,
                            stats.slots_live, stats.weighted_draws, stats.additive_draws, stats.refused_draws, fx.points().len());
                    }
                    if request.detonate && native_drag_trace() && self.frame % 4 == 0 {
                        let layer = l.layer_visibility.as_ref().map_or(0, |visibility| visibility.mask(clip, t));
                        println!("906 Bestiary Detonate frame={} ui_frame={} actor={} mode={} serial={} elapsed={:.6} pose={t:.6} layers={layer:#x} slots={} weighted={} additive={} refused={} lights={}",
                            self.frame, self.ui_frames, view.trace_id(), request.context, view.serial, request.time, stats.slots_live,
                            stats.weighted_draws, stats.additive_draws, stats.refused_draws, fx.points().len());
                    }
                    (stage.is_some() && draws > 0).then_some(EffectComposite { transmission })
                }
                Err(reason) => {
                    timed_fx::report(view.trace_id(), request.context, clip, None, &reason);
                    None
                }
            }
        } else { None };
        // A reused monster missile skill (the Hydra heads' HydraMissile) over the actor's authored
        // ambient effects: both instances draw as one particle frame (one weighted accumulation and
        // resolve, particle_gpu joint) and the composite takes its single reveal. A refusal encodes
        // nothing and falls through to the separate passes below, so neither effect is lost.
        let joint = if let Some(fx) = &g.effects && let Some(stats) = &mut ambient
            && let Some((_, cast, _, preview)) = reuse.as_ref() && let Some(skill_stats) = reuse_draw.as_ref()
        {
            let skill_draws = skill_stats.weighted_draws + skill_stats.additive_draws;
            match preview.as_ref().ok_or("reused skill preview state")?.encode_over(fx.particles(), &mut enc, &preview_frame, stats)? {
                skills::reuse::fx::Joint::Drawn(transmission) => {
                    let draws = stats.weighted_draws + stats.additive_draws + skill_draws;
                    if native_drag_trace() && self.frame % 8 == 0 {
                        println!("906 bestiary joint effects frame={} serial={} skill={} ambient+guest weighted={} ambient additive={} skill weighted={} skill additive={}",
                            self.frame, view.serial, cast.name, stats.weighted_draws, stats.additive_draws, skill_stats.weighted_draws, skill_stats.additive_draws);
                    }
                    Some((stage.is_some() && draws > 0).then_some(EffectComposite { transmission }))
                }
                skills::reuse::fx::Joint::Refused(reason) => {
                    if native_drag_trace() && self.frame % 8 == 0 {
                        println!("906 bestiary joint refused frame={} serial={} skill={}: {reason}; separate passes", self.frame, view.serial, cast.name);
                    }
                    None
                }
            }
        } else { None };
        let effects = if let Some(layer) = joint {
            layer
        } else {
            let ambient_layer = if let Some(fx) = &g.effects && let Some(stats) = &mut ambient {
                let transmission = fx.encode(&mut enc, &preview_frame, stats)?;
                let draws = stats.weighted_draws + stats.additive_draws;
                if draws > 0 && native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary original actor effects {} frame={} weighted={} additive={}", view.subject.label(), self.frame, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && draws > 0).then_some(EffectComposite { transmission })
            } else { None };
            // Encode any active dedicated skill pass independently of ambient actor effects so
            // monsters with persistent authored VFX still render their skill effects, and multiply
            // both transmissions in Compact compositing when two passes draw on the same frame.
            let skill_layer = if let Some((_, _, preview, _, _)) = skull.as_ref() && let Some(draw) = skull_draw.as_mut() {
                let preview = preview.as_ref().ok_or("skull preview state")?;
                preview.encode(&mut enc, &preview_frame, draw)?;
                let (weighted, additive) = (draw.particles.weighted_draws, draw.particles.additive_draws);
                if stage.is_some() && weighted + additive > 0 {
                    if native_drag_trace() && self.frame % 8 == 0 {
                        println!("906 bestiary Chaos effects frame={} serial={} weighted={weighted} additive={additive}", self.frame, view.serial);
                    }
                    Some(EffectComposite { transmission: preview.transmission() })
                } else { None }
            } else if let Some((_, _, _, _, preview)) = shaman.as_ref() && let Some(stats) = shaman_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Shaman preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary Shaman effects frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, _, _, _, preview)) = glacial.as_ref() && let Some(stats) = glacial_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Glacial Spike preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary Glacial effects frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, cast, _, preview)) = reuse.as_ref() && let Some(stats) = reuse_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("reused skill preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary reuse effects frame={} serial={} skill={} weighted={} additive={}",
                        self.frame, view.serial, cast.name, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, _, _, preview)) = succubus.as_ref() && let Some(stats) = succubus_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("projectile preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary Succubus effects frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, _, _, preview)) = frost_nova.as_ref() && let Some(stats) = frost_nova_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Frost Nova preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary Frost Nova effects frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, preview)) = curse.as_ref() && let Some(stats) = curse_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("curse preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary curse effects frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, _, _, preview)) = andariel.as_ref() && let Some(stats) = andariel_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Andariel preview absent")?.encode(&mut enc, &preview_frame, stats)?;
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0).then_some(EffectComposite { transmission })
            } else if let Some((_,_,Some(preview)))=freeze.as_ref() && let Some(stats)=freeze_draw.as_mut() {
                preview.gpu.encode(&mut enc,preview_frame.hdr,preview_frame.hdr_view,preview_frame.depth,None,stats).map_err(e)?;
                (stage.is_some() && stats.weighted_draws+stats.additive_draws>0).then(||EffectComposite{transmission:preview.gpu.preview_transmission()})
            } else if let Some((_, _, preview)) = duriel.as_ref() && let Some(stats) = duriel_draw.as_mut() {
                let gpu = &preview.as_ref().ok_or("Duriel preview absent")?.gpu;
                gpu.encode(&mut enc,preview_frame.hdr,preview_frame.hdr_view,preview_frame.depth,None,stats).map_err(e)?;
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then(|| EffectComposite { transmission: gpu.preview_transmission() })
            } else if let Some((_, _, _, preview)) = mephisto.as_ref() && let Some(stats) = mephisto_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Mephisto preview absent")?.encode(&mut enc, &preview_frame, stats)?;
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0).then_some(EffectComposite { transmission })
            } else if let Some((_, _, preview)) = inferno.as_ref() && let Some(stats) = inferno_draw.as_mut() {
                let transmission = preview.as_ref().ok_or("Inferno preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 Bestiary Inferno frame={} serial={} weighted={} additive={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else if let Some((_, _, skill)) = diablo.as_ref() && let Some(stats) = diablo_draw.as_mut() {
                let transmission = skill.preview.as_ref().ok_or("Diablo preview state")?.encode(&mut enc, &preview_frame, stats)?;
                if native_drag_trace() && self.frame % 8 == 0 {
                    println!("906 bestiary Diablo effects frame={} serial={} weighted={} additive={} prison={}",
                        self.frame, view.serial, stats.weighted_draws, stats.additive_draws, skill.prisons.drawn_last_frame);
                }
                (stage.is_some() && stats.weighted_draws + stats.additive_draws > 0)
                    .then_some(EffectComposite { transmission })
            } else { None };
            let secondary = timed_composite.or(skill_layer);
            let (primary, layered) = merge_effect_layers(
                ambient_layer.map(|layer| layer.transmission),
                secondary.map(|layer| layer.transmission),
            );
            g.layered_transmission = layered;
            primary.map(|transmission| EffectComposite { transmission })
        };
        // The original bloom reads the finished HDR scene, including emissive Chaos terrain in quiet frames.
        let spray = andariel.as_ref().is_some_and(|(_, cast, _, _)| cast.name == d2r_render::andariel::SPRAY);
        let bloom_stats = diablo_draw.as_ref().or(andariel_draw.as_ref().filter(|_| spray));
        let original_bloom = bloom_stats.is_some_and(|stats| live_chaos || stats.weighted_draws + stats.additive_draws > 0);
        if let Some(bloom) = tg.bloom.as_ref() && self.cinematic.live.is_none()
            && (original_bloom || self.proof.wraith_bloom(l.effects.as_ref()))
        {
            display.encode_preview_bloom(&mut enc, bloom, &tg.hdr_v[0]);
        }
        let displayed = self.cinematic.live.as_deref_mut()
            .map(|scene| scene.present(device, queue, &mut enc, &tg._hdr[0], &tg.depth_v, self.frame)).transpose()?;
        queue.submit([enc.finish()]);
        #[cfg(feature = "dlss-nr")]
        if self.nr_actor_requested && (self.showing_stone || self.cinematic.live.is_some())
            && view.monster.is_some() && view.mode() == "NU" && self.activity.is_none()
            && !self.proof.bare && !self.proof.no_hair && !g.uses_variant && g.zombie.is_none()
            && !l.set.casters.is_empty() && !body_hidden && !l.resident.as_ref().is_some_and(|resident| resident.hidden.any)
        {
            let result = g.nr_velocity.get_or_insert_with(|| {
                let result = crate::bestiary_nr_motion::bind(casting.0, &self.root, &l.set, &g.views);
                match &result {
                    Ok(programs) => println!("906 Bestiary NR original velocity {}: {}", view.trace_id(), programs.receipt),
                    Err(error) => println!("906 Bestiary NR actor guide withheld for {} ({error}); camera guide retained", view.trace_id()),
                }
                result
            });
            if let Ok(programs) = result {
                self.nr_actor_sample = Some(crate::bestiary_nr_motion::ActorSample {
                    programs: programs.clone(), bank: source_fb, skin: pose.skin,
                    clip: clip.to_owned(), seconds: t, duration: l.set.duration(clip).unwrap_or(0.),
                });
            }
        }
        if let Some(note) = hair_note {
            self.say(&format!("hair {} {note}", view.subject.label()), format!("{}: {note}", view.subject.label()));
        }
        if let Some(why) = weapon_skip {
            self.say(&format!("wskip {}", view.subject.label()), why);
        }
        if let Some(result) = shadow_result {
            match result {
                Ok((body, items)) => self.say(&format!("caster {}", view.subject.label()), format!("{}: original key shadow caster ({body} actor draws, {items} attachment draws)", view.subject.label())),
                Err(e) => self.say(&format!("caster err {}", view.subject.label()), format!("{}: stage shadow withheld ({e})", view.subject.label())),
            }
        }
        if reaction != previous_reaction && let Some(activity) = self.activity.as_mut() {
            activity.receiver_hit = reaction;
            if native_drag_trace() {
                println!("906 bestiary Skeleton receiver hit serial={} frame={} elapsed={elapsed:.6}",
                    view.serial, self.frame);
            }
        }
        l.first_drawn = true;
        Ok((effects, displayed))
    }

    /// Resolve the exact pre-UI preview with its own camera and reversed depth.
    pub(crate) fn nr_input(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<crate::nr::PreviewNrInput> {
        let drawn = self.drawn.clone()?;
        let targets = self.targets.as_ref()?;
        let (width, height) = targets.size;
        let depth = targets.depth_v.clone();
        if self.nr_colour.as_ref().is_none_or(|texture| texture.width() != width || texture.height() != height) {
            self.nr_colour = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Bestiary pre-UI NR color"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                texture_binding_view_dimension: None,
                view_formats: &[],
            }));
        }
        let color = self.nr_colour.as_ref()?.clone();
        let target = color.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Bestiary NR color resolve") });
        self.encode_preview_layer(device, queue, &mut enc, &drawn, &target, wgpu::TextureFormat::Rgba8Unorm,
            [0., 0., width as f32, height as f32], [0., 0., 1., 1.], None);
        queue.submit([enc.finish()]);
        Some(crate::nr::PreviewNrInput {
            color, depth, view: drawn.view, projection: drawn.projection, history_serial: drawn.history_serial,
            #[cfg(feature = "dlss-nr")]
            actor: self.nr_actor_sample.take(),
        })
    }

    pub(crate) fn set_nr_output(&mut self, texture: Option<wgpu::Texture>, frame: u64) {
        self.nr_output = texture;
        self.nr_main_frame = frame;
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_preview_layer(&mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder, d: &Drawn, target: &wgpu::TextureView, format: wgpu::TextureFormat,
        viewport: [f32; 4], uv: [f32; 4], enhanced: Option<&wgpu::TextureView>,
    ) {
        let (Some(tg), Some(comp)) = (self.targets.as_ref(), self.composite.as_mut()) else { return };
        let displayed = enhanced.or(d.displayed.as_ref());

        let srgb = if format.has_srgb_suffix() { 1. } else { 0. };
        let lg = d.stage.filter(|_| displayed.is_none()).and_then(|sd| {
            let g = if sd.level == usize::MAX { self.orbit.as_ref()?.shown.as_ref().map(|(_, texture)| texture) } else { self.stage.gpu().filter(|g| g.level == sd.level) };
            g.map(|g| (sd, g))
        });
        let bytes = match lg {
            Some((sd, _)) => stage_params(&uv, [srgb, 1., if d.effects.is_some() { 2. } else { 1. }, depth_eps()], sd, tg.size),
            None => {
                let none = StageDraw { level: 0, crop_uv: [0.; 4], stage_size: (1, 1), shadow: None };
                stage_params(&uv, [srgb, if displayed.is_some() { -1. } else { 1. }, 0., 0.], none, tg.size)
            }
        };
        queue.write_buffer(&comp.params, 0, &bytes);
        let (scol, sdep) = match lg {
            Some((_, g)) => (&g.colour_v, &g.depth_v),
            None => (&comp.dummy_v[0], &comp.dummy_v[1]),
        };
        let mut shadow_bytes = [0u8; 144];
        let mut key_off = &comp.dummy_v[0];
        let mut shadow_depth = &comp.dummy_shadow;
        if let Some((stage, level)) = lg
            && let Some(shadow) = stage.shadow
            && let Some(occluded) = &level.key_off_v
            && let Some(caster) = self.gpu.as_ref().and_then(|unit| unit.caster.as_ref()?.as_ref().ok())
        {
            key_off = occluded;
            shadow_depth = &caster.depth;
            let rows = shadow.screen_to_world.into_iter().chain(shadow.world_to_shadow).chain(shadow.platform);
            for (value, bytes) in rows.zip(shadow_bytes.chunks_exact_mut(4)) {
                bytes.copy_from_slice(&value.to_le_bytes());
            }
        }
        queue.write_buffer(&comp.shadow_params, 0, &shadow_bytes);
        let hair_reveal = self.gpu.as_ref().filter(|g| g.hair_drawn)
            .and_then(|g| g.hair.as_ref()?.as_ref().ok()?.gpu.weighted_reveal())
            .unwrap_or(&comp.dummy_v[0]);
        let ghost_reveal = self.gpu.as_ref().and_then(|g| g.ghost.as_ref()).map(|ghost| ghost.reveal()).unwrap_or(&comp.dummy_v[0]);
        let effect_transmission = d.effects.as_ref().and_then(|layer| layer.transmission.as_ref()).unwrap_or(&comp.dummy_v[0]);
        let layered_transmission = self.gpu.as_ref().filter(|_| d.effects.is_some())
            .and_then(|g| g.layered_transmission.as_ref()).unwrap_or(&comp.dummy_v[0]);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bestiary composite"),
            layout: &comp.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(displayed.unwrap_or(&tg.hdr_v[0])) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&comp.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: comp.params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&tg.depth_v) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(scol) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(sdep) },
                wgpu::BindGroupEntry { binding: 6, resource: comp.shadow_params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(shadow_depth) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&comp.shadow_sampler) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(key_off) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(hair_reveal) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(effect_transmission) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::TextureView(ghost_reveal) },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(layered_transmission) },
            ],
        });
        let pipeline = comp.pipeline(device, format).clone();
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bestiary view composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(viewport[0], viewport[1], viewport[2], viewport[3], 0., 1.);
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    pub fn presented(&mut self) { self.cinematic.presented(); }

    /// Headless captures: the preview clock reads `at` instead of the wall clock (`None`: the wall clock again).
    pub fn set_capture_now(&mut self, at: Option<Instant>) {
        self.capture_now = at;
    }

    /// The composite, after the overlay pass (`BestiaryUi::encode`): the unit image into the visible part of the
    /// rect, then the page's quads drawn after the render view box (open lists, tooltips) again, clipped to it.
    pub fn composite(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, list: &DrawList, atlas: &d2r_ui::text::Atlas, w: u32, h: u32) {
        let (Some(d), Some(format)) = (self.drawn.clone(), self.format) else { return };
        let area = d.visible.intersect(&Rect::new(0., 0., w as f32, h as f32));
        if area.w < 1. || area.h < 1. {
            return;
        }
        let edge = |position: f32| (position - 0.5).ceil();
        let x0 = edge(area.x).max(0.);
        let y0 = edge(area.y).max(0.);
        let x1 = edge(area.right()).min(w as f32);
        let y1 = edge(area.bottom()).min(h as f32);
        let su = |x: f32| d.strip.0 + (x - d.area.x) / d.area.w * (d.strip.1 - d.strip.0);
        let uv = [su(x0), (y0 - d.area.y) / d.area.h, su(x1), (y1 - d.area.y) / d.area.h];
        let enhanced = self.nr_output.as_ref().map(|texture| texture.create_view(&Default::default()));
        self.encode_preview_layer(device, queue, enc, &d, target, format,
            [x0, y0, x1 - x0, y1 - y0], uv, enhanced.as_ref());
        if self.stone_drawn && self.targets.is_some() && self.composite.is_some() { self.cinematic.stone_encoded(); }
        self.cinematic.composited();
        static NR_TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *NR_TRACE.get_or_init(|| std::env::var("D2R_BESTIARY_NR_TRACE").as_deref() == Ok("1")) {
            println!("906 bestiary NR paint frame={} preview_frame={} serial={} route={} history={}",
                self.nr_main_frame, self.frame, d.serial, if enhanced.is_some() { "enhanced" } else { "raw" }, d.history_serial);
        }

        // the page's later quads (drop-down lists, tooltips) over the unit, clipped to the composited area
        if d.quads_from < list.quads.len() {
            let mut top = DrawList::new();
            top.push_clip(Rect::new(x0, y0, x1 - x0, y1 - y0));
            for q in &list.quads[d.quads_from..] {
                top.quad(q.tex.clone(), q.src, q.dst, q.tint);
            }
            if !top.quads.is_empty() {
                if self.ui.as_ref().map(|u| u.0) != Some(format) {
                    // The renderer prepared at overlay start (waits only if it is still compiling)
                    let ready = match self.ui_pending.take() {
                        Some((f, rx)) if f == format => rx.recv().ok(),
                        _ => None,
                    };
                    self.ui = Some((format, ready.unwrap_or_else(|| d2r_ui::gpu::Renderer::new(device, queue, format))));
                }
                if let Some((_, r)) = self.ui.as_mut() {
                    r.encode(device, queue, enc, target, &top, atlas, w, h);
                }
            }
        }
    }
}

/// The unit off the frame thread: entity, every HD clip, root scale, the weapon variant, clip bounds.
struct PreviewSource {
    entity_path: String,
    entity: Vec<u8>,
    definition: ActorDefinition,
    variant: String,
    default_weapon: Option<(String, String)>,
    source_weapons: Vec<(String, String)>,
    archive: Option<(String, Vec<u8>)>,
    compound: Option<(String, serde_json::Value)>,
    effects: Vec<fx::Binding>,
    /// Every chosen body part is hidden: `definition` is the default body, loaded only as the
    /// invisible reference of the skeleton, bounds and attachment sockets.
    hidden_body: bool,
    /// The selection rules `definition` was assembled with (Resident Equipment applies them).
    rules: parts::BodyRules,
}

enum SourceIssue {
    Unavailable(String),
    Invisible(String),
    EffectsOnly { entity_path: String, effects: Vec<String> },
    MissingBody { entity_path: String, skeleton: Option<String>, models: Vec<String>, archives: Vec<String> },
}

impl From<String> for SourceIssue {
    fn from(message: String) -> Self { Self::Unavailable(message) }
}

impl std::fmt::Display for SourceIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) => f.write_str(message),
            Self::Invisible(_) => f.write_str("This actor has no visible body."),
            Self::EffectsOnly { .. } => f.write_str("This actor is visible through effects. Effect preview is unavailable."),
            Self::MissingBody { skeleton, models, .. } => match (skeleton.is_some(), models.is_empty()) {
                (true, false) => f.write_str("The installed game is missing this actor's HD model and skeleton."),
                (true, true) => f.write_str("The installed game is missing this actor's HD skeleton."),
                (false, _) => f.write_str("The installed game is missing this actor's HD model."),
            },
        }
    }
}

const SOURCE_WEAPON_SLOTS: [(&str, &str); 3] =
    [("TR", "torso"), ("S1", "special1"), ("S2", "special2")];

// These actors have local partial bundles. The equipped state machine supplies
// the remaining original clips, including clips in a different actor's bundle.
fn npc_animation_class(hd_dir: &str, weapon: Option<&(String, String)>) -> Option<&'static str> {
    match hd_dir {
        "drehyaiced" | "roguehire" | "dopplezon" | "shadowwarrior" | "shadowmaster" => Some("hth"),
        "valkyrie" => Some("2ht"),
        "colbarbthrow" => Some("1hs"),
        "act5barb3" | "act5hire1" if !weapon.is_some_and(|(slot, code)| slot == "RH" && code == "bsd") => Some("1hs"),
        "act5barb2" | "act5barb3" | "act5hire1" | "wargoatman" => Some("2hs"),
        _ => None,
    }
}

/// player-class disguise summons (`states.txt` `valkyrie` gfxtype=2 gfxclass=0 Amazon 2ht,
/// `shadowwarrior`/`shadowmaster` gfxtype=2 gfxclass=6 Assassin hth) whose local `combined.animations`
/// only packs death/dead while live clips live in the player state machine.
fn disguise_state_machine(hd_dir: &str) -> Option<&'static str> {
    match hd_dir {
        "valkyrie" => Some("data/hd/character/player/amazon/amazon_state_machine.json"),
        "shadowwarrior" | "shadowmaster" => Some("data/hd/character/player/assassin/assassin_state_machine.json"),
        _ => None,
    }
}

#[cfg(test)]
fn source(hd_dir: &str, weapon: Option<&(String, String)>, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<PreviewSource, SourceIssue> {
    source_for(hd_dir, None, weapon, read)
}

/// The default parts of `hd_dir`, defaults from the monstats row `row` (its MonStatsEx) when given.
#[cfg(test)]
fn source_for(hd_dir: &str, row: Option<&str>, weapon: Option<&(String, String)>, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<PreviewSource, SourceIssue> {
    let parts = PartRequest::default();
    let row2 = parts::resolve_row2(read, hd_dir, row, &parts);
    source_parts_for(hd_dir, row, weapon, &parts, &row2, read)
}

/// The weapon request after explicit part choices: a choice for the weapon's own part replaces its
/// code, and an empty choice removes the weapon. Returns the request and whether a part choice
/// cleared it (no default weapon or other-hand fallback then replaces it).
fn part_weapon(weapon: Option<(String, String)>, parts: &PartRequest) -> (Option<(String, String)>, bool) {
    let Some((slot, code)) = weapon else { return (None, false) };
    match parts::slot_part(&slot).and_then(|part| parts.get(part)) {
        Some("") => (None, true),
        Some(chosen) => (Some((slot, chosen.to_owned())), false),
        None => (Some((slot, code)), false),
    }
}

/// `row2`: the monstats2 row of the part defaults. `weapon` is already resolved by [`part_weapon`].
fn source_parts_for(hd_dir: &str, row: Option<&str>, weapon: Option<&(String, String)>, parts: &PartRequest, row2: &str, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<PreviewSource, SourceIssue> {
    let mut entity_path = entity_path(hd_dir);
    let entity = match read(&entity_path) {
        Ok(bytes) => d2r_render::map_cows::strip_valkyrie_vfx_shell(hd_dir, bytes),
        Err(enemy) if enemy.contains("not in the game storage") => {
            // monsters.json includes town and quest actors in the same ID map as enemies.
            entity_path = format!("data/hd/character/npc/{hd_dir}.json");
            read(&entity_path).map_err(|npc| format!("unit definition: {enemy}; {npc}"))?
        }
        Err(e) => return Err(format!("unit definition: {e}").into()),
    };
    let def: serde_json::Value = serde_json::from_slice(&entity).map_err(|e| format!("unit definition {entity_path}: {e}"))?;
    let components = def["entities"].as_array().into_iter().flatten()
        .flat_map(|e| e["components"].as_array().into_iter().flatten());
    let mut source_weapons: Vec<_> = components.clone().filter(|c| {
        c["type"] == "UnitAttachmentComponent" && c["filename"].as_str()
            .is_some_and(|path| path.starts_with("data/hd/items/weapon/"))
    }).filter_map(|c| {
        let part = c["part"].as_str()?;
        let (slot, _) = SOURCE_WEAPON_SLOTS.iter().find(|(_, source)| *source == part)?;
        Some((slot.to_string(), c["variant"].as_str()?.to_owned()))
    }).collect();
    source_weapons.sort_unstable();
    source_weapons.dedup();
    // A configured missile controller has gameplay data but no presentation resources of its own.
    if def["type"] == "UnitDefinition"
        && ["models", "skeletons", "animations", "particles", "objecteffects"].iter()
            .all(|k| def["dependencies"][k].as_array().is_some_and(Vec::is_empty))
        && components.clone().any(|c| c["type"] == "UnitRootComponent" && c["state_machine_filename"] == "")
        && components.clone().any(|c| c["type"] == "DefinitionPreloadComponent" && c["missiles"].as_array().is_some_and(|m| !m.is_empty()))
        && components.clone().all(|c| matches!(c["type"].as_str(),
            Some("UnitRootComponent" | "UnitPartComponent" | "VariantDefinitionComponent" | "DefinitionPreloadComponent")))
    {
        return Err(SourceIssue::Invisible(entity_path));
    }
    let mut variants = std::collections::BTreeSet::new();
    for entity in def["entities"].as_array().into_iter().flatten() {
        let components = entity["components"].as_array().into_iter().flatten();
        if components.clone().any(|c| c["type"] == "ModelDefinitionComponent" && c["filename"].as_str().is_some_and(|p| !p.is_empty())) {
            variants.extend(components.filter(|c| c["type"] == "UnitPartComponent").filter_map(|c| c["variant"].as_str()));
        }
    }
    // Only select another armour variant automatically when the source supplies exactly one.
    let mut variant = if variants.len() == 1 { *variants.first().unwrap() } else { "lit" }.to_owned();
    let mut default_weapon = None;
    let source_parts = parts::SourceParts::scan(&def);
    let present = parts::present(read);
    // The named minion selects every part from its own MonStatsEx row.
    let table_only = hd_dir == d2r_bestiary::page::SUICIDE_MINION_HD;
    let conventional = if table_only { None } else { match read_actor_definition(&entity, &variant) {
        Ok(definition) => Some(definition),
        Err(_) if variants.len() > 1 => None,
        Err(e) => return Err(format!("unit definition {entity_path}: {e}").into()),
    }};
    // A shared code can match one part and leave other body parts without their installed model
    // (act3female: a lit head, but btp/mtp/stp/svt torsos and srt/lng/dln legs). That body is
    // assembled per slot instead.
    let covers = conventional.as_ref().is_some_and(|definition| source_parts.covers_body(definition, &present));
    let table = parts::TableRow::load(read, row2);
    let defaults = source_parts.table_defaults(table.as_ref(), &present);
    let installed = source_parts.parts.iter().flat_map(|(part, codes)| codes.iter()
        .filter(|(_, choice)| choice.models.iter().any(|model| parts::model_present(model, &present)))
        .map(move |(code, _)| (part.clone(), code.clone()))).collect();
    let unkeyed = read_actor_definition_part_selection(&entity, &BTreeMap::new())
        .is_ok_and(|unkeyed| unkeyed.models.iter().any(|model| parts::model_present(&model.logical_filename, &present)));
    let hair_part = components.clone().any(|c| c["type"] == "UnitPartComponent" && c["part"] == "special3")
        .then(|| missing_hair_part(&entity, row2, read)).flatten();
    // One selection rule for this load and for the frame thread's Resident Equipment picks.
    let rules = parts::BodyRules { source: source_parts, variant: variant.clone(), covers, table_only,
        defaults: defaults.clone(), installed, unkeyed, hair: hair_part.as_ref().map(|(code, _)| code.clone()), table };
    let selection = rules.select(weapon, parts);
    let source_parts = &rules.source;
    let mut hidden_body = false;
    let joined = |selected: &BTreeMap<String, String>| selected.iter().map(|(part, code)| format!("{part}={code}")).collect::<Vec<_>>().join(",");
    let mut definition = match conventional {
        // The conventional single-code body is kept as it was when nothing changes it.
        Some(definition) if selection.conventional => definition,
        conventional => {
            let base_variant = variant.clone();
            default_weapon = selection.default_weapon.clone();
            let mut selected = selection.selected.clone();
            // The hair supplement joins after the installed filter below, as for the conventional body.
            if selection.hair.is_some() {
                selected.remove("special3");
            }
            if parts.is_default() && !selected.iter().any(|(part, code)| source_parts.defines_part(part, code)) {
                return Err(format!("unit definition {entity_path}: no default model part (monstats2 row {row2})").into());
            }
            variant = joined(&selected);
            // An explicit selection may hide every keyed part; models without a part key stay.
            let mut definition = read_actor_definition_part_selection(&entity, &selected)
                .map_err(|e| format!("unit definition {entity_path} ({variant}): {e}"))?;
            // Authored references without an installed file never break the rest of the body.
            let authored = definition.models.len();
            definition.models.retain(|model| parts::model_present(&model.logical_filename, &present));
            if definition.models.len() != authored {
                println!("906 bestiary {entity_path}: {} authored part model(s) of {variant} are not installed; drawn without them",
                    authored - definition.models.len());
            }
            if !definition.models.is_empty() {
                definition
            } else if parts.is_default() {
                return Err(format!("{entity_path}: the selected model parts have no installed model ({variant})").into());
            } else {
                // Hidden parts leave no drawn body (Kaelan's only installed body model is his
                // torso). The default body stays loaded, never drawn, for the skeleton, the
                // bounds and the sockets of the selected attachments.
                let (reference_variant, mut reference) = match conventional.filter(|_| covers) {
                    Some(reference) => (base_variant, reference),
                    None => {
                        let reference_variant = joined(&defaults);
                        let reference = read_actor_definition_part_selection(&entity, &defaults)
                            .map_err(|e| format!("unit definition {entity_path} (reference {reference_variant}): {e}"))?;
                        (reference_variant, reference)
                    }
                };
                reference.models.retain(|model| parts::model_present(&model.logical_filename, &present));
                if reference.models.is_empty() {
                    return Err(format!("{entity_path}: no installed default body model keeps the rig of the hidden parts ({variant})").into());
                }
                println!("906 bestiary {entity_path}: the selected parts ({variant}) draw no body model; the default body ({reference_variant}) is kept hidden as the rig reference");
                variant = reference_variant;
                hidden_body = true;
                reference
            }
        }
    };
    if !hidden_body
        && selection.hair.is_some()
        && !definition.models.iter().any(|model| model.part == "special3")
        && let Some((code, models)) = hair_part
    {
        variant.push_str(&format!(",special3={code}"));
        definition.models.extend(models);
    }
    let effect_only = definition.models.iter().all(|model| model.visible_layers == 0x4000_0000);
    let tyrael = matches!(entity_path.as_str(),
        "data/hd/character/npc/tyrael1.json" | "data/hd/character/npc/tyrael2.json" | "data/hd/character/npc/tyrael3.json");
    let effects = if effect_only || tyrael {
        let present = |path: &str| d2r_assets::gamefiles::active().is_some_and(|game| game.contains(path));
        match fx::bindings(&def, &definition, present, tyrael) {
            Err(error) if tyrael => return Err(format!("{entity_path}: {error}").into()),
            Ok(effects) if !effects.is_empty() => effects,
            _ => return Err(SourceIssue::EffectsOnly { entity_path, effects: components
                .filter(|c| matches!(c["type"].as_str(), Some("VfxDefinitionComponent" | "ObjectEffectDefinitionComponent")))
                .filter_map(|c| c["filename"].as_str()).map(str::to_owned).collect() }),
        }
    } else if components.clone().any(|component| matches!(component["type"].as_str(),
        Some("VfxDefinitionComponent" | "ObjectEffectDefinitionComponent"))) {
        let timeline = definition.skeleton.rsplit_once("/skeleton/").and_then(|(root, _)| {
            read(&format!("{root}/animation/combined.timelines")).ok()
        }).and_then(|bytes| serde_json::from_slice(&bytes).ok());
        fx::direct_bindings(&def, &definition, timeline.as_ref())
    } else { Vec::new() };
    let preferred_state = if npc_animation_class(hd_dir, weapon).is_some() {
        let state_path = disguise_state_machine(hd_dir)
            .map(str::to_owned)
            .unwrap_or_else(|| definition.state_machine.clone());
        if let Ok(bytes) = read(&state_path) {
            let state = serde_json::from_slice(&bytes).map_err(|e| format!("state machine {state_path}: {e}"))?;
            Some((state_path, state))
        } else { None }
    } else { None };
    let owners = [
        definition.state_machine.rsplit_once('/').map(|(dir, _)| dir),
        entity_path.strip_suffix(".json"),
    ].map(|path| path.map(str::to_owned));
    let mut attempted = Vec::new();
    for dir in owners.into_iter().flatten() {
        let animation_path = format!("{dir}/animation/combined.animations");
        if attempted.contains(&animation_path) {
            continue;
        }
        match read(&animation_path) {
            Ok(animation) => return Ok(PreviewSource { entity_path, entity, definition, variant, default_weapon, source_weapons,
                archive: Some((animation_path, animation)), compound: preferred_state, effects, hidden_body, rules }),
            Err(e) if e.contains("not in the game storage") => attempted.push(animation_path),
            Err(e) => return Err(format!("animation files: {e}").into()),
        }
    }
    if preferred_state.is_some() {
        return Ok(PreviewSource { entity_path, entity, definition, variant, default_weapon, source_weapons,
            archive: None, compound: preferred_state, effects, hidden_body, rules });
    }
    if let Ok(bytes) = read(&definition.state_machine) {
        let state: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("state machine {}: {e}", definition.state_machine))?;
        if let Some(animations) = state["animations"].as_array()
            && let Some(game) = d2r_assets::gamefiles::active()
            && animations.iter().filter_map(|a| a["filename"].as_str()).any(|path| game.contains(path) || archive_for_animation(path).is_some_and(|(archive, _)| game.contains(&archive)))
        {
            let state_path = definition.state_machine.clone();
            return Ok(PreviewSource { entity_path, entity, definition, variant, default_weapon, source_weapons, archive: None, compound: Some((state_path, state)), effects, hidden_body, rules });
        }
    }
    if let Some((skeleton_dir, _)) = definition.skeleton.rsplit_once("/skeleton/") {
        let animation_path = format!("{skeleton_dir}/animation/combined.animations");
        if !attempted.contains(&animation_path) {
            match read(&animation_path) {
                Ok(animation) => return Ok(PreviewSource { entity_path, entity, definition, variant, default_weapon, source_weapons, archive: Some((animation_path, animation)), compound: None, effects, hidden_body, rules }),
                Err(e) if e.contains("not in the game storage") => attempted.push(animation_path),
                Err(e) => return Err(format!("animation files: {e}").into()),
            }
        }
    }
    if let Some(game) = d2r_assets::gamefiles::active() {
        let skeleton = (!game.contains(&definition.skeleton)).then(|| definition.skeleton.clone());
        let models = definition.models.iter().filter_map(|m| d2r_assets::actor::diagnostic_lod_path(&m.logical_filename, 0).ok());
        if skeleton.is_none() && models.clone().any(|p| game.contains(&p)) {
            return Ok(PreviewSource { entity_path, entity, definition, variant, default_weapon, source_weapons, archive: None, compound: None, effects, hidden_body, rules });
        }
        return Err(SourceIssue::MissingBody { entity_path, skeleton, models: models.filter(|p| !game.contains(p)).collect(), archives: attempted });
    }
    Err(format!("animation files: {entity_path}: no installed archive at {}", attempted.join(", ")).into())
}

fn missing_hair_part(
    entity: &[u8],
    row2: &str,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Option<(String, Vec<d2r_assets::actor::ModelDefinition>)> {
    // A common armour code can select a valid body while leaving a keyed hair
    // component unselected. Use the first authored choice, as for other preview
    // parts, and limit the supplement to an installed visible StandardHair part.
    let excel = read("data/global/excel/monstats2.txt").ok()?;
    let table = d2r_game::skills::Tsv::parse(&excel);
    let row = table.rows.iter().find(|row| table.get(row, "Id") == row2)?;
    if table.get(row, "S3") != "1" { return None; }
    let code = table.get(row, "S3v").trim_matches('"').split(',').next()?.trim();
    if code.is_empty() { return None; }
    let parts = BTreeMap::from([("special3".to_owned(), code.to_owned())]);
    let models: Vec<_> = read_actor_definition_parts(entity, &parts).ok()?.models.into_iter()
        .filter(|model| model.part == "special3").collect();
    let has_hair = models.iter().any(|component| {
        let preview = || -> Option<bool> {
            let path = d2r_assets::actor::diagnostic_lod_path(&component.logical_filename, 0).ok()?;
            let bytes = read(&path).ok()?;
            let mut reader = d2r_assets::gr2::Reader::new(&bytes).ok()?;
            let model = d2r_assets::model::read_model(&mut reader).ok()?;
            let visible = model.meshes.iter().filter(|mesh| mesh.render_layer & component.visible_layers != 0);
            Some(visible.flat_map(|mesh| mesh.groups.iter().map(move |group| (mesh, group))).any(|(mesh, group)| {
                d2r_render::map_hair::hair_material(&bytes, &mesh.name, group.material).ok().flatten().is_some()
            }))
        };
        preview().unwrap_or(false)
    });
    has_hair.then(|| (code.to_owned(), models))
}

fn archive_for_animation(path: &str) -> Option<(String, &str)> {
    let (directory, filename) = path.rsplit_once('/')?;
    Some((format!("{directory}/combined.animations"), filename.strip_suffix(".animation")?))
}

type CompoundClips = (Vec<(String, d2r_animation::Animation)>, BTreeMap<String, String>, BTreeMap<String, String>);

fn compound_clips(state: &serde_json::Value, class: Option<&str>, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> CompoundClips {
    let mut aliases = BTreeMap::new();
    for s in state["states"].as_array().into_iter().flatten() {
        let Some(key) = s["name"]
            .as_str()
            .and_then(|n| n.strip_prefix("State_"))
            .or_else(|| {
                s["_name"]
                    .as_str()
                    .filter(|n| n.eq_ignore_ascii_case("Attack1") || n.eq_ignore_ascii_case("Attack2"))
            })
        else { continue };
        let Some(bindings) = s["animationBindings"].as_object() else { continue };
        let bound = |v: &serde_json::Value| v.as_array().and_then(|a| a.first()).and_then(|name| name.as_str()).map(str::to_owned);
        let mut candidates: Vec<_> = bindings.values().filter_map(bound).collect();
        candidates.sort_unstable();
        candidates.dedup();
        // Use the authored unarmed route or an unambiguous binding shared by the available classes.
        let equipped = class.and_then(|class| bindings.get(class)).and_then(bound);
        if let Some(name) = equipped.or_else(|| bindings.get("hth").and_then(bound))
            .or_else(|| (candidates.len() == 1).then(|| candidates.remove(0)))
        {
            let lower = key.to_ascii_lowercase();
            if lower == "hit" {
                aliases.insert("gethit".to_owned(), name.clone());
            }
            aliases.insert(lower, name);
        }
    }
    // player-rig state machines (Amazon / Assassin / Decoy) list 67..350 clips across all 14 weapon classes;
    // decode only the active stance's bound state clips so Valkyrie / Shadow Warrior / Shadow Master / Decoy load in
    // ~80 ms instead of decoding and posing 300+ unused player stances.
    let anims = state["animations"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let bound_only: Option<std::collections::BTreeSet<&str>> = (anims.len() > 60)
        .then(|| aliases.values().map(String::as_str).collect());
    let mut files = BTreeMap::new();
    let mut clips = BTreeMap::new();
    let mut failures = BTreeMap::new();
    for a in anims {
        let (Some(name), Some(filename)) = (a["name"].as_str(), a["filename"].as_str()) else { continue };
        if let Some(wanted) = &bound_only && !wanted.contains(name) {
            continue;
        }
        let result = (|| {
            let (archive, key) = archive_for_animation(filename).ok_or_else(|| format!("invalid animation file {filename}"))?;
            let direct = d2r_assets::gamefiles::active().is_some_and(|g| g.contains(filename));
            let path = if direct { filename.to_string() } else { archive };
            let reader = files.entry(path.clone()).or_insert_with(|| read(&path).and_then(|b| d2r_assets::gr2::Reader::new(&b).map_err(|e| e.to_string())));
            let reader = reader.as_mut().map_err(|e| e.clone())?;
            d2r_animation::decode::read_animation(reader, key).map_err(|e| format!("{path} [{key}]: {e}"))
        })();
        match result {
            Ok(animation) => { clips.insert(name.to_owned(), animation); }
            Err(e) => { failures.insert(name.to_owned(), e); }
        }
    }
    // Drop any alias pointing at an unauthored clip (e.g. Amazon `2ht_death` / `2ht_dead`) so the actor's own local
    // `death` / `dead` clips (such as Valkyrie's) stay reachable directly.
    if bound_only.is_some() {
        aliases.retain(|_, target| clips.contains_key(target));
    }
    (clips.into_iter().collect(), aliases, failures)
}

/// A skinned attachment can still be shown with its own authored local rest pose.
fn attachment_models(
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    item: &[u8],
    paths: &[&str],
    visible_layers: &[(&str, u32)],
) -> Result<(ModelInstances, bool), String> {
    use d2r_map::generation::object_pose::{raw_block, skin_rows};
    match ModelInstances::load_layers(&mut ReadSource(read), paths, &[], &Default::default(), visible_layers) {
        Ok(models) => return Ok((models, false)),
        Err(d2r_render::Error::Invalid(reason)) if reason.ends_with(": static mesh") => {}
        Err(e) => return Err(e.to_string()),
    }
    let definition = read_actor_definition(item, "lit").map_err(|e| e.to_string())?;
    // The inventory bow definitions point to the ground-item state machine. Attached
    // weapons use the holder's socket and the item rig's local rest pose.
    if !matches!(definition.state_machine.as_str(), "" | "data/hd/items/dropped_items/dropped_items_ne.json") {
        return Err(format!("animated attachment requires source state machine {}", definition.state_machine));
    }
    let skeleton_bytes = read(&definition.skeleton)?;
    let mut reader = d2r_assets::gr2::Reader::new(&skeleton_bytes).map_err(|e| e.to_string())?;
    let skeleton = d2r_assets::skeleton::read_skeleton(&mut reader).map_err(|e| e.to_string())?;
    let rest = d2r_animation::Animation {
        name: "rest_pose".into(),
        duration: 1.,
        time_step: 1.,
        tracks: vec![],
    };
    let pose = d2r_animation::pose_original(&skeleton, &rest, 0.).map_err(|e| e.to_string())?;
    let mut posed = d2r_render::map_actor::Posed::new();
    let mut layers = Vec::new();
    for &path in paths {
        let component = definition.models.iter()
            .find(|m| d2r_assets::actor::diagnostic_lod_path(&m.logical_filename, 0).is_ok_and(|p| p == path))
            .ok_or_else(|| format!("{path}: no source model component"))?;
        let mask = component.visible_layers;
        layers.push((path, mask));
        let bytes = read(path)?;
        let mut reader = d2r_assets::gr2::Reader::new(&bytes).map_err(|e| e.to_string())?;
        let model = d2r_assets::model::read_model(&mut reader).map_err(|e| e.to_string())?;
        for (index, mesh) in model.meshes.iter().enumerate().filter(|(_, m)| m.skinned && m.render_layer & mask != 0) {
            let palette = d2r_assets::actor::bone_palette(mesh, &skeleton).map_err(|e| e.to_string())?;
            let skin: Vec<_> = palette.iter().map(|&bone| pose.skin[bone as usize]).collect();
            let weights: Vec<_> = mesh.vertices.iter().map(|v| (v.joints, v.weights)).collect();
            let rows = skin_rows(&raw_block(&mesh.raw_vertices)?, &weights, &skin, mesh.vertex_scale)?;
            posed.insert((path.to_owned(), index), rows.bytes);
        }
    }
    let models = ModelInstances::load_layers(&mut ReadSource(read), paths, &[], &posed, &layers)
        .map_err(|e| e.to_string())?;
    Ok((models, !posed.is_empty()))
}

fn mount_attachment(
    set: &ActorSet,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    (item, socket_name, local): (String, String, [f32; 16]),
) -> Result<Option<Weapon>, String> {
    if item.is_empty() {
        return Ok(None); // The source slot intentionally supplies no attachment.
    }
    let socket = set.bone_index(&socket_name).or_else(|| {
        let names = set.bone_names();
        let mut matches = names.iter().enumerate().filter(|(_, name)| name.eq_ignore_ascii_case(&socket_name));
        let (index, _) = matches.next()?;
        matches.next().is_none().then_some(index)
    }).ok_or_else(|| format!("socket bone {socket_name} not in the skeleton"))?;
    let bytes = read(&item)?;
    let paths = item_models(&bytes)?;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut layers = Vec::new();
    if item.starts_with("data/hd/items/armor/shield/") {
        let definition: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let models = definition["entities"].as_array().into_iter().flatten()
            .flat_map(|e| e["components"].as_array().into_iter().flatten())
            .filter(|c| c["type"] == "ModelDefinitionComponent");
        layers.extend(refs.iter().copied().zip(models).filter_map(|(path, model)| {
            Some((path, u32::try_from(model["visibleLayers"].as_u64()?).ok()?))
        }));
    }
    let (models, source_rest_pose) = attachment_models(read, &bytes, &refs, &layers).map_err(|e| format!("{item}: {e}"))?;
    if !models.raw20_vertex_streams().any(|rows| !rows.is_empty()) {
        return Err(format!("{item}: no drawable geometry"));
    }
    let caster_rules = shadow::item_rules(&bytes, &paths, read).unwrap_or_else(|e| {
        println!("906 bestiary attachment {item} caster withheld ({e})");
        Default::default()
    });
    Ok(Some(Weapon { models, model_count: paths.len(), socket, local, caster_rules, source_rest_pose, animation: None }))
}

/// Whether the unit definition declares any attachment component for this part variant
/// (an empty filename still declares an intentionally empty slot).
fn declares_attachment(entity: &[u8], part: &str, variant: &str) -> bool {
    serde_json::from_slice::<serde_json::Value>(entity).ok().is_some_and(|unit| {
        unit["entities"].as_array().into_iter().flatten()
            .flat_map(|e| e["components"].as_array().into_iter().flatten())
            .any(|c| c["type"] == "UnitAttachmentComponent" && c["part"] == part && c["variant"] == variant)
    })
}

/// The other hand's monstats2 default (first) variant, mounted through the same socket rules
/// as a picked hand weapon. None when that hand has no installed default or attachment.
fn other_hand_default(
    set: &ActorSet,
    entity: &[u8],
    row2: &str,
    slot: &str,
    parts: &PartRequest,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Option<Result<(String, String, Option<Weapon>), String>> {
    let (other_slot, part) = match slot {
        "RH" => ("LH", "lhand"),
        "LH" => ("RH", "rhand"),
        _ => return None,
    };
    // An explicit choice for the other hand (None or a code) is never replaced by its default.
    if parts.get(part).is_some() {
        return None;
    }
    let code = parts::TableRow::load(read, row2)?.default_code(part)
        .filter(|code| code != "nil" && declares_attachment(entity, part, code))?;
    let mount = if part == "lhand" {
        attachment_with_default(entity, part, &code, "L_weapon_attach")
    } else {
        attachment(entity, part, &code)
    };
    Some(mount.and_then(|mount| mount_attachment(set, read, mount))
        .map(|w| (part.to_owned(), code.clone(), w)).map_err(|e| format!("{other_slot} {code}: {e}")))
}

/// The attachment of an explicitly chosen part variant, mounted through the weapon path's socket
/// rules (the left hand's `L_weapon_attach`, the right hand's and shield's defaults, otherwise the
/// component's own override bone). A left-hand bow plays the state machine its owner assigns.
/// Returns the item and a note when its bow animation is withheld.
fn mount_part_attachment(
    set: &ActorSet,
    entity: &[u8],
    definition: &ActorDefinition,
    hd_dir: &str,
    (part, code): (&str, &str),
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<(Option<Weapon>, Option<String>), String> {
    let mount = if part == "lhand" {
        attachment_with_default(entity, part, code, "L_weapon_attach")
    } else {
        attachment(entity, part, code)
    }?;
    let mut item = mount_attachment(set, read, mount)?;
    let mut note = None;
    if part == "lhand" && let Some(w) = item.as_mut() && let Some(component) = bow_attachment(entity, part, code)
        && let Err(e) = base_weapon_class(hd_dir, read).and_then(|class| animate_bow(w, &component, definition, class, read))
    {
        note = Some(format!("bow {part} {code} animation withheld (source rest pose drawn): {e}"));
    }
    Ok((item, note))
}

/// The declared bow attachment component of a hand part variant.
fn bow_attachment(entity: &[u8], part: &str, variant: &str) -> Option<serde_json::Value> {
    let unit: serde_json::Value = serde_json::from_slice(entity).ok()?;
    unit["entities"].as_array().into_iter().flatten()
        .flat_map(|e| e["components"].as_array().into_iter().flatten())
        .find(|c| c["type"] == "UnitAttachmentComponent" && c["part"] == part && c["variant"] == variant
            && c["filename"].as_str().is_some_and(|path| path.starts_with("data/hd/items/weapon/bow/")))
        .cloned()
}

/// The unit's own weapon class (monstats2 `BaseW` of its HD row), the key its body and item
/// state machines bind clips under (bow for the corrupt rogue and skeleton archers, hth for
/// the rogues, as Flavie's torso bow).
fn base_weapon_class(hd_dir: &str, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<WeaponClass, String> {
    let monstats2 = d2r_bestiary::tsv::Tsv::parse(&read("data/global/excel/monstats2.txt")?);
    let row = monstats2.find("Id", hd_dir).ok_or_else(|| format!("no monstats2 row {hd_dir}"))?;
    let token = monstats2.get(row, "BaseW").trim_matches('"');
    WeaponClass::from_token(token).ok_or_else(|| format!("{hd_dir}: unknown BaseW {token:?}"))
}

/// The authored animation of a mounted bow: the item state machine its owner's attachment
/// component assigns, driven by the owner's body state machine under weapon class `class`.
/// The mount (socket, transform, scale) stays the component's own.
fn animate_bow(
    bow: &mut Weapon,
    component: &serde_json::Value,
    definition: &d2r_assets::actor::ActorDefinition,
    class: WeaponClass,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let item_path = component["filename"].as_str().ok_or("source bow has no item filename")?;
    let state_file = component["attachmentStateMachineFilename"].as_str().filter(|s| !s.is_empty())
        .ok_or("source bow has no attachment state machine")?;
    let item = read(item_path)?;
    let paths = item_models(&item)?;
    let [path] = paths.as_slice() else { return Err("source bow requires a single model".into()); };
    let rig = ItemRig::load_attached(&mut ReadSource(read), &item, path, class, state_file)?;
    let body_states = serde_json::from_slice(&read(&definition.state_machine)?).map_err(|e| e.to_string())?;
    bow.source_rest_pose = false;
    bow.animation = Some(BowAnimation { body_states, rig, class, drawn: None });
    Ok(())
}

fn load_torso_bow(
    entity: &[u8],
    definition: &d2r_assets::actor::ActorDefinition,
    set: &ActorSet,
    class: WeaponClass,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<(String, Weapon), String> {
    let unit: serde_json::Value = serde_json::from_slice(entity).map_err(|e| e.to_string())?;
    let mut mounts = unit["entities"].as_array().into_iter().flatten()
        .flat_map(|e| e["components"].as_array().into_iter().flatten())
        .filter(|c| c["type"] == "UnitAttachmentComponent" && c["part"] == "torso"
            && c["filename"].as_str().is_some_and(|path| path.starts_with("data/hd/items/weapon/bow/"))
            && definition.models.iter().any(|m| m.part == "torso" && c["variant"].as_str() == Some(m.variant.as_str())));
    let component = mounts.next().ok_or("selected torso declares no source bow")?;
    if mounts.next().is_some() {
        return Err("selected torso declares multiple bows".into());
    }
    let mount = attachment_component(component, "")?;
    let mut bow = mount_attachment(set, read, mount)?.ok_or("source bow mount is empty")?;
    animate_bow(&mut bow, component, definition, class, read)?;
    Ok((component["variant"].as_str().ok_or("source bow has no torso variant")?.to_owned(), bow))
}

fn load_block_shields(
    request: &BlockPreview,
    set: &ActorSet,
    entity: &[u8],
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    hd_dir: &str,
) -> Result<(Vec<String>, Option<(String, Weapon)>), String> {
    let definition: serde_json::Value = serde_json::from_slice(entity).map_err(|e| e.to_string())?;
    let components = definition["entities"].as_array().into_iter().flatten()
        .flat_map(|e| e["components"].as_array().into_iter().flatten())
        .filter(|c| c["type"] == "UnitAttachmentComponent" && c["part"] == "shield"
            && c["filename"].as_str().is_some_and(|path| path.starts_with("data/hd/items/armor/shield/")));
    let mut available = Vec::new();
    let mut selected = None;
    for code in &request.candidates {
        for component in components.clone().filter(|c| c["variant"].as_str() == Some(code.as_str())) {
            match attachment_component(component, SHIELD_SOCKET).and_then(|mount| mount_attachment(set, read, mount)) {
                Ok(Some(shield)) => {
                    available.push(code.clone());
                    if selected.is_none() || request.preferred.as_ref() == Some(code) {
                        selected = Some((code.clone(), shield));
                    }
                    break;
                }
                Ok(None) => {}
                Err(e) => println!("906 bestiary {hd_dir} shield {code}: {e}"),
            }
        }
    }
    Ok((available, selected))
}

#[cfg(test)]
fn load_monster_preview(
    root: &Path,
    hd_dir: &str,
    weapon: Option<(String, String)>,
    block: Option<&BlockPreview>,
    encounter: Option<boss_appearance::Encounter>,
    zombie: bool,
    limits: &wgpu::Limits,
) -> Result<Loaded, String> {
    load_monster_preview_for(root, hd_dir, None, weapon, block, encounter, zombie, limits)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn load_monster_preview_for(
    root: &Path,
    hd_dir: &str,
    row: Option<&str>,
    weapon: Option<(String, String)>,
    block: Option<&BlockPreview>,
    encounter: Option<boss_appearance::Encounter>,
    zombie: bool,
    limits: &wgpu::Limits,
) -> Result<Loaded, String> {
    load_monster_preview_parts(root, hd_dir, row, weapon, block, encounter, zombie, &PartRequest::default(), limits, false)
}

#[allow(clippy::too_many_arguments)]
fn load_monster_preview_parts(
    root: &Path,
    hd_dir: &str,
    row: Option<&str>,
    weapon: Option<(String, String)>,
    block: Option<&BlockPreview>,
    encounter: Option<boss_appearance::Encounter>,
    zombie: bool,
    parts: &PartRequest,
    limits: &wgpu::Limits,
    fit_default_helm: bool,
) -> Result<Loaded, String> {
    let mut loaded = load_parts_with_helm(root, hd_dir, row, weapon, block, parts, limits, DefaultHelm::for_view(fit_default_helm))?;
    // A hidden body draws no Zombie surface either.
    if zombie && !loaded.body_hidden {
        let legacy = root.join(".local/extracted");
        let read = |path: &str| d2r_assets::gamefiles::read_under(&legacy, path).map_err(|e|format!("{path}: {e}"));
        loaded.zombie = Some(d2r_render::map_zombie_surface::Programs::load(&loaded.set, limits, &read).map_err(|e|format!("Zombie material programs: {e}"))?);
    }
    if let Some(encounter) = encounter {
        let started = Instant::now();
        let legacy = root.join(".local/extracted");
        let read = |path: &str| d2r_assets::gamefiles::read_under(&legacy, path).map_err(|error| format!("{path}: {error}"));
        let entity = read(&loaded.entity_path)?;
        // Material groups come from the clip the preview idles on, not a fixed clip name.
        let idle = if loaded.rest_pose { "rest_pose" } else { loaded.clip_aliases.get("neutral").map_or("neutral", String::as_str) }.to_owned();
        loaded.appearance = match encounter {
            boss_appearance::Encounter::SourceVariant(selector) => {
                // The attached Wraith programs consume the published actor selector.
                // The body reads its separate three-channel material constants.
                if hd_dir == "wraith1" && let Some(effects) = loaded.effects.as_mut() {
                    effects.color_variant = Some(i32::from(selector));
                }
                let selector_fx = hd_dir == "wraith1" && loaded.effects.is_some();
                let source = legacy.clone();
                let reader: boss_appearance::swatch::SwatchReader = Arc::new(move |path: &str| {
                    d2r_assets::gamefiles::read_under(&source, path).map_err(|error| format!("{path}: {error}"))
                });
                match boss_appearance::Appearance::for_source_variant(selector, selector_fx, reader, &entity, &loaded.set, &idle, &read) {
                    Ok(appearance) => appearance,
                    Err(error) => {
                        println!("906 Bestiary authored material palette {}: {error}", loaded.entity_path);
                        None
                    }
                }
            }
            #[cfg(test)]
            boss_appearance::Encounter::MaterialVariant(trans_lvl) => {
                // The ordinary Wraith family publishes the same source palette selector to
                // its persistent particle owner. Resolving it is independent of body shaders.
                if hd_dir == "wraith1" && let Some(effects) = loaded.effects.as_mut() {
                    match d2r_render::map_cows::variant_identity(&entity, &read, trans_lvl) {
                        Ok(Some((_, entry, _))) => effects.color_variant = i32::try_from(entry).ok(),
                        Ok(None) => (),
                        Err(error) => println!("906 Bestiary Wraith particle palette {}: {error}", loaded.entity_path),
                    }
                }
                match boss_appearance::Appearance::for_emissive_variant(trans_lvl, &entity, &loaded.set, &idle, &read) {
                    Ok(appearance) => appearance,
                    Err(error) => {
                        println!("906 Bestiary authored material palette {}: {error}", loaded.entity_path);
                        None
                    }
                }
            }
            _ => Some(boss_appearance::Appearance::load(encounter, &entity, &loaded.set, &idle, &read)?),
        };
        loaded.ms += started.elapsed().as_secs_f64() * 1e3;
    }
    Ok(loaded)
}

fn load_preview_actor(root: &Path, hd_dir: &str, weapon: Option<(String, String)>, block: Option<&BlockPreview>, limits: &wgpu::Limits) -> Result<Loaded, String> {
    load_for(root, hd_dir, None, weapon, block, limits)
}

fn load_for(root: &Path, hd_dir: &str, row: Option<&str>, weapon: Option<(String, String)>, block: Option<&BlockPreview>, limits: &wgpu::Limits) -> Result<Loaded, String> {
    load_parts(root, hd_dir, row, weapon, block, &PartRequest::default(), limits)
}

/// [`load_for`] with the encounter's part defaults row and the user's explicit part choices.
fn load_parts(root: &Path, hd_dir: &str, row: Option<&str>, weapon: Option<(String, String)>, block: Option<&BlockPreview>, parts: &PartRequest, limits: &wgpu::Limits) -> Result<Loaded, String> {
    load_parts_with_helm(root, hd_dir, row, weapon, block, parts, limits, DefaultHelm::for_view(false))
}

#[allow(clippy::too_many_arguments)]
fn load_parts_with_helm(root: &Path, hd_dir: &str, row: Option<&str>, weapon: Option<(String, String)>, block: Option<&BlockPreview>, parts: &PartRequest, limits: &wgpu::Limits, helm: DefaultHelm) -> Result<Loaded, String> {
    let t = Instant::now();
    let legacy = root.join(".local/extracted");
    let read = move |rel: &str| d2r_assets::gamefiles::read_under(&legacy, rel).map_err(|e| format!("{rel}: {e}"));
    let row2 = parts::resolve_row2(&read, hd_dir, row, parts);
    let requested_weapon = weapon.clone();
    let (weapon, weapon_cleared) = part_weapon(weapon, parts);
    let PreviewSource { entity_path, entity, mut definition, variant, default_weapon, source_weapons, archive, compound, effects, hidden_body, rules } = source_parts_for(hd_dir, row, weapon.as_ref(), parts, &row2, &read).map_err(|e| e.to_string())?;
    // Resident Equipment: the superset body of every installed part variant, unless effects, layer
    // timelines, the Zombie surface or a torso bow depend on the exact selection.
    let present = parts::present(&read);
    let superset = (resident_enabled() && effects.is_empty()
        && !matches!(hd_dir, "zombie1" | "bloodraven" | "navi") && hd_dir != d2r_bestiary::page::SUICIDE_MINION_HD
        && hd_dir != arach_visibility::HD)
        .then(|| read_actor_definition_where(&entity, &|_, _| true))
        .and_then(|every| match every {
            Ok(mut every) => {
                every.models.retain(|model| parts::model_present(&model.logical_filename, &present));
                (every.skeleton == definition.skeleton && !every.models.is_empty()).then_some(every)
            }
            Err(e) => {
                println!("906 bestiary {entity_path}: resident parts withheld ({e})");
                None
            }
        });
    let timeline_path = archive.as_ref().and_then(|(path, _)| path.strip_suffix(".animations")).map(|path| format!("{path}.timelines"))
        .or_else(|| definition.skeleton.rsplit_once("/skeleton/")
            .map(|(owner, _)| format!("{owner}/animation/combined.timelines")));
    // bestiaryreuse BE6: the host layers each declared attachment changes on attach (act5barb / act5hire
    // fhm and ghm: hide 32, show 128), admitted before the body loads so a shown layer is not dropped.
    // The base is every loadable body model's own visibleLayers (the selected body and the resident superset).
    let base = definition.models.iter().chain(superset.iter().flat_map(|every| every.models.iter()))
        .fold(0, |mask, model| mask | model.visible_layers);
    let (attach_layers, attach_notes) = skills::reuse::attach::HostLayers::load(&entity, base,
        &rules.source.attachments(), &read, None);
    for n in &attach_notes {
        println!("906 bestiary {entity_path}: {n}");
    }
    let admitted = attach_layers.admitted();
    for model in &mut definition.models {
        model.visible_layers |= admitted;
    }
    let superset = superset.map(|mut every| {
        for model in &mut every.models {
            model.visible_layers |= admitted;
        }
        every
    });
    let mut layer_visibility = None;
    let timeline = match timeline_path {
        Some(path) if hd_dir == d2r_bestiary::page::SUICIDE_MINION_HD => {
            let source = read(&path).and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}")))?;
            let visibility = timed_fx::Visibility::load(&source).map_err(|e| format!("{path}: {e}"))?;
            for model in &mut definition.models {
                model.visible_layers |= visibility.admitted_layers();
            }
            layer_visibility = Some(visibility);
            Ok(timed_fx::Timelines::read(path, &source))
        }
        Some(path) if hd_dir == arach_visibility::HD => {
            let source = read(&path).and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}")))?;
            layer_visibility = Some(arach_visibility::load(&source, &mut definition)?);
            Ok(timed_fx::Timelines::read(path, &source))
        }
        Some(path) => timed_fx::Timelines::load(path, &read),
        None => Err((entity_path.clone(), "no source animation timeline path on actor".into())),
    };
    let scale = root_scale(&entity)?;
    let resolved_read = |path: &str| {
        if let Some((source_path, animation)) = &archive && path == source_path {
            return Ok(animation.clone());
        }
        read(path)
    };
    let mut src = ReadSource(&resolved_read);
    let mut clip_aliases = BTreeMap::new();
    let mut clip_failures = BTreeMap::new();
    let mut load_set = |definition: &ActorDefinition, variant: &str| -> Result<ActorSet, String> { let set = if let Some((_, state)) = &compound {
        let (mut clips, aliases, failures) = compound_clips(state, npc_animation_class(hd_dir, weapon.as_ref()), &read);
        clip_aliases = aliases;
        clip_failures = failures;
        // Keep the unit's own clips, including unbound fidgets, alongside its shared state clips.
        if let Some((path, animation)) = &archive {
            let mut reader = d2r_assets::gr2::Reader::new(animation).map_err(|e| format!("{path}: {e}"))?;
            let names = d2r_animation::decode::animation_names(&mut reader).map_err(|e| format!("{path}: {e}"))?;
            for name in names {
                if clips.iter().any(|(existing, _)| *existing == name) { continue; }
                match d2r_animation::decode::read_animation(&mut reader, &name) {
                    Ok(clip) => {
                        clip_failures.remove(&name);
                        clips.push((name, clip));
                    }
                    Err(e) => { clip_failures.insert(name, format!("{path}: {e}")); }
                }
            }
        }
        if clips.is_empty() {
            return Err(format!("{entity_path}: no compound clip decoded: {clip_failures:?}"));
        }
        ActorSet::load_preview(&mut src, &entity_path, &entity, variant, definition, 0, PreviewAnimation::Compound(clips))
    } else if let Some((animation_path, animation)) = &archive {
        let mut r = d2r_assets::gr2::Reader::new(animation).map_err(|e| format!("{animation_path}: {e:?}"))?;
        let names = d2r_animation::decode::animation_names(&mut r).map_err(|e| format!("{animation_path}: {e:?}"))?;
        let clips: Vec<&str> = names.iter().map(String::as_str).collect();
        ActorSet::load_preview(&mut src, &entity_path, &entity, variant, definition, 0, PreviewAnimation::Archive(animation_path, &clips))
    } else {
        ActorSet::load_preview(&mut src, &entity_path, &entity, variant, definition, 0, PreviewAnimation::Rest)
    };
    set.map_err(|e| format!("{entity_path}: {e:?}")) };
    let mut resident_body = false;
    let set = match superset.as_ref().map(|every| load_set(every, &format!("resident:{variant}"))) {
        Some(Ok(set)) if !set.preview_sources.meshes.is_empty() && set.preview_sources.meshes.len() == set.mesh_count() => {
            resident_body = true;
            set
        }
        other => {
            match other {
                Some(Ok(_)) => println!("906 bestiary {entity_path}: resident parts withheld (untagged superset meshes)"),
                Some(Err(e)) => println!("906 bestiary {entity_path}: resident parts withheld ({e})"),
                None => {}
            }
            load_set(&definition, &variant)?
        }
    };
    let effects = fx::PreparedEffects::load_with_helm(root, &effects, &set, hd_dir, &entity, &read)?;
    let (world0, mut caster_programs, mut hair_programs) = rig_visuals(root, hd_dir, &entity, &set, scale, limits)?;
    let mut note = String::new();
    if hidden_body && !resident_body {
        // The reference body casts no shadow and draws no hair; the selected attachments still do.
        caster_programs = None;
        hair_programs = None;
    }
    // bestiaryreuse BE6: the default gear, read before the rules move into the resident pool.
    let default_gear = DefaultGear::of(&rules, parts, helm);
    let fit_head = if helm == DefaultHelm::FitOnly { rules.default_head(parts) } else { None };
    // The pooled attachments and Block shields of a resident body, mounted once for every pick.
    let resident = resident_body.then(|| {
        let (items, shields) = resident_pool(&set, &entity, &definition, hd_dir, &rules, &read);
        Resident { rules, items, shields, weapon_key: None, prepared_device: None, hidden: Hidden::default(), class: npc_animation_class(hd_dir, weapon.as_ref()) }
    });
    let mut weapon_out = None;
    let mut selected_weapon = if weapon_cleared { None } else { weapon.or(default_weapon) };
    let mut mounted_weapon = None;
    // The classic hand choices for these two archers are mounted by their HD torso.
    let torso_bow = !parts.cleared("torso") && (hd_dir == "bloodraven" || hd_dir == "navi"
        && selected_weapon.as_ref().is_none_or(|(slot, code)| {
            (slot == "LH" && code == "lbw") || (slot == "TR" && code == "lit")
        }));
    if resident.is_some() {
        // Resident Equipment mounts from its pool below.
    } else if torso_bow {
        let class = if hd_dir == "navi" { WeaponClass::Hth } else { WeaponClass::Bow };
        match load_torso_bow(&entity, &definition, &set, class, &read) {
            Ok((variant, bow)) => {
                selected_weapon = Some(("TR".into(), variant));
                mounted_weapon = selected_weapon.clone();
                weapon_out = Some(bow);
            }
            Err(e) => note = format!("source bow not drawn: {e}"),
        }
    } else if let Some((slot, code)) = &selected_weapon {
        let part = match slot.as_str() {
            "RH" => "rhand",
            "LH" => "lhand",
            "SH" => "shield",
            _ => SOURCE_WEAPON_SLOTS.iter().find(|(key, _)| key == slot).map_or("", |(_, part)| part),
        };
        let r = (|| -> Result<Option<Weapon>, String> {
            if part.is_empty() {
                return Err(format!("component slot {slot} has no HD part"));
            }
            // A carried prop can be part of the skinned body. Its model is already in this rig.
            if definition.models.iter().any(|m| m.part == part && m.variant == *code)
                && !declares_attachment(&entity, part, code)
                && parts.get(part) == Some(code.as_str())
            {
                return Ok(None);
            }
            // A game nil (or classic bare-hands `bhn`, e.g. act5pow) without an attachment component is the slot's
            // authored empty: nothing mounts and no other hand's default replaces it.
            if (parts::nil_code(code) || code.eq_ignore_ascii_case("bhn")) && !declares_attachment(&entity, part, code) {
                return Ok(None);
            }
            let mount = if part == "lhand" {
                attachment_with_default(&entity, part, code, "L_weapon_attach")
            } else {
                attachment(&entity, part, code)
            }?;
            mount_attachment(&set, &read, mount)
        })();
        // monstats2 equips both hand components at once. A bare-hand choice that declares no HD
        // attachment at all (the corrupt rogue archers' RH "lit") leaves the weapon to the other
        // hand's installed default (their LHv "lbb" bow); the request key stays unchanged.
        // An authored `nil` the user picked is that slot's own choice, never the other hand's default.
        let r = match r {
            Err(e) if !declares_attachment(&entity, part, code) && !(code == "nil" && parts.get(part) == Some("nil"))
                => match other_hand_default(&set, &entity, &row2, slot, parts, &read) {
                Some(Ok((other_part, other_code, Some(w)))) => {
                    println!("906 bestiary view {hd_dir}: {slot} {code} is a bare hand; mounted the installed default {other_part} {other_code}");
                    Ok(Some((other_part, other_code, w)))
                }
                Some(Err(other)) => Err(format!("{e}; {other}")),
                _ => Err(e),
            },
            r => r.map(|w| w.map(|w| (part.to_owned(), code.clone(), w))),
        };
        match r {
            Ok(Some((mounted_part, mounted_code, mut w))) => {
                // A hand bow plays the state machine its owner assigns, as the torso bows above.
                if mounted_part == "lhand" && let Some(component) = bow_attachment(&entity, &mounted_part, &mounted_code) {
                    if let Err(e) = base_weapon_class(hd_dir, &read)
                        .and_then(|class| animate_bow(&mut w, &component, &definition, class, &read))
                    {
                        note = format!("bow {mounted_part} {mounted_code} animation withheld (source rest pose drawn): {e}");
                    }
                }
                let mounted_slot = match mounted_part.as_str() {
                    "rhand" => Some("RH"),
                    "lhand" => Some("LH"),
                    "shield" => Some("SH"),
                    other => SOURCE_WEAPON_SLOTS.iter().find(|(_, part)| *part == other).map(|(slot, _)| *slot),
                };
                mounted_weapon = mounted_slot.map(|slot| (slot.to_owned(), mounted_code));
                weapon_out = Some(w);
            }
            Ok(None) => weapon_out = None,
            Err(e) => note = format!("weapon {slot} {code} not drawn: {e}"),
        }
    }
    let (source_shields, mut shield) = block.filter(|_| resident.is_none())
        .map(|request| load_block_shields(request, &set, &entity, &read, hd_dir)).transpose()?.unwrap_or_default();
    // The shield slot's None or game nil clears the Block shield, with no default.
    if shield_cleared(parts) {
        shield = None;
    }
    // Attachments of the other explicitly chosen parts (a helm, the second hand, a shield outside
    // Block). The weapon's part stays with the weapon path above, the Block shield with Block,
    // and the source torso bow with its torso. A choice without an attachment is a body model.
    let weapon_parts: Vec<&str> = [selected_weapon.as_ref(), mounted_weapon.as_ref()].into_iter().flatten()
        .filter_map(|(slot, _)| parts::slot_part(slot)).collect();
    let mut extras = Vec::new();
    for (part, code) in parts.overrides.iter().filter(|_| resident.is_none()) {
        if code.is_empty() || weapon_parts.contains(&part.as_str()) || (part == "shield" && block.is_some())
            || (part == "torso" && torso_bow) || !declares_attachment(&entity, part, code)
        {
            continue;
        }
        match mount_part_attachment(&set, &entity, &definition, hd_dir, (part.as_str(), code.as_str()), &read) {
            Ok((item, withheld)) => {
                if let Some(withheld) = withheld {
                    note = if note.is_empty() { withheld } else { format!("{note}; {withheld}") };
                }
                if let Some(item) = item {
                    extras.push((part.clone(), code.clone(), item));
                }
            }
            Err(e) => {
                let failure = format!("{part} {code} attachment not drawn: {e}");
                note = if note.is_empty() { failure } else { format!("{note}; {failure}") };
            }
        }
    }
    // bestiaryreuse BE6: the monstats2 default helm, shield and other hand beside the weapon (act5barb1
    // HD fhm and LH axe, act3hire SH buc); a resident entry mounts them from its pool in
    // `Resident::apply`. The source torso bow keeps its own hands.
    let gear = if resident.is_none() { default_gear.mounts(block.is_some(), &weapon_parts) } else { Vec::new() };
    for (part, code) in gear.into_iter().filter(|(part, _)| !(torso_bow && matches!(*part, "rhand" | "lhand" | "shield"))) {
        match mount_part_attachment(&set, &entity, &definition, hd_dir, (part, code.as_str()), &read) {
            Ok((item, withheld)) => {
                if let Some(withheld) = withheld {
                    note = if note.is_empty() { withheld } else { format!("{note}; {withheld}") };
                }
                if let Some(item) = item { extras.push((part.to_owned(), code, item)); }
            }
            Err(e) => {
                let failure = format!("default {part} {code} not drawn: {e}");
                note = if note.is_empty() { failure } else { format!("{note}; {failure}") };
            }
        }
    }
    let neutral = clip_aliases.get("neutral").map_or("neutral", String::as_str).to_owned();
    let animation_path = compound.map(|(state, _)| state).or_else(|| archive.map(|(p, _)| p));
    let rest_pose = animation_path.is_none();
    let fallen_decals = timeline.as_ref().ok().map(|timeline| fx::fallen_decals::FallenDecals::load(&set, timeline, &read)).unwrap_or_default();
    let mut loaded = Loaded { zombie: None, ghost_prep: Default::default(), variant_pipeline: None, uploaded_views: None, caster_shared: None, first_drawn: false, inferno: None, appearance: None, set: Arc::new(set), scale, world0,
        clouds: HashMap::new(), stance: [0.; 3], caster_programs, hair_programs, effects,
        timeline, timed_effects: BTreeMap::new(), fallen_decals, layer_visibility, attach_layers, reported_models: Default::default(),
        rest_pose, entity_path, animation_path, clip_aliases, clip_failures, selected_weapon, mounted_weapon, source_weapons, weapon: weapon_out, shield, extras,
        body_hidden: hidden_body && resident.is_none(), resident: None, ring: None, source_shields, note, ms: 0. };
    // The framing of a resident entry stays with its first selection (or its default body when
    // that selection hides every part), so picks never move the camera.
    let mut bounds_hidden = Hidden::default();
    if let Some(mut resident) = resident {
        resident.apply_gear(&mut loaded, requested_weapon.clone(), block, parts, &default_gear);
        bounds_hidden = if resident.hidden.all {
            let default_parts = PartRequest { row2: parts.row2.clone(), overrides: BTreeMap::new() };
            let default_weapon = part_weapon(requested_weapon, &default_parts).0;
            Resident::visibility(&loaded.set, &resident.rules.select(default_weapon.as_ref(), &default_parts))
        } else {
            resident.hidden.clone()
        };
        loaded.resident = Some(resident);
    }
    let mut equipment: Vec<Option<&Weapon>> = [loaded.weapon.as_ref(), loaded.shield.as_ref().map(|(_, shield)| shield)].into_iter()
        .chain(loaded.extras.iter().map(|(_, _, item)| Some(item))).collect();
    // Sample exactly the equipped silhouette. Never publish this item in extras, apply
    // its layer changes, stage a draw or give the mounted effect a head transform.
    let temporary_head;
    if let Some(code) = fit_head {
        let item = if let Some(pool) = &loaded.resident {
            let entry = pool.items.get(&("head".into(), code.clone())).ok_or_else(|| format!("{hd_dir}: missing pooled head {code}"))?;
            entry.item.as_ref().map_err(Clone::clone)?.as_ref()
        } else {
            temporary_head = mount_part_attachment(&loaded.set, &entity, &definition, hd_dir, ("head", &code), &read)?.0;
            temporary_head.as_ref()
        }.ok_or_else(|| format!("{hd_dir}: missing camera reference head {code}"))?;
        // Both loaders append explicit choices first, then helm, shield and other hand.
        let explicit = loaded.extras.iter().take_while(|(part, _, _)| parts.overrides.contains_key(part)).count();
        equipment.insert(2 + explicit, Some(item));
        println!("906 bestiary {hd_dir} camera reference head {code} (bounds only)");
    }
    let (stance, clouds) = sample_bounds(hd_dir, &loaded.set, world0, &neutral, loaded.effects.as_ref(), loaded.layer_visibility.as_ref(), loaded.hair_programs.is_some(),
        &bounds_hidden, &equipment, &mut loaded.clip_failures)?;
    drop(equipment);
    loaded.stance = stance;
    loaded.clouds = clouds;
    loaded.ms = t.elapsed().as_secs_f64() * 1e3;
    Ok(loaded)
}

fn load_inferno(root: &Path, limits: &wgpu::Limits) -> Result<Loaded, String> {
    use d2r_render::map_actor::SORCERESS_ENTITY;
    use skills::inferno::{InfernoCast, InfernoResources};
    let start = Instant::now();
    let legacy = root.join(".local/extracted");
    let read = |rel: &str| d2r_assets::gamefiles::read_under(&legacy, rel).map_err(|e| format!("{rel}: {e}"));
    let cast = InfernoCast::load(&mut ReadSource(&read), &read)?;
    let set = cast.actor.clone();
    let entity = read(SORCERESS_ENTITY)?;
    let scale = root_scale(&entity)?;
    let (world0, caster_programs, hair_programs) = rig_visuals(root, "sorceress-inferno", &entity, &set, scale, limits)?;
    let mut clip_failures = BTreeMap::new();
    let (stance, mut clouds) = sample_bounds("sorceress-inferno", &set, world0, "hth_neutral",
        None, None, hair_programs.is_some(), &Hidden::default(), &[], &mut clip_failures)?;
    // Keep all three posed silhouettes inside the same opening-frame lens.
    let mut envelope = Vec::new();
    for bounds in clouds.values() {
        envelope.extend_from_slice(&bounds.envelope);
    }
    let resources = InfernoResources::load(root, &cast)?;
    let opening = cast.pose(resources.timeline(), 0.).0;
    let first = clouds.get_mut(opening).ok_or("Inferno opening pose unavailable")?;
    first.envelope = envelope;
    Ok(Loaded {
        zombie: None,
        ghost_prep: Default::default(),
        variant_pipeline: None,
        uploaded_views: None,
        caster_shared: None,
        first_drawn: false,
        appearance: None,
        inferno: Some(Arc::new(InfernoSource { cast, resources })), set, scale, world0, clouds, stance,
        caster_programs, hair_programs, effects: None, rest_pose: false, entity_path: SORCERESS_ENTITY.into(),
        timeline: Ok(timed_fx::Timelines::default()), timed_effects: BTreeMap::new(), fallen_decals: Default::default(), layer_visibility: None, attach_layers: Default::default(),
        reported_models: Default::default(),
        animation_path: Some(d2r_render::map_avatar::SORCERESS_TIMELINES.into()),
        clip_aliases: BTreeMap::from([("neutral".into(), "hth_neutral".into())]), clip_failures,
        selected_weapon: None, mounted_weapon: None, source_weapons: Vec::new(), weapon: None, shield: None, extras: Vec::new(), body_hidden: false, resident: None, ring: None,
        source_shields: Vec::new(), note: String::new(), ms: start.elapsed().as_secs_f64() * 1e3,
    })
}

fn rig_visuals(root: &Path, hd_dir: &str, entity: &[u8], set: &ActorSet,
    scale: [f32; 3], limits: &wgpu::Limits,
) -> Result<([f32; 16], Option<CasterPrograms>, Option<PreviewHairPrograms>), String> {
    let caster_programs = if shadow::actor_casts(entity) && !set.casters.is_empty() {
        set.shaders.as_ref().and_then(|shaders| match CasterPrograms::prepare(shaders, limits) {
            Ok(p) => Some(p),
            Err(e) => {
                println!("906 bestiary view {hd_dir}: original body caster withheld ({e})");
                None
            }
        })
    } else {
        None
    };
    let hair_programs = set.shaders.as_ref().filter(|_| !set.hair.is_empty()).and_then(|shaders| {
        let prepare = || -> Result<PreviewHairPrograms, String> {
            let hair = ActorHairPrograms::prepare(shaders, limits).map_err(|e| e.to_string())?;
            let quality = AoQuality::from_env().map_err(|e| e.to_string())?;
            let ao = (quality != AoQuality::Off).then(|| AssaoPrograms::prepare(root, limits, quality))
                .transpose().map_err(|e| e.to_string())?.map(Arc::new);
            Ok(PreviewHairPrograms { pipelines: None, hair, ao, quality })
        };
        match prepare() {
            Ok(programs) => Some(programs),
            Err(why) => {
                println!("906 bestiary view {hd_dir}: hair source programs withheld ({why})");
                None
            }
        }
    });
    // front three-quarter view: the model turned 30 degrees from facing the camera (the camera looks along +z)
    let a = (-90f32 + 30.).to_radians();
    let yaw = facing_yaw(set.root_rotation, MODEL_FORWARD, [a.cos(), 0., a.sin()]).map_err(|e| format!("{e:?}"))?;
    let w = actor_world(set.root_rotation, yaw, [0.; 3]).map_err(|e| format!("{e:?}"))?;
    let [sx, sy, sz] = scale;
    let world0 = if [sx, sy, sz].iter().all(|s| (s - 1.).abs() < 1e-6) { w } else { d2r_animation::multiply(&[sx, 0., 0., 0., 0., sy, 0., 0., 0., 0., sz, 0., 0., 0., 0., 1.], &w) };
    Ok((world0, caster_programs, hair_programs))
}

fn sample_bounds(hd_dir: &str, set: &ActorSet, world0: [f32; 16], neutral: &str,
    effects: Option<&fx::PreparedEffects>, visibility: Option<&timed_fx::Visibility>,
    hair: bool, hidden: &Hidden, equipment: &[Option<&Weapon>],
    clip_failures: &mut BTreeMap<String, String>,
) -> Result<([f32; 3], HashMap<String, Bounds>), String> {
    // Resident part variants outside the framed selection.
    let shown_mesh = |index: usize| !hidden.meshes.get(index).copied().unwrap_or(false);
    let clips: Vec<_> = set.clips().iter().map(|(name, _)| name.as_str()).collect();
    let attachment_positions: Vec<_> = equipment.iter().flatten().copied().map(|item| {
        let vertices: Vec<_> = item.models.raw20_vertex_streams().flat_map(|r| r.chunks_exact(20)).map(raw20_position).collect();
        (item, vertices)
    }).collect();
    let (first_clip, (raw, _)) = std::iter::once(neutral).chain(clips.iter().copied())
        .find_map(|name| set.skin(name, 0.).ok().map(|data| (name, data)))
        .ok_or_else(|| format!("{hd_dir}: no source pose for ground contact"))?;
    let start_layers = visibility.map(|v| v.mask(first_clip, 0.));
    let mut vertices: Vec<_> = raw.iter().enumerate()
        .filter(|(index, _)| shown_mesh(*index) && start_layers.is_none_or(|mask| set.preview_mesh_visible(*index, mask)))
        .flat_map(|(_, r)| r.chunks_exact(20))
        .map(|v| transform_point(raw20_position(v), &world0)).collect();
    if set.mesh_count() == 0 && let Some(effect) = effects {
        let pose = set.pose_matrices(first_clip, 0.).map_err(|e| e.to_string())?;
        effect_vertices(effect, &pose.skin, &world0, |point| vertices.push(point));
    }
    let stance = stance(&vertices).ok_or_else(|| format!("{hd_dir}: no ground contact geometry"))?;
    let head_socket = preview_head_socket(&set.bone_names());
    let inverse_world = sh::inverse(&world0).ok_or("singular preview actor transform")?;
    // Frame the visible geometry by keeping its extreme vertices over the clip in each of these directions.
    let dirs = fibonacci_dirs(CLOUD_DIRS);
    let mut clouds = HashMap::new();
    'clip: for c in &clips {
        let Ok(d) = set.duration(c) else { continue };
        let empty_extrema = || vec![(f32::MIN, [0.; 3]); dirs.len()];
        let mut best = empty_extrema();
        // The installed Knight Skill3 starts entirely below the paving and
        // rises into the standing pose. Frame its authored endpoint from the
        // beginning, keeping the original countdown, footprint and light.
        let rise = *c == "skill3" && matches!(hd_dir, "doomknight1" | "doomknight2" | "doomknight3");
        let reference_frame = if rise { BOUND_SAMPLES } else { 0 };
        let reference_time = if rise { (d - 1e-4).max(0.) } else { 0. };
        let mut pre_emergence = None;
        let mut pose_focus = stance;
        let mut head_joint = false;
        let mut light_head = PreviewHead::default();
        let mut body = None;
        let mut reference = Vec::new();
        let mut feet = Vec::new();
        let put = |v: [f32; 3], best: &mut Vec<(f32, [f32; 3])>| {
            if v.iter().all(|x| x.is_finite()) {
                for (b, n) in best.iter_mut().zip(&dirs) {
                    let s = v[0] * n[0] + v[1] * n[1] + v[2] * n[2];
                    if s > b.0 {
                        *b = (s, v);
                    }
                }
            }
        };
        for k in 0..BOUND_SAMPLES + usize::from(rise) {
            let at = if rise && k == reference_frame {
                pre_emergence = Some(std::mem::replace(&mut best, empty_extrema()));
                reference_time
            } else {
                d * k as f32 / BOUND_SAMPLES as f32
            };
            let raw = match set.skin(c, at) {
                Ok((raw, _)) => raw,
                Err(e) => {
                    clip_failures.insert(c.to_string(), format!("pose at {at:.4}s: {e}"));
                    continue 'clip;
                }
            };
            let layers = visibility.map(|v| v.mask(c, at));
            let shown = raw.iter().enumerate()
                .filter(|(index, _)| shown_mesh(*index) && layers.is_none_or(|mask| set.preview_mesh_visible(*index, mask)));
            if k == 0 {
                let vertices: Vec<_> = shown.clone().flat_map(|(_, r)| r.chunks_exact(20))
                    .map(|v| transform_point(raw20_position(v), &world0)).collect();
                let planted = self::stance(&vertices).unwrap_or(stance);
                feet = footprint(&vertices, planted);
                for point in &mut feet {
                    point[0] += planted[0] - stance[0];
                    point[1] += planted[2] - stance[2];
                }
            }
            for (_, r) in shown {
                for v in r.chunks_exact(20) {
                    put(transform_point(raw20_position(v), &world0), &mut best);
                }
            }
            let pose = (!attachment_positions.is_empty() || effects.is_some() || hair || k == 0 || k == reference_frame)
                .then(|| set.pose_matrices(c, at).ok()).flatten();
            if let Some(pose) = pose.as_ref().filter(|_| hair) {
                hair_vertices(set, &pose.skin, &world0, &hidden.hair, |point| put(point, &mut best));
            }
            if let Some(effect) = effects {
                let Some(pose) = &pose else {
                    clip_failures.insert(c.to_string(), format!("effect context pose unavailable at {at:.4}s"));
                    continue 'clip;
                };
                effect_vertices(effect, &pose.skin, &world0, |point| put(point, &mut best));
            }
            if k == 0 || k == reference_frame {
                let head = head_socket.and_then(|i| pose.as_ref()?.world.get(i)).map(|head| {
                    transform_point([head[12], head[13], head[14]], &world0)
                }).filter(|p| p.iter().all(|v| v.is_finite()));
                let focus = head.unwrap_or_else(|| upper_body_focus(
                    best.iter().filter(|b| b.0 > f32::MIN).map(|b| b.1), stance));
                if k == 0 {
                    let local_focus = transform_point(focus, &inverse_world);
                    light_head = preview_head_track(local_focus, head_socket.filter(|_| head.is_some()),
                        pose.as_ref().map_or(&[], |pose| pose.world.as_slice()));
                }
                if k == reference_frame {
                    head_joint = head.is_some();
                    pose_focus = focus;
                }
            }
            if let Some(pose) = &pose {
                for (item, vertices) in &attachment_positions {
                    if let Some(socket) = pose.world.get(item.socket) {
                        let world = d2r_animation::multiply(&d2r_animation::multiply(&item.local, socket), &world0);
                        if let Some(bow) = &item.animation && let Some((item_clip, t)) = bow.sample(c, at) {
                            for (_, rows) in bow.rig.rows(&item_clip, t)? {
                                for row in rows.chunks_exact(20) {
                                    put(transform_point(raw20_position(row), &world), &mut best);
                                }
                            }
                        } else {
                            for &p in vertices {
                                put(transform_point(p, &world), &mut best);
                            }
                        }
                    }
                }
            }
            if k == reference_frame {
                reference.extend(best.iter().filter(|b| b.0 > f32::MIN).map(|b| b.1));
                reference.dedup();
                body = body_axis(set, &raw, |index| shown_mesh(index) && layers.is_none_or(|mask| set.preview_mesh_visible(index, mask)), &world0);
            }
        }
        let mut cloud: Vec<[f32; 3]> = best.into_iter().filter(|b| b.0 > f32::MIN).map(|b| b.1).collect();
        if let Some(previous) = pre_emergence {
            cloud.extend(previous.into_iter().filter(|b| b.0 > f32::MIN && b.1[1] >= stance[1]).map(|b| b.1));
        }
        cloud.dedup();
        if !cloud.is_empty() {
            clouds.insert(c.to_string(), Bounds { envelope: cloud, reference, feet, focus: pose_focus, body, head_joint, light_head, reference_time });
        }
    }
    Ok((stance, clouds))
}

/// Area-weighted median of the visible skinned triangles, per axis. Half of the posed
/// surface lies on each side of it, so a long tail or a spread wing barely moves it.
fn body_axis(set: &ActorSet, raw: &[Vec<u8>], visible: impl Fn(usize) -> bool, world: &[f32; 16]) -> Option<[f32; 3]> {
    let mut samples: Vec<([f32; 3], f32)> = Vec::new();
    for (index, rows) in raw.iter().enumerate().filter(|(index, _)| visible(*index)) {
        let Some(indices) = set.mesh_indices(index) else { continue };
        let points: Vec<_> = rows.chunks_exact(20).map(|v| Vec3::from_array(transform_point(raw20_position(v), world))).collect();
        for triangle in indices.chunks_exact(3) {
            let corner = |i: usize| points.get(triangle[i] as usize).copied();
            let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) else { continue };
            let area = 0.5 * (b - a).cross(c - a).length();
            let centroid = (a + b + c) / 3.;
            if area > 0. && area.is_finite() && centroid.is_finite() {
                samples.push((centroid.to_array(), area));
            }
        }
    }
    let total: f32 = samples.iter().map(|s| s.1).sum();
    if !(total > 0.) { return None; }
    let mut axis = [0.; 3];
    for (i, value) in axis.iter_mut().enumerate() {
        samples.sort_by(|a, b| a.0[i].total_cmp(&b.0[i]));
        let mut sum = 0.;
        *value = samples.iter().find(|s| { sum += s.1; sum >= total * 0.5 }).map_or(samples[samples.len() - 1].0[i], |s| s.0[i]);
    }
    Some(axis)
}

fn effect_vertices(effect: &fx::PreparedEffects, skin: &[[f32; 16]], world: &[f32; 16], mut visit: impl FnMut([f32; 3])) {
    let mut vertices = Vec::new();
    for part in effect.parts.iter() {
        part.posed(skin, world, &mut vertices);
        for &(point, _) in &vertices {
            visit(point);
        }
    }
}

/// `hidden`: resident hair meshes outside the framed selection (parallel to `actor.hair`).
fn hair_vertices(actor: &ActorSet, skin: &[[f32; 16]], world: &[f32; 16], hidden: &[bool], mut visit: impl FnMut([f32; 3])) {
    for (_, mesh) in actor.hair.iter().enumerate().filter(|(index, _)| !hidden.get(*index).copied().unwrap_or(false)) {
        for row in mesh.raw28.chunks_exact(28) {
            let point = raw20_position(row);
            let mut posed = [0.; 3];
            for k in 0..4 {
                let weight = f32::from(row[8 + k]) / 255.;
                if weight == 0. { continue; }
                let Some(matrix) = mesh.palette.get(usize::from(row[12 + k])).and_then(|&i| skin.get(i as usize)) else {
                    continue;
                };
                let transformed = transform_point(point, matrix);
                for axis in 0..3 { posed[axis] += weight * transformed[axis]; }
            }
            visit(transform_point(posed, world));
        }
    }
}

fn preview_head_track(focus: [f32; 3], named: Option<usize>, bones: &[[f32; 16]]) -> PreviewHead {
    if let Some(joint) = named {
        return PreviewHead { joint: Some(joint), offset: [0.; 3] };
    }
    // For a headless rig, attach the equivalent upper-body point to its
    // nearest posed joint so it follows motion and does not jump on a loop.
    let distance = |bone: &[f32; 16]| (0..3).map(|i| (focus[i] - bone[12 + i]).powi(2)).sum::<f32>();
    bones.iter().enumerate().min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
        .and_then(|(joint, matrix)| Some(PreviewHead {
            joint: Some(joint), offset: transform_point(focus, &sh::inverse(matrix)?),
        }))
        .unwrap_or(PreviewHead { joint: None, offset: focus })
}

fn upper_body_focus(points: impl Iterator<Item = [f32; 3]> + Clone, fallback: [f32; 3]) -> [f32; 3] {
    let bounds = |a, point| union(a, (point, point));
    let empty = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    let (lo, hi) = points.clone().fold(empty, bounds);
    if !lo[1].is_finite() { return fallback; }
    let upper = lo[1] + (hi[1] - lo[1]) * 0.6;
    let (lo, hi) = points.filter(|p| p[1] >= upper).fold(empty, bounds);
    std::array::from_fn(|i| (lo[i] + hi[i]) * 0.5)
}

fn preview_head_socket(names: &[&str]) -> Option<usize> {
    names.iter().enumerate().filter_map(|(index, name)| {
        let name = name.to_ascii_lowercase();
        let rank = match name.as_str() {
            // Installed standard rigs use head, Fallen uses a bind joint, and the bosses use a main joint.
            "head" | "head_bind_jnt" | "head_main_00_m_jnt" | "head_m_jnt" => 0,
            "head_01_bind_jnt" | "head_main_01_m_jnt" => 1,
            // On the Megademon rig both eyes and the jaw are children of this joint.
            "demonneck_neck2" => 1,
            _ if name.starts_with("bip") && name.rsplit(|c: char| !c.is_ascii_alphanumeric()).next() == Some("head") => 1,
            _ => return None,
        };
        Some((rank, index))
    }).min().map(|(_, index)| index)
}

fn source_flying(catalogue: &d2r_ui::bestiary::Catalogue, id: &str) -> bool {
    let monstats = &catalogue.tables.monstats;
    monstats.find("Id", id).is_some_and(|row| monstats.get(row, "flying") == "1")
}

/// The original flying rigs are posed above a ground-level unit origin, as in
/// gameplay. Align that origin to the stage without removing the source height
/// or adding an offset based on the current pose. Grounded units retain their
/// neutral contact plane even when another clip goes below it.
fn model_stance(mut neutral: [f32; 3], flying: bool) -> [f32; 3] {
    if flying {
        neutral[1] = 0.;
    }
    neutral
}

fn stance(vertices: &[[f32; 3]]) -> Option<[f32; 3]> {
    let finite = vertices.iter().filter(|v| v.iter().all(|x| x.is_finite()));
    let (low, high) = finite.clone().map(|v| v[1]).fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| (lo.min(y), hi.max(y)));
    if !low.is_finite() {
        return None;
    }
    // Measure the footprint from near-floor vertices, including the planted feet or leg tips.
    // A band includes the opposing contact when the feet rest at slightly different heights.
    let edge = low + (high - low) * 0.025;
    let (lo, hi) = finite.filter(|v| v[1] <= edge).fold(([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]), |(lo, hi), v| {
        ([lo[0].min(v[0]), lo[1].min(v[2])], [hi[0].max(v[0]), hi[1].max(v[2])])
    });
    Some([(lo[0] + hi[0]) * 0.5, low, (lo[1] + hi[1]) * 0.5])
}

fn footprint(vertices: &[[f32; 3]], stance: [f32; 3]) -> Vec<[f32; 2]> {
    foot_contacts(vertices, stance).map(|v| [v[0] - stance[0], v[2] - stance[2]]).collect()
}

fn foot_contacts(vertices: &[[f32; 3]], stance: [f32; 3]) -> impl Iterator<Item = [f32; 3]> + '_ {
    let high = vertices.iter().map(|v| v[1]).fold(stance[1], f32::max);
    let edge = stance[1] + (high - stance[1]) * 0.025;
    let points: Vec<_> = vertices.iter().copied().filter(|v| v[1] <= edge).collect();
    (0..8).filter_map(move |i| {
        let (sin, cos) = (i as f32 * std::f32::consts::TAU / 8.).sin_cos();
        let dot = |v: [f32; 3]| (v[0] - stance[0]) * cos + (v[2] - stance[2]) * sin;
        points.iter().copied().max_by(|a, b| dot(*a).total_cmp(&dot(*b)))
    })
}

type ChaosSite = ([f32; 3], Option<curse_target::Placement>);

fn practice_receiver_stage(act: Option<u8>, stage: StageKind) -> bool {
    act.is_none() && matches!(stage, StageKind::Stone | StageKind::Chaos)
}

#[cfg(test)]
#[test]
fn only_local_practice_stages_show_the_receiver() {
    for stage in [StageKind::Stone, StageKind::Chaos, StageKind::Camp, StageKind::Off] {
        for act in 1..=5 { assert!(!practice_receiver_stage(Some(act), stage)); }
        assert_eq!(practice_receiver_stage(None, stage), matches!(stage, StageKind::Stone | StageKind::Chaos));
    }
}

fn chaos_site(
    floor: &crate::bestiary_chaos::WalkableFloor,
    star: [f32; 3],
    feet: &[[f32; 2]],
    receiver: Option<(&curse_target::Receiver, impl Fn([f32; 3]) -> Result<curse_target::Placement, String>)>,
) -> Result<ChaosSite, String> {
    let Some((receiver, locate)) = receiver else {
        let (caster, ()) = floor.nearest_site(star, feet, |_| Ok(Some(())))?
            .ok_or("The actor footprint does not fit the original Sanctuary platform.")?;
        return Ok((caster, None));
    };
    let nominal = locate(star)?;
    let target_feet = receiver.planted_offsets(nominal);
    // Keep the original gap and aim. Shift the pair as a whole until both
    // footprints have solid paving under the sampled contact vertices.
    let midpoint_bias = [0, 2].map(|i| (nominal.position[i] - star[i]) * 0.5);
    let preferred = [star[0] - midpoint_bias[0], star[1], star[2] - midpoint_bias[1]];
    let (caster, target) = floor.nearest_site(preferred, feet, |caster| {
        let target = locate(caster)?;
        Ok(target.on_floor(&target_feet, |xz| floor.height(xz), Some(0.25)))
    })?.ok_or("The caster and Skeleton footprints do not both fit the original Sanctuary platform.")?;
    Ok((caster, Some(target)))
}

#[cfg(test)]
fn orbit_envelope(vertices: &[[f32; 3]], pivot: [f32; 3]) -> Vec<[f32; 3]> {
    // Circumscribed octagons retain the radius of the full animated body and attachment at every yaw.
    // This keeps the crop stable as the camera orbits the actor.
    let step = std::f32::consts::TAU / 8.;
    let expand = 1. / (step * 0.5).cos();
    vertices.iter().flat_map(|p| {
        let r = (p[0] - pivot[0]).hypot(p[2] - pivot[2]) * expand;
        (0..8).map(move |i| {
            let (s, c) = (i as f32 * step).sin_cos();
            [pivot[0] + r * c, p[1], pivot[2] + r * s]
        })
    }).collect()
}

/// Root scale of the entity's `UnitRootComponent` entity per axis (1 when absent): the rule of the monster
/// loader (map_cows).
fn root_scale(entity: &[u8]) -> Result<[f32; 3], String> {
    let def: serde_json::Value = serde_json::from_slice(entity).map_err(|e| e.to_string())?;
    for e in def["entities"].as_array().into_iter().flatten() {
        let comps: Vec<&serde_json::Value> = e["components"].as_array().into_iter().flatten().collect();
        if !comps.iter().any(|c| c["type"] == "UnitRootComponent") {
            continue;
        }
        let Some(t) = comps.iter().find(|c| c["type"] == "TransformDefinitionComponent") else { return Ok([1.0; 3]) };
        return Ok(["x", "y", "z"].map(|k| t["scale"][k].as_f64().unwrap_or(1.0) as f32));
    }
    Ok([1.0; 3])
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn transform_point(p: [f32; 3], m: &[f32; 16]) -> [f32; 3] {
    std::array::from_fn(|i| p[0] * m[i] + p[1] * m[4 + i] + p[2] * m[8 + i] + m[12 + i])
}

/// One vertex of the skinned raw20 stream (map_actor's encoder): xyz as SNORM16 of a mesh-wide scale
/// exp2(13 w), w the SNORM16 after them.
fn raw20_position(v: &[u8]) -> [f32; 3] {
    let i = |o: usize| i16::from_le_bytes([v[o], v[o + 1]]) as f32 / 32767.;
    let k = (13. * i(6)).exp2();
    [i(0) * k, i(2) * k, i(4) * k]
}

/// `n` unit directions spread over the sphere (Fibonacci lattice).
fn fibonacci_dirs(n: usize) -> Vec<[f32; 3]> {
    let g = std::f32::consts::PI * (3. - 5f32.sqrt());
    (0..n)
        .map(|k| {
            let y = 1. - 2. * (k as f32 + 0.5) / n as f32;
            let r = (1. - y * y).max(0.).sqrt();
            let a = g * k as f32;
            [r * a.cos(), y, r * a.sin()]
        })
        .collect()
}

fn union(a: ([f32; 3], [f32; 3]), b: ([f32; 3], [f32; 3])) -> ([f32; 3], [f32; 3]) {
    (std::array::from_fn(|i| a.0[i].min(b.0[i])), std::array::from_fn(|i| a.1[i].max(b.1[i])))
}

/// The 64-byte P block of STAGE_COMMON.
fn stage_params(uv: &[f32; 4], flags: [f32; 4], sd: StageDraw, target: (u32, u32)) -> Vec<u8> {
    let v = [uv[0], uv[1], uv[2], uv[3], flags[0], flags[1], flags[2], flags[3], sd.crop_uv[0], sd.crop_uv[1], sd.crop_uv[2], sd.crop_uv[3], target.0 as f32, target.1 as f32, sd.stage_size.0 as f32, sd.stage_size.1 as f32];
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Unit nearer than the seeded stage depth: exact with Depth32Float (the seed is the stored value); with
/// Depth24Plus the seed is rounded to 24 bits, so a small margin (AUTHORED).
fn depth_eps() -> f32 {
    if scene_depth_format() == wgpu::TextureFormat::Depth24Plus { 1e-7 } else { 0. }
}

fn translate(m: &[f32; 16], at: [f32; 3]) -> [f32; 16] {
    let mut o = *m;
    o[12] += at[0];
    o[13] += at[1];
    o[14] += at[2];
    o
}

#[cfg(test)]
pub(super) fn local_preview_camera(fit: &OrbitFit<'_>, w: u32, h: u32, yaw: f32, tilt_deg: f32, zoom: f32) -> Option<([f32; 16], [f32; 16])> {
    framed_preview_camera(fit, FocusCrop::Head, w, h, yaw, tilt_deg, zoom)
}

fn preview_composition(
    origin: [f32; 3],
    caster_head: [f32; 3],
    receiver_head: Option<[f32; 3]>,
    reference: &[[f32; 3]],
) -> ([f32; 3], FocusCrop<'_>) {
    let head = add(origin, caster_head);
    // Both points are sampled from the real first poses. The cast animation
    // and the dummy's reaction do not move the camera's orbit anchor.
    match receiver_head {
        Some(other) => (std::array::from_fn(|i| (head[i] + other[i]) * 0.5), FocusCrop::Pair),
        None => (head, FocusCrop::Body(reference)),
    }
}

#[derive(Clone, Copy, PartialEq)]
struct OrbitLensKey {
    serial: u64,
    backdrop: StageKind,
    extent: (u32, u32),
    origin: [f32; 3],
    strip: f32,
    fit_epoch: u64,
}

/// Live scenes keep one lens and radius for the selected clip. Only explicit
/// zoom shifts a solo pivot, from the opening silhouette centre to the head.
#[derive(Clone, Copy)]
struct OrbitLens {
    body: [f32; 3],
    head: [f32; 3],
    distance: f32,
    focal: [f32; 2],
}

/// The paired showcase keeps the established angle-dependent fit around the
/// two-head midpoint, including at shallow angles and deliberate close zoom.
fn targeted_preview_camera(fit: &OrbitFit<'_>, w: u32, h: u32, yaw: f32, tilt_deg: f32, zoom: f32) -> Option<([f32; 16], [f32; 16])> {
    let focus = std::array::from_fn::<_, 3, _>(|i| fit.stance[i] + fit.focus[i] - fit.origin[i]);
    let radius = fit.envelope.iter().map(|p| (0..3).map(|i| (p[i] - focus[i]).abs()).sum::<f32>())
        .fold(0.5, f32::max);
    let mut half = 1.6 * radius / fit.strip.max(0.2);
    let p11 = 1. / 15f32.to_radians().tan();
    let projection = [p11 * h as f32 / w as f32, 0., 0., 0., 0., p11, 0., 0., 0., 0., 0., 1., 0., 0., 0.01, 0.];
    let mut level = LevelMeta { half, view: [0.; 16], projection, width: w, height: h,
        colour: String::new(), depth: String::new(), frames_waited: 0, key: None, settled: true };
    for step in 0..=6 {
        let pose = OrbitCamera { yaw, half, tilt_deg, focus: fit.focus };
        level.view = orbit_camera(fit.stance, pose, p11).view();
        level.half = half;
        if step == 6 || fit.fits_crop(&level, FocusCrop::Pair, tilt_deg, PREVIEW_ZOOM_MIN) {
            return Some((level.view, fit.crop(&level, FocusCrop::Pair, tilt_deg, zoom)?.projection(&projection)));
        }
        half *= std::f32::consts::SQRT_2;
    }
    None
}

impl OrbitLens {
    /// `axis`: the body centre of the reference pose ([`body_axis`]), relative to
    /// `fit.origin`. With it the orbit turns about the body instead of the silhouette box,
    /// and headless rigs keep zoom aimed at upper-body height on the same vertical axis.
    fn new(fit: &OrbitFit<'_>, composition: FocusCrop<'_>, w: u32, h: u32, axis: Option<[f32; 3]>, head_joint: bool) -> Option<Self> {
        let mut head = add(fit.stance, fit.focus);
        let reference = match composition {
            FocusCrop::Body(reference) => reference,
            _ => &[],
        };
        let mut body = head;
        if let Some((first, rest)) = reference.split_first() {
            let (lo, hi) = rest.iter().fold((*first, *first), |bounds, &p| union(bounds, (p, p)));
            body = std::array::from_fn(|i| fit.origin[i] + (lo[i] + hi[i]) * 0.5);
        }
        let axis = axis.filter(|_| !reference.is_empty()).map(|axis| add(fit.origin, axis));
        if let Some(axis) = axis {
            body = [axis[0], body[1], axis[2]];
            if !head_joint {
                head = [axis[0], head[1], axis[2]];
            }
        }
        // The widest zoom keeps the top ray below the horizon, even at the
        // shallow limit. A longer lens permits the same opening model scale.
        let p11 = if fit.floor_only {
            let half = 0.5 * (STAGE_PITCH_DEG + PREVIEW_TILT_DEG[0]);
            1. / (PREVIEW_ZOOM_MIN * half.to_radians().tan())
        } else {
            1. / 15f32.to_radians().tan()
        };
        let focal = [p11 * h as f32 / w as f32, p11];
        let distance_for = |pivot: [f32; 3]| {
            fit.envelope.iter().map(|p| {
                let [x, y, z] = std::array::from_fn(|i| fit.origin[i] + p[i] - pivot[i]);
                let horizontal = x.hypot(z);
                let radius = horizontal.hypot(y);
                // Any rotation can put a point this far in front of the
                // pivot. Vertical extent also includes overhead views.
                radius + (focal[0] * horizontal / fit.strip.max(0.05))
                    .max(focal[1] * radius) / fit.fill
            }).fold(0.5, f32::max)
        };
        let mut lens = Self { body, head, distance: distance_for(body), focal };
        // Solve the centred opening composition in world space. The depth of
        // each point stays fixed during this right/up correction.
        for _ in 0..4 {
            if reference.is_empty() { break; }
            let (view, projection) = lens.camera(0., 0., 1.);
            let (x, y, _, _) = projected_fill(reference, fit.origin, &view, &projection, fit.strip)?;
            let offset = [x * lens.distance / lens.focal[0], y * lens.distance / lens.focal[1]];
            if axis.is_some() {
                // Keep the pivot on the body's vertical axis. Only the height
                // is solved, so every heading turns about the same body line.
                lens.body[1] += offset[1] / view[5].max(0.05);
            } else {
                for i in 0..3 {
                    lens.body[i] += view[4 * i] * offset[0] + view[4 * i + 1] * offset[1];
                }
            }
            lens.distance = distance_for(lens.body);
        }
        (lens.distance.is_finite() && lens.focal.iter().all(|v| v.is_finite())).then_some(lens)
    }

    fn clamp_zoom(zoom: f32) -> f32 {
        if zoom.is_finite() {
            zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX)
        } else {
            1.
        }
    }

    fn clamp_tilt(tilt_deg: f32) -> f32 {
        if tilt_deg.is_finite() {
            tilt_deg.clamp(PREVIEW_TILT_DEG[0], PREVIEW_TILT_DEG[1])
        } else {
            0.
        }
    }

    fn pivot(self, zoom: f32) -> [f32; 3] {
        let zoom = Self::clamp_zoom(zoom);
        let t = zoom.log2().clamp(0., 1.);
        let t = t * t * (3. - 2. * t);
        std::array::from_fn(|i| self.body[i] + (self.head[i] - self.body[i]) * t)
    }

    fn camera(self, yaw: f32, tilt_deg: f32, zoom: f32) -> ([f32; 16], [f32; 16]) {
        let zoom = Self::clamp_zoom(zoom);
        let tilt_deg = Self::clamp_tilt(tilt_deg);
        let yaw = if yaw.is_finite() { yaw.rem_euclid(std::f32::consts::TAU) } else { 0. };
        let pivot = self.pivot(zoom);
        let (pitch_s, pitch_c) = (STAGE_PITCH_DEG + tilt_deg).to_radians().sin_cos();
        let (yaw_s, yaw_c) = yaw.sin_cos();
        let direction = [-yaw_s * pitch_c, -pitch_s, yaw_c * pitch_c];
        let eye = std::array::from_fn(|i| pivot[i] - direction[i] * self.distance);
        let view = d2r_render::map_viewer::look_to_original(eye, direction);
        let [p00, p11] = self.focal.map(|value| value * zoom);
        let projection = [p00, 0., 0., 0., 0., p11, 0., 0., 0., 0., 0., 1., 0., 0., 0.01, 0.];
        (view, projection)
    }
}

#[cfg(test)]
fn framed_preview_camera(fit: &OrbitFit<'_>, composition: FocusCrop<'_>, w: u32, h: u32, yaw: f32, tilt_deg: f32, zoom: f32) -> Option<([f32; 16], [f32; 16])> {
    if matches!(composition, FocusCrop::Pair) {
        targeted_preview_camera(fit, w, h, yaw, tilt_deg, zoom)
    } else {
        Some(OrbitLens::new(fit, composition, w, h, None, true)?.camera(yaw, tilt_deg, zoom))
    }
}

fn preview_tilt_from_view(view: &[f32; 16]) -> f32 {
    (-view[6]).atan2(view[2].hypot(view[10])).to_degrees() - STAGE_PITCH_DEG
}

/// Fit world-space effect bounds with the existing lens, including the Stone floor's
/// downward ray limit. Extending along the optical centre ray preserves the framing.
fn projectile_distance_scale(points: &[[f32; 3]], head: [f32; 3], view: &[f32; 16], projection: &[f32; 16], strip: f32) -> Option<f32> {
    const EFFECT_FILL: f32 = 0.94;
    let anchor = camera_ray_anchor(head, view, projection);
    if anchor[2] <= 0. { return None; }
    let mut scale = 1.;
    for &point in points {
        let p = transform_point(point, view);
        let [dx, dy, dz] = std::array::from_fn(|i| p[i] - anchor[i]);
        let x = projection[0] * dx + projection[8] * dz;
        let y = projection[5] * dy + projection[9] * dz;
        let depth = (x.abs() / (EFFECT_FILL * strip)).max(y.abs() / EFFECT_FILL).max(2. * projection[14]);
        let needed = (depth - dz) / anchor[2];
        if !needed.is_finite() { return None; }
        scale = f32::max(scale, needed);
    }
    Some(scale)
}

fn camera_ray_anchor(head: [f32; 3], view: &[f32; 16], projection: &[f32; 16]) -> [f32; 3] {
    let depth = transform_point(head, view)[2];
    [-projection[8] / projection[0] * depth, -projection[9] / projection[5] * depth, depth]
}

fn extend_orbit(view: &mut [f32; 16], projection: &[f32; 16], head: [f32; 3], scale: f32) {
    let anchor = camera_ray_anchor(head, view, projection);
    for i in 0..3 {
        view[12 + i] += anchor[i] * (scale - 1.);
    }
}

/// Look along +z at 12 degrees down for every monster. Centre the selected clip's projected
/// bounds in the visible strip and scale the larger dimension to `FILL`. Start outside
/// the bounding sphere with a 30-degree field of view. Narrow it over three steps while
/// moving the eye to keep the projection symmetric. Use the scene's reversed infinite depth.
/// `strip_w`: the visible share of the target width; `aspect`: the target's. Returns view, projection and the
/// fill reached (with true when the width limits).
pub fn camera(pts: &[[f32; 3]], o: [f32; 3], strip_w: f32, aspect: f32) -> ([f32; 16], [f32; 16], Option<(f32, bool)>) {
    let b = pts.iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |a, p| union(a, (add(*p, o), add(*p, o))));
    let (lo, hi) = b;
    let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let r = (0..3).map(|i| (hi[i] - lo[i]) * 0.5).map(|x| x * x).sum::<f32>().sqrt().max(1e-3);
    let pitch = STAGE_PITCH_DEG.to_radians();
    let fwd = [0., -pitch.sin(), pitch.cos()];
    let dist = r / 15f32.to_radians().sin();
    let mut eye = [c[0] - fwd[0] * dist, c[1] - fwd[1] * dist, c[2] - fwd[2] * dist];
    let near = ((dist - r) * 0.5).max(1e-3);
    let mut p11 = 1. / 15f32.to_radians().tan();
    let proj = |p11: f32| [p11 / aspect.max(0.1), 0., 0., 0., 0., p11, 0., 0., 0., 0., 0., 1., 0., 0., near, 0.];
    for _ in 0..3 {
        let view = d2r_render::map_viewer::look_to_original(eye, fwd);
        let p = proj(p11);
        let Some((cx, cy, fill, _)) = projected_fill(pts, o, &view, &p, strip_w) else { break };
        // centre: the NDC offset at the bounds centre's view depth, along the view's x and y axes
        let zc = c[0] * view[2] + c[1] * view[6] + c[2] * view[10] + view[14];
        let (dx, dy) = (cx * zc / p[0], cy * zc / p[5]);
        for i in 0..3 {
            eye[i] += view[i * 4] * dx + view[i * 4 + 1] * dy;
        }
        p11 *= FILL / fill.max(1e-3);
    }
    let view = d2r_render::map_viewer::look_to_original(eye, fwd);
    let p = proj(p11);
    let reached = projected_fill(pts, o, &view, &p, strip_w).map(|(_, _, f, wide)| (f, wide));
    (view, p, reached)
}

/// slice 6b: shared by the seed pass and the composite, so both read the same stage depth texel per target
/// pixel. P: uv = the composited range of the target, flags = (sRGB target, exposure, stage on, depth epsilon),
/// crop = stage texture range of the target, size = (target w, h, stage w, h).
const STAGE_COMMON: &str = r#"
struct P { uv: vec4<f32>, flags: vec4<f32>, crop: vec4<f32>, size: vec4<f32> };
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(5) var sdepth: texture_2d<f32>;
fn stage_depth(tp: vec2<i32>) -> f32 {
    let suv = p.crop.xy + (vec2<f32>(tp) + vec2<f32>(0.5)) / p.size.xy * (p.crop.zw - p.crop.xy);
    let sp = vec2<i32>(floor(suv * p.size.zw));
    if (sp.x < 0 || sp.y < 0 || sp.x >= i32(p.size.z) || sp.y >= i32(p.size.w)) {
        return 0.0;
    }
    return textureLoad(sdepth, sp, 0).r;
}
"#;

const SEED: &str = r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(q.x * 2.0 - 1.0, 1.0 - q.y * 2.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) q: vec4<f32>) -> @builtin(frag_depth) f32 {
    return stage_depth(vec2<i32>(q.xy));
}
"#;

const SHADER: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(3) var mdepth: texture_depth_2d;
@group(0) @binding(4) var scol: texture_2d<f32>;
struct Shadow { screen_to_world: mat4x4<f32>, world_to_shadow: mat4x4<f32>, platform: vec4<f32> };
@group(0) @binding(6) var<uniform> sh: Shadow;
@group(0) @binding(7) var key_depth: texture_depth_2d;
@group(0) @binding(8) var key_compare: sampler_comparison;
@group(0) @binding(9) var key_off: texture_2d<f32>;
@group(0) @binding(10) var hair_reveal: texture_2d<f32>;
@group(0) @binding(11) var effect_transmission: texture_2d<f32>;
@group(0) @binding(12) var ghost_reveal: texture_2d<f32>;
@group(0) @binding(13) var layered_transmission: texture_2d<f32>;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(q.x * 2.0 - 1.0, 1.0 - q.y * 2.0, 0.0, 1.0);
    o.uv = p.uv.xy + (p.uv.zw - p.uv.xy) * q;
    return o;
}
fn aces(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}
// The stage is a captured display image. Its inverse under the preview's own tone curve
// round-trips the sampled stage colour before adding the real HDR effect contribution.
fn stage_proxy_hdr(y: vec3<f32>) -> vec3<f32> {
    let bounded = clamp(y, vec3<f32>(0.0), vec3<f32>(1.0));
    let a = vec3<f32>(2.51) - 2.43 * bounded;
    let b = vec3<f32>(0.03) - 0.59 * bounded;
    return (sqrt(b * b + 0.56 * a * bounded) - b) / (2.0 * a);
}
fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}
fn from_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn stage_light(s: vec3<f32>, suv: vec2<f32>, tp: vec2<i32>, depth: f32) -> vec3<f32> {
    if (sh.platform.z <= 0.0 || depth <= 0.0) { return s; }
    let depth_uv = p.crop.xy + (vec2<f32>(tp) + 0.5) / p.size.xy * (p.crop.zw - p.crop.xy);
    let sample_uv = (floor(depth_uv * p.size.zw) + 0.5) / p.size.zw;
    let ndc = vec2<f32>(sample_uv.x * 2.0 - 1.0, 1.0 - sample_uv.y * 2.0);
    let w = sh.screen_to_world * vec4<f32>(ndc, depth, 1.0);
    let world = w.xyz / w.w;
    let d = world.xz - sh.platform.xy;
    if (dot(d, d) >= sh.platform.z) { return s; }
    let h = sh.world_to_shadow * vec4<f32>(world + vec3<f32>(0.0, sh.platform.w, 0.0), 1.0);
    let uvz = h.xyz / h.w;
    if (any(uvz <= vec3<f32>(0.0)) || any(uvz >= vec3<f32>(1.0))) { return s; }
    let visibility = textureSampleCompareLevel(key_depth, key_compare, uvz.xy, uvz.z);
    let dark = textureSampleLevel(key_off, samp, suv, 0.0).rgb;
    return mix(min(dark, s), s, visibility);
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> {
    let source = textureSample(tex, samp, i.uv).rgb;
    if (p.flags.y < 0.0) {
        // NR receives the display-encoded preview before the UI is drawn.
        return vec4<f32>(select(source, from_srgb(source), p.flags.x > 0.5), 1.0);
    }
    let h = source * p.flags.y;
    var c = aces(max(h, vec3<f32>(0.0)));
    // slice 6b: the stage where the unit is not nearer than it (the seeded depth stayed)
    let suv = p.crop.xy + i.uv * (p.crop.zw - p.crop.xy);
    let s = textureSampleLevel(scol, samp, suv, 0.0).rgb;
    if (p.flags.z > 0.5) {
        let tp = clamp(vec2<i32>(floor(i.uv * p.size.xy)), vec2<i32>(0), vec2<i32>(p.size.xy) - vec2<i32>(1));
        let md = textureLoad(mdepth, tp, 0);
        let depth = stage_depth(tp);
        if (!(md > depth + p.flags.w)) {
            let inside = all(suv >= vec2<f32>(0.0)) && all(suv <= vec2<f32>(1.0));
            let background = select(vec3<f32>(0.0), stage_light(s, suv, tp, depth), inside);
            let hair_alpha = select(0.0, clamp(1.0 - textureSampleLevel(hair_reveal, samp, i.uv, 0.0).a, 0.0, 1.0),
                textureDimensions(hair_reveal).x > 1u);
            let ghost_transmit = select(1.0, clamp(textureSampleLevel(ghost_reveal, samp, i.uv, 0.0).a, 0.0, 1.0), textureDimensions(ghost_reveal).x > 1u);
            let alpha = 1.0 - (1.0 - hair_alpha) * ghost_transmit;
            if (p.flags.z > 1.5) {
                // Original resolve09 multiplies the opaque base by transmission.a. Our HDR
                // already has the resolved weighted and additive draws over the actor targets.
                // A skill pass resolved over the ambient effects passes the product of both.
                let transmit = select(1.0, clamp(textureSampleLevel(effect_transmission, samp, i.uv, 0.0).a, 0.0, 1.0),
                    textureDimensions(effect_transmission).x > 1u)
                    * select(1.0, clamp(textureSampleLevel(layered_transmission, samp, i.uv, 0.0).a, 0.0, 1.0),
                    textureDimensions(layered_transmission).x > 1u);
                c = aces(max(h + stage_proxy_hdr(background) * ((1.0 - alpha) * transmit), vec3<f32>(0.0)));
            } else {
                // The original resolve accumulated hair over black where no opaque actor wrote depth.
                c = mix(background, aces(max(h / max(alpha, 1e-4), vec3<f32>(0.0))), alpha);
            }
        }
    }
    if (p.flags.x < 0.5) {
        c = to_srgb(c);
    }
    return vec4<f32>(c, 1.0);
}
"#;

impl Composite {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("bestiary composite"), source: wgpu::ShaderSource::Wgsl(format!("{STAGE_COMMON}{SHADER}").into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bestiary composite"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 6, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 7, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 8, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison), count: None },
                wgpu::BindGroupLayoutEntry { binding: 9, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 10, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 11, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 12, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 13, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("bestiary composite"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("bestiary composite"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("bestiary composite"), size: 64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        // 1x1 stand-ins for the stage textures
        let one = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let dummy_tex = |label: &'static str, format: wgpu::TextureFormat| device.create_texture(&wgpu::TextureDescriptor { label: Some(label), size: one, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::TEXTURE_BINDING, texture_binding_view_dimension: None, view_formats: &[] });
        let dummy = [dummy_tex("bestiary no stage colour", wgpu::TextureFormat::Rgba8UnormSrgb), dummy_tex("bestiary no stage depth", wgpu::TextureFormat::R16Float)];
        let dummy_v = [dummy[0].create_view(&Default::default()), dummy[1].create_view(&Default::default())];
        // the seed pass: stage depth -> the unit's depth target (depth only)
        let seed_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("bestiary stage seed"), source: wgpu::ShaderSource::Wgsl(format!("{STAGE_COMMON}{SEED}").into()) });
        let seed_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bestiary stage seed"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
            ],
        });
        let seed_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("bestiary stage seed"), bind_group_layouts: &[Some(&seed_layout)], immediate_size: 0 });
        let seed_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bestiary stage seed"),
            layout: Some(&seed_pl),
            vertex: wgpu::VertexState { module: &seed_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &seed_shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[] }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState { format: scene_depth_format(), depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::Always), stencil: Default::default(), bias: Default::default() }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let seed_params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("bestiary stage seed"), size: 64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let shadow_params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("Bestiary stage shadow projection"), size: 144, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Bestiary source key shadow comparison"),
            compare: Some(sh::RECEIVER_COMPARE), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default()
        });
        let dummy_shadow = shadow::make_depth(device, 1).create_view(&Default::default());
        Composite { layout, pipeline_layout, shader, sampler, params, pipelines: HashMap::new(), _dummy: dummy, dummy_v, seed_layout, seed_pipeline, seed_params, shadow_params, shadow_sampler, dummy_shadow }
    }

    fn pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        let (shader, layout) = (&self.shader, &self.pipeline_layout);
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("bestiary composite"),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }
}

impl Targets {
    fn opaque<'a>(&self, encoder: &'a mut wgpu::CommandEncoder, load_color: bool, load_depth: bool) -> wgpu::RenderPass<'a> {
        let color = wgpu::Operations {
            load: if load_color { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::BLACK) },
            store: wgpu::StoreOp::Store,
        };
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("bestiary preview opaque"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment { view: &self.hdr_v[0], depth_slice: None, resolve_target: None, ops: color }),
                Some(wgpu::RenderPassColorAttachment { view: &self.hdr_v[1], depth_slice: None, resolve_target: None, ops: color }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_v,
                depth_ops: Some(wgpu::Operations {
                    load: if load_depth { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(HOST_DEPTH.clear()) },
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    fn new(device: &wgpu::Device, w: u32, h: u32) -> Self {
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let tex = |label: &'static str, format: wgpu::TextureFormat, usage: wgpu::TextureUsages| device.create_texture(&wgpu::TextureDescriptor { label: Some(label), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, texture_binding_view_dimension: None, view_formats: &[] });
        let hdr_format = d2r_render::formats::hdr_format();
        let normal_format = d2r_render::formats::scene_normal_format();
        let hdr = [
            tex("bestiary view hdr", hdr_format, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC),
            tex("bestiary view normal", normal_format, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING),
        ];
        let depth = tex("bestiary view depth", scene_depth_format(), wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
        let hdr_v = [hdr[0].create_view(&Default::default()), hdr[1].create_view(&Default::default())];
        let depth_v = depth.create_view(&Default::default());
        println!("906 bestiary view targets {w}x{h} ({hdr_format:?}, {normal_format:?} + depth)");
        Targets { size: (w, h), hair_ao: None, bloom: None, _hdr: hdr, hdr_v, _depth: depth, depth_v }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installed-input root of these tests. D2R_ROOT when set, else the repository
    /// that holds the installed inputs: a git worktree's main checkout (its `.git` file names it), else this
    /// checkout (the fallback cast uses), so a focused run no longer panics on an unset D2R_ROOT.
    fn installed_root() -> PathBuf {
        if let Some(root) = std::env::var_os("D2R_ROOT") {
            return PathBuf::from(root);
        }
        // Resolve the checkout root three levels above the crate, following worktrees to the main checkout.
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        std::fs::read_to_string(here.join(".git"))
            .ok()
            .and_then(|g| g.trim().strip_prefix("gitdir:").and_then(|p| std::path::Path::new(p.trim()).ancestors().nth(3).map(PathBuf::from)))
            .unwrap_or(here)
    }

    /// The fallback root of the installed tests is the layout root that holds the sibling checkouts.
    #[test]
    fn installed_root_fallback_is_the_checkout_root() {
        if std::env::var_os("D2R_ROOT").is_some() {
            eprintln!("installed root fallback test skipped: D2R_ROOT is set");
            return;
        }
        let root = installed_root();
        assert!(root.join("d2r-client").is_dir() && root.join("d2r-engine").is_dir(), "{} is not the layout root", root.display());
        // A worktree resolves to the main checkout (any branch); never to the d2r-es workspace folder.
        let workspace = std::fs::canonicalize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap()).unwrap();
        assert_ne!(std::fs::canonicalize(&root).unwrap(), workspace, "the fallback is the d2r-es workspace folder");
    }

    /// No d2r-es crate source takes the checkout root as `CARGO_MANIFEST_DIR` two levels up: that is the d2r-es
    /// workspace folder since the split (the engine has the same check in d2r-assets/tests/checkout_root.rs). Here because the int suite runs
    /// this binary with default features, without the map-audio module.
    #[test]
    fn es_manifest_relative_fallbacks_reach_the_checkout_root() {
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") { files(&path, out); }
                } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_some_and(|n| n != "build.rs") {
                    out.push(path);
                }
            }
        }
        let up = ["..", ".."].join("/");
        let needles = [format!("\"{up}"), format!("\"/{up}")];
        let two_levels = |line: &str| needles.iter().any(|needle| line.match_indices(needle.as_str()).any(|(at, m)| {
            let rest = &line[at + m.len()..];
            rest.starts_with('"') || (rest.starts_with('/') && !rest[1..].starts_with(".."))
        }));
        assert!(two_levels(&format!(".join(\"{up}\")")) && !two_levels(&format!(".join(\"{up}/..\")")));
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut sources = Vec::new();
        files(&crates, &mut sources);
        let mut stale = Vec::new();
        for file in &sources {
            let text = std::fs::read_to_string(file).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                let window = lines[i.saturating_sub(2)..=i].join("
");
                if window.contains("CARGO_MANIFEST_DIR") && !["include_str", "include_bytes", "#[path"].iter().any(|k| window.contains(k)) && two_levels(line) {
                    stale.push(format!("{}:{}", file.display(), i + 1));
                }
            }
        }
        assert!(sources.len() > 100, "only {} sources under {}", sources.len(), crates.display());
        assert!(stale.is_empty(), "CARGO_MANIFEST_DIR two levels up names the d2r-es workspace, not the checkout root:
{}", stale.join("
"));
    }

    #[test]
    fn cinematic_model_keeps_the_authored_foot_anchor_when_turned() {
        use glam::{Mat4, Vec3};
        let world = (Mat4::from_rotation_y(-0.8) * Mat4::from_scale(Vec3::new(2., 3., 4.))).to_cols_array();
        let local_stance = [0.2, -0.5, 1.5];
        let stance = transform_point(local_stance, &world);
        let feet = [320., 0.5, -80.];
        for yaw in [-2.6_f32, 0., 75_f32.to_radians(), 3.4] {
            let model = cinematic_model(&world, stance, feet, yaw).unwrap();
            let landed = transform_point(local_stance, &model);
            assert!(landed.into_iter().zip(feet).all(|(a, b)| (a - b).abs() < 1e-4));
            let [x, z] = actor_forward(&model).unwrap();
            assert!((x - yaw.sin()).abs() < 1e-5 && (z - yaw.cos()).abs() < 1e-5);
        }
        assert_eq!(cinematic_extent(Rect::new(0., 0., 1280., 800.), 8192), (1280, 800));
        assert_eq!(cinematic_extent(Rect::new(0., 0., 3840., 2160.), 1920), (1920, 1080));
    }

    #[test]
    fn cinematic_skill_turn_preserves_the_authored_framing_basis() {
        let world = (Mat4::from_rotation_y(0.74) * Mat4::from_scale(Vec3::new(2., 3., 4.))).to_cols_array();
        let local_stance = [0.25, -0.5, 1.25];
        let stance = transform_point(local_stance, &world);
        let authored = 0.48_f32;
        let (reference, _) = cinematic_actor_models(&world, stance, authored, 0., None).unwrap();
        let pad = [65., 0.5, 110.];
        for input_yaw in [0., 0.6, 1.5, 2.7, 4., 5.3, 6.25, 5.3, 2.7, 0.] {
            let (framing, posed) = cinematic_actor_models(&world, stance, authored, input_yaw, None).unwrap();
            assert_eq!(framing, reference);
            let landed = transform_point(local_stance, &translate(&posed, pad));
            assert!(landed.into_iter().zip(pad).all(|(a, b)| (a - b).abs() < 1e-4));
            let [x, z] = actor_forward(&posed).unwrap();
            let heading = authored + input_yaw;
            assert!((x - heading.sin()).abs() < 1e-5 && (z - heading.cos()).abs() < 1e-5);
        }
    }

    #[test]
    fn cinematic_turn_keeps_the_body_axis_in_place() {
        // A stance far behind the body, as when a resting tail sets the lowest footprint.
        let world = (Mat4::from_rotation_y(0.74) * Mat4::from_scale(Vec3::splat(1.5))).to_cols_array();
        let stance = [0.4, 0., -3.];
        let axis = [0.1, 2.5, 1.2];
        let authored = 0.48_f32;
        let (reference, _) = cinematic_actor_models(&world, stance, authored, 0., Some(axis)).unwrap();
        let from_preview = Mat4::from_cols_array(&world).inverse();
        let at = |model: &[f32; 16], point: [f32; 3]| (Mat4::from_cols_array(model) * from_preview).transform_point3(Vec3::from_array(point));
        let centre = at(&reference, axis);
        let mut moved = 0_f32;
        for input_yaw in [0.6, 1.5, std::f32::consts::PI, 4., 5.3] {
            let (framing, posed) = cinematic_actor_models(&world, stance, authored, input_yaw, Some(axis)).unwrap();
            assert_eq!(framing, reference);
            let turned = at(&posed, axis);
            assert!((turned - centre).length() < 1e-4, "{input_yaw}: {turned} {centre}");
            let [x, z] = actor_forward(&posed).unwrap();
            let heading = authored + input_yaw;
            assert!((x - heading.sin()).abs() < 1e-5 && (z - heading.cos()).abs() < 1e-5);
            moved = moved.max((at(&posed, stance) - at(&reference, stance)).length());
        }
        // The stance point now orbits the body instead of the body orbiting the stance.
        assert!(moved > 5.);
    }

    #[test]
    fn bestiary_installed_support_uses_the_real_default_loader() {
        use d2r_ui::{assets::{Assets, GameReader}, bestiary::{Bestiary, draw},
            text::Fonts, ui::{Input, Ui, UiState}};

        let reader = GameReader::new().expect("the installed game files");
        let root = installed_root();
        let limits = crate::scene::limits_dev();
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let mut bestiary = Bestiary::default();
        bestiary.wait_loaded().unwrap();
        let index = |bestiary: &Bestiary, id: &str| {
            bestiary.catalogue().unwrap().entries.iter().position(|e| e.id == id).unwrap()
        };
        let mut renderer = BestiaryView::default();
        for (id, expected) in [("diablo", "Partial support"), ("quillbear1", "Not supported")] {
            assert!(bestiary.select_by_name(id));
            {
                let input = Input::default();
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                draw(&mut ui, &mut bestiary, &[]);
            }
            let view = bestiary.view().unwrap().clone();
            let row = index(&bestiary, id);
            assert_eq!(bestiary.catalogue().unwrap().support[row].label(), "Support unknown (engine not asked)");
            renderer.loaded = None;
            renderer.failed = Some(PreviewLoadFailure::Worker("worker startup failure".into()));
            renderer.publish_model_check(&mut bestiary, &view);
            assert!(bestiary.needs_default_model_check(&view));
            match load_monster_preview(&root, &view.hd_dir, equipped_weapon(view.weapon.clone()),
                None, boss_appearance::Encounter::from_monstats(id), id == "zombie1", &limits)
            {
                Ok(loaded) => {
                    println!("BE1 {id}: loaded {} preview clips", loaded.clouds.len());
                    renderer.loaded = Some(loaded);
                    renderer.failed = None;
                }
                Err(error) => {
                    println!("BE1 {id}: {error}");
                    renderer.failed = Some(PreviewLoadFailure::Model(error));
                }
            }
            renderer.publish_model_check(&mut bestiary, &view);
            assert_eq!(bestiary.catalogue().unwrap().support[row].label(), expected);
        }
        let clone = index(&bestiary, "diabloclone");
        assert_eq!(bestiary.catalogue().unwrap().support[clone].label(), "Support unknown (engine not asked)");
    }

    #[test]
    #[ignore = "requires installed Sorceress, Skeleton and Inferno resources"]
    fn installed_inferno_hero_uses_the_shared_scene_and_selection_scope() {
        let _game = d2r_assets::gamefiles::require();
        let root = installed_root();
        let limits = crate::scene::limits_dev();
        let actor = load_inferno(&root, &limits).unwrap();
        let source = actor.inferno.as_ref().unwrap();
        assert!(Arc::ptr_eq(&actor.set, &source.cast.actor));
        assert_eq!(actor.clouds.len(), 3);
        let rect = Rect::new(700., 215., 471., 596.);
        let viewport = PreviewViewport { rect, visible: rect, serial: 77, yaw: 0., tilt_deg: 0., zoom: 1.,
            stage: PreviewStage::Stone, lighting: Default::default(), quads_from: 0 };
        let showcase = HeroShowcase::SorceressInferno;
        let request = PreviewRequest::Hero { showcase, viewport };
        let view = RenderView::from(&request);
        assert!(view.monster.is_none());
        let mut renderer = BestiaryView::default();
        assert!(renderer.prepare_hero(&view, &actor, showcase).is_none());
        let target = curse_target::Receiver::load(&root, &limits).unwrap();
        let activity = renderer.activity.as_ref().unwrap();
        let SkillRead::Ready(prepared) = &activity.state else { panic!("hero source not admitted") };
        let feet = [0., 0., 0.];
        let origin = actor.stance.map(|v| -v);
        let world = translate(&actor.world0, origin);
        let receiver = target.place_for_skill(feet, activity.direction, &world, prepared).unwrap();
        assert_eq!(receiver.position[1], 0.);
        let distance = receiver.position[0].hypot(receiver.position[2]);
        assert!((distance - source.cast.receiver_distance()).abs() < 1e-5 && distance > 0.);
        let path = source.resources.framing_points(&source.cast, &world).unwrap();
        assert!(path.iter().flatten().all(|v| v.is_finite()));
        let first = &actor.clouds["hth_cast"];
        let head = target.reference_head(receiver);
        let (pivot, _) = preview_composition(origin, first.focus, Some(head), &first.reference);
        assert!((0..3).all(|i| (pivot[i] - (head[i] + first.focus[i] + origin[i]) * 0.5).abs() < 1e-5));
        renderer.release_unit();
        assert!(renderer.activity.is_none());
        let next = PreviewRequest::Hero { showcase, viewport: PreviewViewport { serial: 78, ..viewport } };
        assert!(renderer.prepare_hero(&RenderView::from(&next), &actor, showcase).is_none());
        assert_eq!(renderer.activity.as_ref().unwrap().serial, 78);
    }

    #[test]
    #[ignore = "requires the installed flight and ground-control poses"]
    fn installed_bestiary_flight_uses_the_original_unit_origin() {
        let _game = d2r_assets::gamefiles::require();
        let root = installed_root();
        let mut bestiary = d2r_ui::bestiary::Bestiary::default();
        bestiary.wait_loaded().unwrap();
        let catalogue = bestiary.catalogue().unwrap();
        let limits = crate::scene::limits_dev();
        for (id, dir, clip, flying) in [
            ("wraith1", "wraith1", "neutral", true),
            ("wraith2", "wraith1", "walk", true),
            ("foulcrow1", "foulcrow1", "neutral", true),
            ("foulcrow2", "foulcrow1", "walk", true),
            ("batdemon1", "batdemon1", "neutral", true),
            ("mosquito1", "mosquito1", "neutral", true),
            ("fallen1", "fallen1", "neutral", false),
            ("doomknight3", "doomknight3", "skill3", false),
        ] {
            assert_eq!(source_flying(catalogue, id), flying, "{id}");
            let actor = load_preview_actor(&root, dir, None, None, &limits).unwrap();
            let contact = model_stance(actor.stance, flying);
            let mut minimum = f32::INFINITY;
            let mut maximum = f32::NEG_INFINITY;
            let duration = actor.set.duration(clip).unwrap();
            for phase in [0., 0.125, 0.25, 0.5, 0.75, 0.875] {
                let (mesh, _) = actor.set.skin(clip, duration * phase).unwrap();
                let low = mesh.iter().flat_map(|rows| rows.chunks_exact(20))
                    .map(|row| transform_point(raw20_position(row), &actor.world0)[1] - contact[1])
                    .fold(f32::INFINITY, f32::min);
                minimum = minimum.min(low);
                maximum = maximum.max(low);
            }
            println!("Bestiary flight {id} {clip}: neutral min {:.4}, source contact {:.4}, clearance {minimum:.4}..{maximum:.4}", actor.stance[1], contact[1]);
            assert_eq!([contact[0], contact[2]], [actor.stance[0], actor.stance[2]]);
            if flying {
                assert_eq!(contact[1], 0.);
                if id == "wraith2" {
                    // The original walk briefly dips its lowest cloth vertex
                    // below the plane. Preserve that authored excursion.
                    assert!((-0.3..0.).contains(&minimum) && maximum > 3.);
                } else {
                    assert!(minimum > 0.1, "{id}: original posed clearance {minimum}");
                }
            } else if id == "doomknight3" {
                assert!(minimum < -0.5 && maximum > minimum + 0.5, "authored emergence should stay below neutral ground at the start");
            } else {
                assert!(minimum.abs() < 0.15 && maximum.abs() < 0.15, "neutral feet should stay on the floor");
            }
        }
    }

    #[test]
    #[ignore = "requires installed Sanctuary geometry and two original actor rigs"]
    fn installed_chaos_feet_head_and_lava_from_an_independent_plan() {
        use d2r_map::generation::window_producer::{ProducerError, Result as ProducerResult, TerrainCompute};
        struct NoGpu;
        impl TerrainCompute for NoGpu {
            fn compute(&self, _packet: &[u8]) -> ProducerResult<d2r_map::generation::window_packets::RingOutputs> {
                Err(ProducerError::Unresolved("test only reads original plan geometry".into()))
            }
            fn label(&self) -> String { "offline plan".into() }
        }
        let _game = d2r_assets::gamefiles::require();
        let root = installed_root();
        let previous_tiles = d2r_map::generation::world::plan_tiles();
        let engine = crate::generated::chaos_engine_with_compute(&root, Arc::new(NoGpu)).unwrap();
        assert_eq!(d2r_map::generation::world::plan_tiles(), previous_tiles);
        let (star, radius, ground, _) = crate::bestiary_chaos::platform(&root, &engine).unwrap();
        println!("Chaos original star {star:?}, supporting radius {radius:.4} HD");
        assert!((star[0] - 598.3758).abs() < 0.01 && (star[1] - 8.949819).abs() < 0.01 && (star[2] - 596.12854).abs() < 0.01);
        assert!(radius > 40.);
        assert!(!crate::generated::forward_places_in(&engine, d2r_render::map_lava::LAVA).unwrap().is_empty());
        let limits = crate::scene::limits_dev();
        let target = curse_target::Receiver::load(&root, &limits).unwrap();
        for (id, clip) in [("fallenshaman1", "attack2"), ("succubus1", "skill2"), ("diablo", "cast")] {
            let actor = load_preview_actor(&root, id, None, None, &limits).unwrap();
            let clip = actor.clip_aliases.get(clip).map_or(clip, String::as_str);
            let bounds = &actor.clouds[clip];
            let direction = actor_forward(&actor.world0).unwrap();
            let distance = if id == "diablo" { 30. } else { 14. };
            let locate = |stance| target.place(stance, direction, distance);
            let (feet, placement) = chaos_site(&ground, star, &bounds.feet, Some((&target, locate))).unwrap();
            let placement = placement.unwrap();
            let origin = std::array::from_fn(|i| feet[i] - actor.stance[i]);
            let receiver_head = target.reference_head(placement);
            let caster_head = add(origin, bounds.focus);
            let mut envelope = bounds.envelope.clone();
            envelope.extend(target.points(placement).map(|p| std::array::from_fn(|i| p[i] - origin[i])));
            let (pivot, composition) = preview_composition(origin, bounds.focus, Some(receiver_head), &bounds.reference);
            let fit = OrbitFit { envelope: &envelope, origin, stance: feet,
                focus: std::array::from_fn(|i| pivot[i] - feet[i]), strip: 0.48, fill: FILL, target_h: 603, floor_only: true };
            let base_yaw = direction[0].atan2(-direction[1]) - 28_f32.to_radians();
            let (view, p) = framed_preview_camera(&fit, composition, 1072, 603, base_yaw, 0., 1.).unwrap();
            let a = project_point(caster_head, &view, &p).unwrap();
            let b = project_point(receiver_head, &view, &p).unwrap();
            let m = project_point(pivot, &view, &p).unwrap();
            println!("Chaos {id} {clip}: feet {feet:?}/{:?}, source supports {} tested caster offsets; heads {a:?}/{b:?}, midpoint {m:?}", placement.position, bounds.feet.len());
            let caster_screen = project_point(feet, &view, &p).unwrap();
            let target_screen = project_point(placement.position, &view, &p).unwrap();
            assert!(caster_screen[0] > target_screen[0] && caster_screen[1] > target_screen[1]);
            assert!(a[0].abs() < fit.strip && b[0].abs() < fit.strip);
            assert!(m.iter().all(|v| v.abs() < 5e-4));
            for (yaw, tilt, zoom) in [(0.2, -5., 0.72), (2.4, 38., 1.), (4.1, 72., 16.)] {
                let (vm, pm) = framed_preview_camera(&fit, composition, 1072, 603, yaw, tilt, zoom).unwrap();
                assert!(project_point(pivot, &vm, &pm).unwrap().iter().all(|v| v.abs() < 5e-4));
            }
        }
    }

    #[test]
    #[ignore = "requires installed actor locomotion clips"]
    fn installed_bestiary_ground_travel_follows_the_drawn_actor() {
        use std::collections::BTreeSet;

        let _game = d2r_assets::gamefiles::require();
        let root = installed_root();
        let mut gait_count = 0;
        let mut root_count = 0;
        let mut ids: BTreeSet<String> = ["fallen1", "zombie1", "skeleton1", "andariel", "duriel", "diablo",
            "succubus1", "baalcrab", "vampire1", "megademon1"].map(str::to_owned).into();
        if let Some(census) = std::env::var_os("D2R_BESTIARY_GAIT_CENSUS") {
            let read = |path: &str| d2r_assets::gamefiles::read_under(&root.join(".local/extracted"), path)
                .map_err(|error| error.to_string());
            let rows = std::fs::read_to_string(census).unwrap();
            let hd: BTreeSet<_> = rows.lines().filter_map(|line| {
                let row: serde_json::Value = serde_json::from_str(line).ok()?;
                row["entry"]["modes"].as_array()?.iter().any(|mode| matches!(mode["mode"].as_str(), Some("WL" | "RN")))
                    .then(|| row["hd_dir"].as_str().map(str::to_owned)).flatten()
            }).collect();
            for id in hd {
                let Ok(source) = source(&id, None, &read) else { continue };
                let Some((_, bytes)) = &source.archive else { continue };
                let Ok(skeleton) = read(&source.definition.skeleton) else { continue };
                let Ok(skeleton) = d2r_assets::skeleton::read_skeleton(&mut d2r_assets::gr2::Reader::new(&skeleton).unwrap()) else { continue };
                let roots: Vec<_> = skeleton.bones.iter().enumerate().filter_map(|(i, bone)| (bone.parent < 0).then_some(i)).collect();
                let [joint] = roots.as_slice() else { continue };
                for clip in ["walk", "run"] {
                    let Ok(animation) = d2r_animation::decode::read_animation(&mut d2r_assets::gr2::Reader::new(bytes).unwrap(), clip)
                        else { continue };
                    let at = |time| d2r_animation::pose_original(&skeleton, &animation, time)
                        .ok().map(|pose| [pose.world[*joint][12], pose.world[*joint][14]]);
                    if let (Some(a), Some(b)) = (at(0.), at(animation.duration))
                        && (b[0] - a[0]).hypot(b[1] - a[1]) > 0.01
                    {
                        println!("Bestiary translated source {id} {clip}: {a:?} to {b:?}");
                        ids.insert(id.clone());
                    }
                }
            }
        }
        for id in ids {
            let Ok(actor) = load_preview_actor(&root, &id, None, None, &wgpu::Limits::default()) else { continue };
            let [fx, fz] = actor_forward(&actor.world0).unwrap().map(f64::from);
            for (mode, clip) in [("WL", "walk"), ("RN", "run")] {
                let Ok(duration) = actor.set.duration(clip) else { continue };
                let mut motion = stone::Motion::default();
                motion.advance(&actor.set, mode, clip, 1, 0., 0., &actor.world0, 10.);
                motion.advance(&actor.set, mode, clip, 1, f64::from(duration), 0., &actor.world0, 10.);
                let [x, z] = motion.travel;
                let length = x.hypot(z);
                let alignment = (fx * x + fz * z) / length;
                let kind = motion.path_kind(mode);
                println!("Bestiary locomotion {id} {clip} {kind}: {x:.5}, {z:.5}, alignment={alignment:.5}");
                assert!(length > 0. && alignment > 0.96, "{id} {clip} {kind}: {alignment}");
                if kind == "gait" { gait_count += 1; }
                else { root_count += 1; }
            }
        }
        assert!(gait_count > 0);
        println!("Bestiary installed gait totals: {gait_count} in place, {root_count} with root travel");
    }

    #[test]
    fn bestiary_stone_pitch_changes_the_view_and_keeps_the_full_floor_in_frame() {
        use d2r_ui::bestiary::{PREVIEW_ZOOM_MAX, PREVIEW_TILT_DEG};

        let [low, high] = PREVIEW_TILT_DEG;
        for [width, height] in [[2., 3.], [6., 10.], [16., 23.]] {
            let head = [width * 0.18, height * 0.84, -width * 0.14];
            let envelope = orbit_envelope(&[[-width, 0., -width], [width, height, width]], [0.; 3]);
            for [w, h] in [[804, 603], [1072, 603], [2144, 603]] {
                for strip in [0.35, 0.65, 1.] {
                    let fit = OrbitFit { envelope: &envelope, origin: [0.; 3], stance: [0.; 3], focus: head,
                        strip, fill: FILL, target_h: h, floor_only: true };
                    for yaw in [0., 0.9, 4.7] {
                        for zoom in [PREVIEW_ZOOM_MIN, 1., PREVIEW_ZOOM_MAX, 16.] {
                            for pitch in [low, 0., 20., high] {
                                let (view, projection) = local_preview_camera(&fit, w, h, yaw, pitch, zoom).unwrap();
                                assert!((preview_tilt_from_view(&view) - pitch).abs() < 1e-4);
                                assert!(project_point(head, &view, &projection).unwrap().iter().all(|x| x.abs() < 1e-4));
                                assert_eq!(projection[14], 0.01); // lens changes leave the near plane intact
                                assert!(sh::inverse(&view).unwrap()[13] > fit.stance[1]);
                                let ray_top = (1. - projection[9]) / projection[5];
                                assert!(view[5] * ray_top + view[6] < 0., "top ray misses Stone at {pitch}°");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn live_orbit_preserves_distance_scale_and_world_pivot_through_full_turns() {
        let origin = [600., 9., 596.];
        let reference = [[-1., 0., -2.], [3., 9., 1.], [0., 4., -4.], [4., 8., 6.]];
        let head = [1.3, 8.2, 0.2];
        let fit = OrbitFit { envelope: &reference, origin, stance: origin,
            focus: head, strip: 0.44, fill: FILL, target_h: 603, floor_only: true };
        let lens = OrbitLens::new(&fit, FocusCrop::Body(&reference), 1072, 603, None, true).unwrap();
        assert_eq!(lens.pivot(2.), add(origin, head));
        assert_ne!(lens.pivot(1.), lens.pivot(2.));
        for zoom in [0.72, 1., 1.5, 3., 16.] {
            let centre = lens.pivot(zoom);
            let (view, p) = lens.camera(0., 0., zoom);
            let depth = transform_point(centre, &view)[2];
            for yaw in (0..=360).step_by(15) {
                for tilt in [-5., 0., 27., 72.] {
                    let (view, projection) = lens.camera((yaw as f32).to_radians(), tilt, zoom);
                    assert_eq!(projection, p);
                    assert!((transform_point(centre, &view)[2] - depth).abs() < 0.001);
                    assert!(project_point(centre, &view, &projection).unwrap().iter().all(|x| x.abs() < 0.001));
                }
            }
        }
    }

    #[test]
    #[ignore = "reads the installed Doom Knight Skill3 clips"]
    fn installed_knight_skill3_checks_emergence_against_the_standing_pose() {
        let root = installed_root();
        d2r_assets::gamefiles::require();
        for id in ["doomknight1", "doomknight2", "doomknight3"] {
            let limits = wgpu::Limits { max_compute_workgroup_storage_size: 32768,
                max_compute_invocations_per_workgroup: 1024, max_compute_workgroup_size_x: 1024,
                ..wgpu::Limits::default() };
            let actor = load_preview_actor(&root, id, None, None, &limits).unwrap();
            let measure = |clip: &str, t: f32| {
                let (poses, _) = actor.set.skin(clip, t).unwrap();
                let ys = poses.iter().flat_map(|mesh| mesh.chunks_exact(20))
                    .map(|p| transform_point(raw20_position(p), &actor.world0)[1]);
                ys.fold([f32::INFINITY, f32::NEG_INFINITY], |[lo, hi], y| [lo.min(y), hi.max(y)])
            };
            let neutral = measure("neutral", 0.);
            let duration = actor.set.duration("skill3").unwrap();
            let samples: Vec<_> = (0..=16).map(|i| {
                let t = (i as f32 / 16. * duration).min(duration - 1e-4);
                (t, measure("skill3", t))
            }).collect();
            let (at, reached) = *samples.last().unwrap();
            let peak = samples.iter().map(|(_, ys)| ys[1]).fold(f32::NEG_INFINITY, f32::max);
            assert!(samples[0].1[1] < neutral[0]);
            assert!((reached[0] - neutral[0]).abs() < 0.01 && (reached[1] - neutral[1]).abs() < 0.12);
            assert_eq!(reached[1], peak, "{id} endpoint must be standing, without a farther-up excursion");
            let bounds = &actor.clouds["skill3"];
            assert_eq!(bounds.reference_time, at);
            let pose = actor.set.pose_matrices("skill3", at).unwrap();
            let start = actor.set.pose_matrices("skill3", 0.).unwrap();
            let expected = bounds.light_head.at(&pose.world, &actor.world0);
            assert_eq!(bounds.focus, expected);
            assert!(bounds.light_head.at(&start.world, &actor.world0)[1] < actor.stance[1]);
            let fit = OrbitFit { envelope: &bounds.envelope, origin: [0.; 3], stance: actor.stance,
                focus: std::array::from_fn(|i| bounds.focus[i] - actor.stance[i]), strip: 0.44,
                fill: FILL, target_h: 603, floor_only: true };
            let lens = OrbitLens::new(&fit, FocusCrop::Body(&bounds.reference), 1072, 603, None, bounds.head_joint).unwrap();
            let (view, p) = lens.camera(0., 0., 1.);
            assert!(projected_fill(&bounds.reference, fit.origin, &view, &p, fit.strip).unwrap().1.abs() < 0.001);
            assert_eq!(lens.pivot(3.), bounds.focus);
            println!("Knight Skill3 source {id} neutral={neutral:?} start={:?} end={reached:?} peak={peak:.4} at={at:.5} head={:?}",
                samples[0].1, bounds.focus);
        }
    }

    #[test]
    fn bestiary_light_tracks_named_and_headless_poses() {
        let mut body = d2r_animation::identity();
        body[13] = 2.;
        let headless = preview_head_track([0.2, 3., 0.4], None, &[body]);
        let named = preview_head_track([0., 2., 0.], Some(0), &[body]);
        body[12] = 7.;
        body[13] += 1.;
        assert_eq!(named.at(&[body], &d2r_animation::identity()), [7., 3., 0.]);
        let target = headless.at(&[body], &d2r_animation::identity());
        assert_eq!(target, [7.2, 4., 0.4]);

    }

    #[test]
    fn bestiary_targeted_camera_keeps_the_first_pose_midpoint_at_every_zoom() {
        let origin = [15., 1., -8.];
        let reference = [[-3., 0., -2.], [3., 12., 2.]];
        let caster_head = [0.5, 11., -0.2];
        let world_head = add(origin, caster_head);
        for (target_x, target_y, target_z) in [(7., 5., 8.), (-4., 8., 14.), (-14., 3., 2.)] {
            let target_head = add(origin, [target_x, target_y, target_z]);
            let envelope = [
                reference[0], reference[1], caster_head,
                [target_x - 2., 0., target_z - 1.],
                [target_x + 2., target_y + 0.4, target_z + 1.],
            ];
            let (pivot, composition) = preview_composition(origin, caster_head, Some(target_head), &reference);
            assert_eq!(pivot, std::array::from_fn(|i| (world_head[i] + target_head[i]) * 0.5));
            for (w, h, strip) in [(784, 603, 0.8), (1072, 603, 0.44), (1720, 603, 0.35)] {
                let mut fit = OrbitFit { envelope: &envelope, origin, stance: origin,
                    focus: std::array::from_fn(|i| pivot[i] - origin[i]),
                    strip, fill: FILL, target_h: h, floor_only: true };
                for yaw in [0., 0.9, 2.9, 5.2] {
                    for tilt in [-5., 0., 36., 72.] {
                        let mut orbit_view = None;
                        for zoom in [0.72, 1., 1.9, 2.1, 16.] {
                            let (view, projection) = framed_preview_camera(&fit, composition, w, h, yaw, tilt, zoom).unwrap();
                            assert!(project_point(pivot, &view, &projection).unwrap().iter().all(|v| v.abs() < 1e-4));
                            assert_eq!(projection[14], 0.01);
                            if let Some(rotation) = orbit_view { assert_eq!(view, rotation); }
                            orbit_view = Some(view);
                            if zoom <= 1. {
                                for &point in &envelope {
                                    let [x, y] = project_point(add(origin, point), &view, &projection).unwrap();
                                    assert!(x.abs() <= strip && y.abs() <= 1., "yaw={yaw} tilt={tilt} zoom={zoom} ({x},{y})");
                                }
                            }
                        }
                    }
                }
                let (solo, body) = preview_composition(origin, caster_head, None, &reference);
                assert_eq!(solo, world_head);
                fit.focus = caster_head;
                fit.envelope = &reference;
                let (view, projection) = framed_preview_camera(&fit, body, w, h, 0., 0., 1.).unwrap();
                let (x, y, _, _) = projected_fill(&reference, origin, &view, &projection, strip).unwrap();
                assert!(x.abs() < 1e-4 && y.abs() < 1e-4);
            }
        }
    }

    #[test]
    #[ignore = "reads the installed pair of caster and target rigs"]
    fn bestiary_installed_targeted_pairs_use_the_real_two_heads_and_bodies() {
        use curse_target::Receiver;

        let root = installed_root();
        d2r_assets::gamefiles::require();
        let limits = wgpu::Limits::default();
        let stance = [29., 4., -18.];
        for id in ["fallenshaman1", "diablo"] {
            let caster = load_preview_actor(&root, id, None, None, &limits).unwrap();
            let target = Receiver::load(&root, &limits).unwrap();
            let clip = caster.clip_aliases.get("neutral").map_or("neutral", String::as_str);
            let bounds = &caster.clouds[clip];
            let caster_head = bounds.focus;
            let heading = actor_forward(&caster.world0).unwrap();
            let placement = target.place(stance, heading, 14.).unwrap();
            let origin = std::array::from_fn(|i| stance[i] - caster.stance[i]);
            let target_head = target.reference_head(placement);
            let (pivot, composition) = preview_composition(origin, caster_head, Some(target_head), &bounds.reference);
            let mut envelope = bounds.envelope.clone();
            envelope.extend(target.points(placement).map(|point| std::array::from_fn(|i| point[i] - origin[i])));
            let mut min_margin = 1f32;
            let mut max_mid_error = 0f32;
            for (width, strip) in [(804, 0.8), (1072, 0.44), (2144, 0.35)] {
                let fit = OrbitFit { envelope: &envelope, origin, stance,
                    focus: std::array::from_fn(|i| pivot[i] - stance[i]), strip,
                    fill: FILL, target_h: 603, floor_only: true };
                for yaw in [0., 0.9, 3.1, 4.7] {
                    for tilt in [-5., 0., 36., 72.] {
                        let (view, projection) = framed_preview_camera(&fit, composition, width, 603, yaw, tilt, 1.).unwrap();
                        let projected = project_point(pivot, &view, &projection).unwrap();
                        max_mid_error = max_mid_error.max(projected[0].abs()).max(projected[1].abs());
                        for &point in &envelope {
                            let [x, y] = project_point(add(origin, point), &view, &projection).unwrap();
                            min_margin = min_margin.min(1. - (x / strip).abs().max(y.abs()));
                        }
                        for zoom in [1.9, 2.1, 16.] {
                            let (zoom_view, lens) = framed_preview_camera(&fit, composition, width, 603, yaw, tilt, zoom).unwrap();
                            assert_eq!(zoom_view, view);
                            assert!(project_point(pivot, &zoom_view, &lens).unwrap().iter().all(|v| v.abs() < 1e-4));
                            assert!(lens[5] > projection[5]);
                            if zoom == 16. {
                                assert!(envelope.iter().any(|&point| {
                                    let [x, y] = project_point(add(origin, point), &zoom_view, &lens).unwrap();
                                    x.abs() > strip || y.abs() > 1.
                                }), "the maximum zoom must be allowed to crop the pair");
                            }
                        }
                        if yaw == 0. && tilt == 0. {
                            let scale = projectile_distance_scale(
                                &[[stance[0] + 22., stance[1] + 11., stance[2] + 28.]],
                                pivot, &view, &projection, strip,
                            ).unwrap();
                            let mut extended = view;
                            extend_orbit(&mut extended, &projection, pivot, scale);
                            assert!(project_point(pivot, &extended, &projection).unwrap().iter().all(|v| v.abs() < 1e-4));
                        }
                    }
                }
            }
            assert!(max_mid_error < 1e-4 && min_margin > 0., "{id}: pivot drift={max_mid_error}, margin={min_margin}");
            println!("{id}/{}: the midpoint {pivot:?} is centred within {:.4} px, both bodies have at least {:.2}% panel margin",
                "Skeleton", max_mid_error * 603. / 2., min_margin * 50.);
        }
    }

    #[test]
    #[ignore = "reads the installed monster bodies and equipment through GameFiles"]
    fn bestiary_installed_pose_margins_and_zoom_target() {
        let root = installed_root();
        d2r_assets::gamefiles::require();
        // The shipped hair compute permutation uses 1024 threads. Match the
        // existing original-hair CPU fixture without creating a GPU device.
        let limits = wgpu::Limits {
            max_compute_workgroup_storage_size: 32768,
            max_compute_invocations_per_workgroup: 1024,
            max_compute_workgroup_size_x: 1024,
            max_compute_workgroup_size_y: 1024,
            max_compute_workgroup_size_z: 64,
            ..wgpu::Limits::default()
        };
        for (id, weapon) in [
            ("fallenshaman1", None), ("skeleton1", Some(("RH".to_owned(), "scm".to_owned()))),
            ("bloodraven", None), ("andariel", None), ("duriel", None),
        ] {
            let loaded = load_preview_actor(&root, id, weapon, None, &limits).unwrap_or_else(|error| panic!("{id}: {error}"));
            let clip = loaded.clip_aliases.get("neutral").map_or("neutral", String::as_str);
            let bounds = &loaded.clouds[clip];
            let mut complete_pose: Vec<_> = loaded.set.skin(clip, 0.).unwrap().0.iter()
                .flat_map(|mesh| mesh.chunks_exact(20))
                .map(|raw| transform_point(raw20_position(raw), &loaded.world0)).collect();
            let pose = loaded.set.pose_matrices(clip, 0.).unwrap();
            let body_count = complete_pose.len();
            if loaded.hair_programs.is_some() {
                hair_vertices(&loaded.set, &pose.skin, &loaded.world0, loaded.resident.as_ref().map_or(&[][..], |r| r.hidden.hair.as_slice()), |point| complete_pose.push(point));
            }
            for item in loaded.weapon.iter().chain(loaded.shield.iter().map(|(_, item)| item)) {
                let world = mul4(&mul4(&item.local, &pose.world[item.socket]), &loaded.world0);
                if let Some(bow) = &item.animation && let Some((clip, at)) = bow.sample(clip, 0.) {
                    for (_, raw) in bow.rig.rows(&clip, at).unwrap() {
                        complete_pose.extend(raw.chunks_exact(20).map(|row| transform_point(raw20_position(row), &world)));
                    }
                } else {
                    complete_pose.extend(item.models.raw20_vertex_streams().flat_map(|mesh| mesh.chunks_exact(20))
                        .map(|row| transform_point(raw20_position(row), &world)));
                }
            }
            assert!(!complete_pose.is_empty(), "{id}");
            if matches!(id, "skeleton1" | "bloodraven" | "andariel") {
                assert!(complete_pose.len() > body_count, "{id} attachment geometry");
            }
            let focus = std::array::from_fn(|i| bounds.focus[i] - loaded.stance[i]);
            let fit = OrbitFit { envelope: &bounds.envelope, origin: [13., 2., -8.],
                stance: add([13., 2., -8.], loaded.stance), focus, strip: 0.44,
                fill: FILL, target_h: 603, floor_only: true };
            let mut margin_error = 0f32;
            let mut min_fill = 1f32;
            for yaw in [0., 0.9, 2.9] {
                for tilt in [-5., 0., 36., 72.] {
                    for zoom in [PREVIEW_ZOOM_MIN, 1., 1.3, 2., 16.] {
                        let (view, projection) = framed_preview_camera(&fit, FocusCrop::Body(&bounds.reference), 1072, 603, yaw, tilt, zoom).unwrap();
                        let head = project_point(add(fit.origin, bounds.focus), &view, &projection).unwrap();
                        let top_ray = (1. - projection[9]) / projection[5];
                        assert!(view[5] * top_ray + view[6] < 0., "{id} floor ray {yaw} {tilt} {zoom}");
                        assert_eq!(projection[14], 0.01);
                        if zoom >= 2. {
                            assert!(head.iter().all(|v| v.abs() < 1e-4), "{id} {head:?}");
                        } else if zoom <= 1. {
                            let (x, y, fill, _) = projected_fill(&complete_pose, fit.origin, &view, &projection, fit.strip).unwrap();
                            if yaw == 0. && tilt == 0. {
                                margin_error = margin_error.max(y.abs());
                                assert!(x.abs() < 0.05 && y.abs() < 0.05, "{id} opening centre=({x:.6},{y:.6})");
                            }
                            min_fill = min_fill.min(fill);
                            for &point in &complete_pose {
                                let [px, py] = project_point(add(fit.origin, point), &view, &projection).unwrap();
                                assert!(px.abs() <= fit.strip && py.abs() <= 1.,
                                    "{id} yaw={yaw} pitch={tilt} zoom={zoom} clipped ({px:.6},{py:.6})");
                            }
                        }
                    }
                }
            }
            println!("{id}: posed={} equipment={} head={} fill≥{:.2}% worst top/bottom imbalance={:.2}px",
                complete_pose.len(), loaded.weapon.is_some(), bounds.head_joint, min_fill * 100., margin_error * 603.);
        }
    }

    #[test]
    fn bestiary_curse_picker_uses_selected_source_slots() {
        let weaken = SelectedSkill { skill_id: 72, monstats_slot: 5 };
        assert_eq!(activity_choice("summoner", "SC", Some(weaken)), Some(ActivityChoice::Named(weaken)));
        assert!(!supported_skill("summoner", SelectedSkill { monstats_slot: 2, ..weaken }));
        assert!(!supported_skill("succubus1", weaken));
        let defense = SelectedSkill { skill_id: 309, monstats_slot: 3 };
        let mana = SelectedSkill { skill_id: 310, monstats_slot: 4 };
        for (prefix, count) in [("succubus", 8), ("succubuswitch", 9)] {
            for n in 1..=count {
                let id = format!("{prefix}{n}");
                assert!(supported_skill(&id, defense));
                assert!(supported_skill(&id, mana));
                assert!(!supported_skill(&id, SelectedSkill { monstats_slot: 4, ..defense }));
                assert_eq!(activity_choice(&id, "S2", None), Some(ActivityChoice::GenericS2));
                assert_eq!(activity_choice(&id, "S2", Some(defense)), Some(ActivityChoice::Named(defense)));
                assert_eq!(activity_choice(&id, "S2", Some(mana)), Some(ActivityChoice::Named(mana)));
                assert_eq!(activity_choice(&id, "S1", None), None);
            }
        }
        // Plain monstats missile attacks of animation-mode picks (bestiary_mode_missile).
        let archer = skills::mode_missile::entry("sk_archer2", "A1").unwrap();
        assert_eq!(activity_choice("sk_archer2", "A1", None), Some(ActivityChoice::Mode(archer)));
        assert_eq!(activity_choice("sk_archer2", "A2", None), None);
        assert_eq!(activity_choice("cr_archer6", "A1", None), None);
        assert!(supported_skill("baalthrone", defense));
        assert!(supported_skill("baalcrab", SelectedSkill { monstats_slot: 7, ..mana }));
        assert!(!supported_skill("andariel", mana));
        assert_eq!(activity_choice("andariel", "S2", None), None);
    }

    #[test]
    fn bestiary_frost_nova_picker_uses_the_three_installed_cast_slots() {
        for (monster, slot) in [("summoner", 2), ("izual", 1), ("uberizual", 1)] {
            let nova = SelectedSkill { skill_id: 44, monstats_slot: slot };
            assert!(supported_skill(monster, nova));
            assert!(!supported_skill(monster, SelectedSkill { monstats_slot: 3 - slot, ..nova }));
        }
        assert!(!supported_skill("izualghost", SelectedSkill { skill_id: 44, monstats_slot: 1 }));
    }

    #[test]
    fn bestiary_succubus_picker_uses_the_installed_slot() {
        let bolt = SelectedSkill { skill_id: 345, monstats_slot: 5 };
        for (prefix, count) in [("succubus", 8), ("succubuswitch", 9)] {
            for variant in 1..=count {
                let monster = format!("{prefix}{variant}");
                assert!(supported_skill(&monster, bolt));
                assert!(!supported_skill(&monster, SelectedSkill { monstats_slot: 4, ..bolt }));
            }
            assert!(!supported_skill(&format!("{prefix}{}", count + 1), bolt));
        }
        assert!(!supported_skill("summoner", bolt));
    }

    #[test]
    fn bestiary_mon_bow_picker_uses_the_installed_slot() {
        let bow = SelectedSkill { skill_id: 339, monstats_slot: 1 };
        for monster in ["cr_archer6", "cr_archer7", "cr_archer8"] {
            assert!(supported_skill(monster, bow), "{monster}");
            assert!(!supported_skill(monster, SelectedSkill { monstats_slot: 2, ..bow }), "{monster}");
        }
        assert!(!supported_skill("cr_archer5", bow));
        assert!(!supported_skill("bloodraven", bow));
        assert!(supported_skill("bloodraven", SelectedSkill { skill_id: 168, monstats_slot: 2 }));
    }

    #[test]
    fn bestiary_reuse_picker_uses_the_installed_slots() {
        let pick = |skill_id, monstats_slot| SelectedSkill { skill_id, monstats_slot };
        let rows = std::iter::once(("summoner".to_owned(), 47, 3))
            .chain((1..=9).map(|n| (format!("vampire{n}"), 169, 1)))
            .chain((1..=5).map(|n| (format!("imp{n}"), 299, 4)))
            .chain((6..=8).map(|n| (format!("imp{n}"), 356, 4)))
            .chain(std::iter::once(("warbighead".to_owned(), 422, 1)))
            .chain((1..=3).map(|n| (format!("hydra{n}"), 337, 1)));
        for (monster, id, slot) in rows {
            assert!(supported_skill(&monster, pick(id, slot)), "{monster} {id}");
            assert!(!supported_skill(&monster, pick(id, slot + 1)), "{monster} {id} wrong slot");
        }
        assert!(!supported_skill("vampire10", pick(169, 1)));
        assert!(!supported_skill("imp6", pick(299, 4)));
        assert!(!supported_skill("imp5", pick(356, 4)));
        assert!(!supported_skill("hydra4", pick(337, 1)));
    }

    #[test]
    #[ignore = "requires installed Bestiary catalogue, layout and fonts"]
    fn installed_knight_skills_use_normal_picker_clicks() {
        use d2r_ui::{assets::{Assets, GameReader}, bestiary::{Bestiary, LAYOUT, draw},
            jsonc::rect_of, text::Fonts, ui::{Input, Ui, UiState}};

        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut b = Bestiary::default();
        b.set_preview_skill_filter(supported_skill);
        b.wait_loaded().unwrap();
        let mut state = UiState::default();
        let mut frame = |b: &mut Bestiary, input: Input| {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            draw(&mut ui, b, &[]);
        };
        let click = |frame: &mut dyn FnMut(&mut Bestiary, Input), b: &mut Bestiary, cursor| {
            frame(b, Input { cursor, down: true, pressed: true, ..Default::default() });
            frame(b, Input { cursor, released: true, ..Default::default() });
        };
        for monster in ["doomknight2", "doomknight3", "dkmag1", "dkmag2", "dkmag3"] {
            assert!(b.select_by_name(monster));
            frame(&mut b, Input::default());
            let view = b.view().unwrap();
            assert_eq!(view.monstats_id, monster);
            assert_eq!(view.hd_dir, if monster == "doomknight2" { "doomknight2" } else { "doomknight3" });
            let original = view.serial;
            let anchor = rect_of(Some(&assets.var("SettingsPanelAnchorRect")));
            let bounds = rect_of(assets.fields(LAYOUT, "AnimDropdown").get("rect"));
            let x = 960.0 + 0.5 * (anchor.x + bounds.x + bounds.w * 0.5);
            let y = 540.0 + 0.5 * (anchor.y + bounds.y + bounds.h * 0.5);
            let bottom = y + bounds.h * 0.25;
            let row = assets.fields(LAYOUT, "FilterDropdown")["itemHeight"].as_f64().unwrap_or(43.0) as f32 * 0.5;
            let mut hits = std::collections::BTreeSet::new();
            for index in 0..20 {
                click(&mut frame, &mut b, [x, y]);
                click(&mut frame, &mut b, [x, bottom + (index as f32 + 0.5) * row]);
                if let Some(view) = b.view() && let Some(skill) = view.selected_skill {
                    assert_eq!(view.monstats_id, monster);
                    assert_ne!(view.serial, original);
                    hits.insert((skill.skill_id, skill.monstats_slot));
                }
                // Press outside the list to close it if the row was a divider.
                click(&mut frame, &mut b, [1340.0, 285.0]);
            }
            assert!(hits.contains(&(211, 3)), "{monster}: {hits:?}");
            assert_eq!(hits.contains(&(87, 4)), monster != "doomknight2", "{monster}: {hits:?}");
            assert_eq!(hits.contains(&(212, 6)), monster != "doomknight2", "{monster}: {hits:?}");
            println!("BE5 {monster} original widget actions={hits:?}");
        }
        b.close();
        assert!(b.preview_request().is_none());
    }

    #[test]
    #[ignore = "reads the installed Summoner rig and particle sources"]
    fn bestiary_skill_reuse_keeps_source_identity_and_drops_selection_state() {
        let root = installed_root();
        d2r_assets::gamefiles::require();
        let actor = load_preview_actor(&root, "summoner", None, None, &wgpu::Limits::default()).unwrap();
        let legacy = root.join(".local/extracted");
        let read = |path: &str| d2r_assets::gamefiles::read_under(&legacy, path).map_err(|e| e.to_string());
        let cast = skills::glacial::GlacialCast::load(&read, "summoner", 55, &actor.entity_path, &actor.set).unwrap();
        let resources = skills::glacial::fx::GlacialResources::load(&root, &cast).unwrap();
        let source = Arc::clone(resources.sources());

        let skill = ActivityChoice::Named(SelectedSkill { skill_id: 55, monstats_slot: 1 });
        let mut view = BestiaryView::default();
        let activity = view.activity.insert(Activity {
            serial: 41, monster: "summoner".into(), entity: actor.entity_path.clone(), skill,
            state: SkillRead::Ready(Box::new(PreparedSkill::Glacial(cast, resources, None))),
            direction: [0., 1.], framing_yaw: 0., projectile_fit: None, projectile_target: None,
            previous_elapsed: Some(1.), skull: None, receiver_hit: Default::default(),
        });
        activity.receiver_hit.contact(0., 0.5);
        view.clear_activity();
        assert!(view.activity.is_none());
        assert!(view.skill_sources.take("fallenshaman6", &actor.entity_path, skill, 42).is_none());
        assert!(view.skill_sources.take("summoner", "another/rig.json", skill, 42).is_none());
        let Some(SkillRead::Ready(prepared)) = view.skill_sources.take("summoner", &actor.entity_path, skill, 42) else {
            panic!("same rig and skill should reuse sources after deselection");
        };
        let PreparedSkill::Glacial(_, resources, preview) = prepared.as_ref() else { panic!("wrong retained skill") };
        assert!(Arc::ptr_eq(&source, resources.sources()));
        assert!(preview.is_none());
        assert!(view.skill_sources.take("summoner", &actor.entity_path, skill, 43).is_none());
    }

    #[test]
    #[ignore = "reads the installed Diablo rig and five source abilities"]
    fn bestiary_skill_reuse_retains_all_visited_diablo_choices() {
        let root = installed_root();
        let game = d2r_assets::gamefiles::require();
        let read = |path: &str| game.read(path).map_err(|e| format!("{path}: {e}"));
        let actor = load_preview_actor(&root, "diablo", None, None, &wgpu::Limits::default()).unwrap();
        let mut cache = SkillSources::default();
        let mut first_source = None;
        for (index, id) in [193, 194, 195, 197, 198].into_iter().enumerate() {
            let monstats_slot = index as u8 + 1;
            let selected = SelectedSkill { skill_id: id, monstats_slot };
            assert!(supported_skill("diablo", selected));
            let prepared = if id == 198 {
                PreparedSkill::Run(skills::DiabRun::load(&read, "diablo", &actor.set).unwrap())
            } else {
                let cast = skills::diablo::DiabloCast::load(&read, "diablo", id, &actor.entity_path, &actor.set).unwrap();
                let resources = skills::diablo::DiabloResources::load(&root, &cast, &actor.set).unwrap();
                if index == 0 {
                    first_source = Some(Arc::clone(resources.sources()));
                }
                PreparedSkill::Diablo(PreparedDiablo {
                    cast, resources, preview: None, prisons: Default::default(),
                })
            };
            cache.retain(Activity {
                serial: index as u64, monster: "diablo".into(), entity: actor.entity_path.clone(),
                skill: ActivityChoice::Named(selected), state: SkillRead::Ready(Box::new(prepared)),
                direction: [0., 1.], framing_yaw: 0., projectile_fit: None, projectile_target: None,
                previous_elapsed: None, skull: None, receiver_hit: Default::default(),
            });
        }
        assert_eq!(cache.0.len(), 5);
        let first = ActivityChoice::Named(SelectedSkill { skill_id: 193, monstats_slot: 1 });
        let Some(SkillRead::Ready(revisited)) = cache.take("diablo", &actor.entity_path, first, 10) else {
            panic!("DiabLight source should survive four other skill choices");
        };
        let PreparedSkill::Diablo(revisited) = revisited.as_ref() else { panic!("same Diablo source expected") };
        assert!(Arc::ptr_eq(revisited.resources.sources(), &first_source.unwrap()));
        assert!(revisited.preview.is_none());
        assert_eq!(revisited.prisons.live(), 0);
    }

    #[test]
    fn bestiary_glacial_picker_offers_the_two_installed_activities() {
        let summoner = SelectedSkill { skill_id: 55, monstats_slot: 1 };
        let ice_shaman = SelectedSkill { skill_id: 348, monstats_slot: 2 };
        assert!(supported_skill("summoner", summoner));
        assert!(supported_skill("fallenshaman6", ice_shaman));
        assert!(!supported_skill("summoner", ice_shaman));
        assert!(!supported_skill("fallenshaman3", ice_shaman));
    }

    #[test]
    fn bestiary_projectile_framing_keeps_the_head_and_fits_the_source_extents() {
        let head = [0.2, 6., -0.3];
        let body = orbit_envelope(&[[-1., 0., 0.], [1., 7., 0.]], [0.; 3]);
        let fit = OrbitFit { envelope: &body, origin: [0.; 3], stance: [0.; 3], focus: head,
            strip: 0.44, fill: FILL, target_h: 603, floor_only: true };
        let (view, projection) = local_preview_camera(&fit, 1072, 603, 0., 0., 1.).unwrap();
        for heading in [-1., 1.] {
            let effect = [[heading * 10., 12., 26.], [heading * 7., 7., 20.], [-1., 10., -1.]];
            let scale = projectile_distance_scale(&effect, head, &view, &projection, fit.strip).unwrap();
            assert!(scale > 1.);
            let mut adjusted = view;
            extend_orbit(&mut adjusted, &projection, head, scale);
            assert!(project_point(head, &adjusted, &projection).unwrap().iter().all(|x| x.abs() < 1e-4));
            for point in effect {
                let [x, y] = project_point(point, &adjusted, &projection).unwrap();
                assert!(x.abs() < 0.95 * fit.strip && y.abs() < 0.95);
            }
            let (mut manual_view, manual_projection) = local_preview_camera(&fit, 1072, 603, 0.25, 3., 1.6).unwrap();
            extend_orbit(&mut manual_view, &manual_projection, head, scale);
            assert!(project_point(head, &manual_view, &manual_projection).unwrap().iter().all(|x| x.abs() < 1e-4));
            assert_ne!(manual_projection[5], projection[5]);
        }
    }

    #[test]
    fn bestiary_particle_skill_clock_begins_after_a_delayed_first_draw() {
        let first = Instant::now();
        let drawn = first + std::time::Duration::from_secs(2);
        let second = drawn + std::time::Duration::from_millis(20);
        let start = preview_start(None, first, drawn, true);
        assert_eq!((second - start).as_millis(), 20);
        assert_eq!(preview_start(Some(start), second, second, true), start);
        assert_eq!(preview_start(None, first, drawn, false), first);
    }

    #[test]
    #[ignore = "reads the installed Blood Raven and bow rigs"]
    fn bestiary_blood_raven_source_bow() {
        let root = PathBuf::from(std::env::var_os("D2R_ROOT").expect("repository root"));
        d2r_assets::gamefiles::require();
        // The classic catalogue can ask for RH/lit even though the HD torso owns this bow.
        let loaded = load_preview_actor(&root, "bloodraven", Some(("RH".into(), "lit".into())), None, &wgpu::Limits::default()).unwrap();
        let bow = loaded.weapon.as_ref().unwrap_or_else(|| panic!("{}", loaded.note));
        assert_eq!(loaded.selected_weapon, Some(("TR".into(), "hvy".into())));
        assert_eq!(loaded.set.bone_names()[bow.socket], "L_weapon_attach");
        assert_eq!([bow.local[0], bow.local[5], bow.local[10]], [0.8; 3]);
        assert_eq!(bow.model_count, 1);
        assert!(!bow.source_rest_pose);
        let animation = bow.animation.as_ref().unwrap();
        assert!(animation.rig.model.ends_with("/corrupt_rogue_bow_lod0.model"));
        let (idle, _) = animation.sample("neutral", 0.).unwrap();
        let (attack, release) = animation.sample("attack1", 0.2).unwrap();
        assert_eq!(idle, "neutral_rogue_bow");
        assert_eq!(attack, "attack1_rogue_bow");
        assert_eq!(release, 0.2);
        assert_ne!(animation.rig.rows(&attack, 0.).unwrap(), animation.rig.rows(&attack, release).unwrap());
        assert_ne!(loaded.set.pose_matrices("attack1", 0.).unwrap().world[bow.socket],
            loaded.set.pose_matrices("attack1", release).unwrap().world[bow.socket]);
        println!("Blood Raven bow {}: source torso/hvy, L_weapon_attach, scale 0.8, {idle} and {attack} through release", animation.rig.model);
    }

    #[test]
    #[ignore = "reads Flavie's installed actor and bow state machines"]
    fn bestiary_npc_flavie_source_bow() {
        let root = PathBuf::from(std::env::var_os("D2R_ROOT").expect("repository root"));
        d2r_assets::gamefiles::require();
        let loaded = load_preview_actor(&root, "navi", Some(("LH".into(), "lbw".into())), None, &wgpu::Limits::default()).unwrap();
        let bow = loaded.weapon.as_ref().unwrap_or_else(|| panic!("{}", loaded.note));
        assert_eq!(loaded.selected_weapon, Some(("TR".into(), "lit".into())));
        assert_eq!(loaded.set.bone_names()[bow.socket], "L_weapon_attach");
        assert_eq!(bow.local, glam::Mat4::IDENTITY.to_cols_array());
        assert_eq!(bow.model_count, 1);
        assert!(!bow.source_rest_pose);
        let animation = bow.animation.as_ref().unwrap();
        assert!(animation.rig.model.ends_with("/long_bow_lod0.model"));
        let (idle, _) = animation.sample("neutral", 0.).unwrap();
        let (attack, at) = animation.sample("attack1", 0.2).unwrap();
        assert_ne!(idle, attack);
        assert_ne!(animation.rig.rows(&attack, 0.).unwrap(), animation.rig.rows(&attack, at).unwrap());
        assert_ne!(loaded.set.pose_matrices("attack1", 0.).unwrap().world[bow.socket],
            loaded.set.pose_matrices("attack1", at).unwrap().world[bow.socket]);
        println!("Flavie bow {}: source torso/lit, L_weapon_attach, {idle} and {attack} at {at}", animation.rig.model);
    }

    #[test]
    fn bestiary_stage_effect_proxy_round_trips_the_captured_colour() {
        let module = naga::front::wgsl::parse_str(&format!("{STAGE_COMMON}{SHADER}")).unwrap();
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module).unwrap();
        let aces = |x: f32| (x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0., 1.);
        for y in [0., 0.003, 0.04, 0.17, 0.53, 0.98, 1.] {
            let (a, b) = (2.51 - 2.43 * y, 0.03 - 0.59 * y);
            let proxy = ((b * b + 0.56_f32 * a * y).sqrt() - b) / (2. * a);
            assert!((aces(proxy) - y).abs() < 1e-6);
            assert!(aces(proxy * 0.75 + 0.5) > aces(proxy * 0.75));
        }
    }

    #[test]
    fn bestiary_bank_reserves_the_skill_core_before_binding_the_actor() {
        assert_eq!(preview_bank_slots(0), 3);
        assert_eq!(preview_bank_slots(1), 5);
        // A two-model weapon and a shield each need room for donor and packed root banks.
        assert_eq!(preview_bank_slots(3), 9);
    }

    #[test]
    fn bestiary_headless_focus_uses_the_first_upper_body_bounds() {
        let points = [[-3., 0., 0.], [4., 1., 6.], [-1., 4., 1.], [3., 6., 3.]];
        assert_eq!(upper_body_focus(points.into_iter(), [0.; 3]), [1., 5., 2.]);
    }

    #[test]
    fn orbit_lens_keeps_headless_zoom_on_body_axis_and_preserves_head_joint() {
        let origin = [10., 2., 20.];
        let reference = [[-5., 0., -2.], [1., 6., 2.], [-4., 5., -1.], [2., 6., 1.]];
        let focus = [-1.5, 5.5, 0.2];
        let axis = [0.25, 3.0, -0.4];
        let fit = OrbitFit { envelope: &reference, origin, stance: origin, focus, strip: 0.5, fill: FILL, target_h: 603, floor_only: true };
        let headless = OrbitLens::new(&fit, FocusCrop::Body(&reference), 1072, 603, Some(axis), false).unwrap();
        assert_eq!([headless.pivot(1.)[0], headless.pivot(1.)[2]], [origin[0] + axis[0], origin[2] + axis[2]]);
        assert_eq!(headless.pivot(2.), [origin[0] + axis[0], origin[1] + focus[1], origin[2] + axis[2]]);
        let headed = OrbitLens::new(&fit, FocusCrop::Body(&reference), 1072, 603, Some(axis), true).unwrap();
        assert_eq!(headed.pivot(2.), add(origin, focus));
    }

    #[test]
    fn merge_effect_layers_preserves_ambient_and_secondary_transmissions() {
        assert_eq!(merge_effect_layers::<u32>(None, None), (None, None));
        assert_eq!(merge_effect_layers(Some(Some(1)), None), (Some(Some(1)), None));
        assert_eq!(merge_effect_layers(None, Some(Some(2))), (Some(Some(2)), None));
        assert_eq!(merge_effect_layers(Some(Some(1)), Some(Some(2))), (Some(Some(1)), Some(2)));
        assert_eq!(merge_effect_layers(Some(None), Some(Some(2))), (Some(Some(2)), None));
        assert_eq!(merge_effect_layers(Some(Some(1)), Some(None)), (Some(Some(1)), None));
        assert_eq!(merge_effect_layers::<u32>(Some(None), Some(None)), (Some(None), None));
    }

    #[test]
    fn bestiary_focus_prefers_source_head_joints_over_attachment_and_effect_bones() {
        assert_eq!(preview_head_socket(&["head_attach", "neck_bind_jnt", "head_bind_jnt"]), Some(2));
        assert_eq!(preview_head_socket(&["C_SpiritNeck_spirit_head", "head_main_00_M_JNT", "hornHead_FX_JNT"]), Some(1));
        assert_eq!(preview_head_socket(&["neck", "head"]), Some(1));
        assert_eq!(preview_head_socket(&["DemonNeck_neck0", "DemonNeck_neck1", "DemonNeck_neck2", "L_eyeball", "jaw"]), Some(2));
        assert_eq!(preview_head_socket(&["root", "chain_05_bind_jnt", "wood_A_01_bind_jnt"]), None);
    }

    #[test]
    fn the_camera_frames_the_bounds_in_front() {
        let ((w, h), (u0, u1)) = target_size(950., 1200.);
        assert_eq!((w * 9, h), (h * 16, 1206));
        let corners: Vec<[f32; 3]> = (0..8).map(|c| [if c & 1 == 0 { -1. } else { 1. }, if c & 2 == 0 { 0. } else { 4. }, if c & 4 == 0 { -1. } else { 1. }]).collect();
        let (v, p, reached) = camera(&corners, [0.; 3], u1 - u0, w as f32 / h as f32);
        let (fill, _) = reached.unwrap();
        assert!((fill - FILL).abs() < 0.02, "{fill}");
        let (cx, cy, _, _) = projected_fill(&corners, [0.; 3], &v, &p, u1 - u0).unwrap();
        assert!(cx.abs() < 0.02 && cy.abs() < 0.02, "centred {cx} {cy}");
        let m = d2r_render::map_viewer::mul(&v, &p);
        for c in [[-1., 0., -1.], [1., 4., 1.], [0., 2., 0.], [1., 0., -1.], [-1., 4., 1.]] {
            let q = d2r_render::map_viewer::transform([c[0], c[1], c[2], 1.], &m);
            assert!(q[3] > 0., "in front {c:?}");
            let (x, y) = (q[0] / q[3], q[1] / q[3]);
            // inside the centre strip of the 16:9 target
            let u = x * 0.5 + 0.5;
            assert!(u >= u0 && u <= u1 && y.abs() <= 1., "inside the view {c:?}: {u} ({u0}..{u1}) {y}");
        }
    }

    #[test]
    fn raw20_positions_decode_and_directions_cover_the_sphere() {
        // the encoder's form: q = round(p / k * 32767), w with k = exp2(13 w / 32767)
        let w: i16 = 900;
        let k = (13. * (w as f32 / 32767.)).exp2();
        let p = [0.3f32, -0.7, 0.05];
        let mut v = Vec::new();
        for c in p {
            v.extend_from_slice(&(((c / k) * 32767.).round() as i16).to_le_bytes());
        }
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&[0u8; 12]);
        let d = raw20_position(&v);
        assert!((0..3).all(|i| (d[i] - p[i]).abs() < k / 32767.), "{d:?}");
        let dirs = fibonacci_dirs(CLOUD_DIRS);
        for axis in [[1., 0., 0.], [-1., 0., 0.], [0., 1., 0.], [0., -1., 0.], [0., 0., 1.], [0., 0., -1.]] {
            let best = dirs.iter().map(|n| n[0] * axis[0] + n[1] * axis[1] + n[2] * axis[2]).fold(f32::MIN, f32::max);
            assert!(best > 0.95, "{axis:?} {best}");
        }
    }

    #[test]
    fn the_target_is_16_by_9_and_capped() {
        let ((w, h), _) = target_size(1900., 2400.);
        assert_eq!((w, h), (3840, 2160));
        let ((w, h), (u0, u1)) = target_size(475., 600.);
        assert_eq!((w, h), (1072, 603));
        assert!((u1 - u0 - 475. / 600. * 603. / 1072.).abs() < 1e-5);
    }

}

#[path = "bestiary_skills.rs"]
mod skills;

#[path = "bestiary_projectile_render.rs"]
mod projectile_render;

#[cfg(test)]
#[path = "bestiary_census.rs"]
mod census;

#[cfg(test)]
#[path = "bestiary_hair_census.rs"]
mod hair_census;

#[path = "bestiary_curse_target.rs"]
mod curse_target;

#[path = "bestiary_fx.rs"]
mod fx;
#[path = "bestiary_fallen_death.rs"]
mod fallen_death;
#[path = "bestiary_timed_fx.rs"]
mod timed_fx;

/// Client test seam of the SpawnVFX translation offset callers (not in the viewer copy).
#[doc(hidden)]
#[path = "bestiary_clipfx_seam.rs"]
pub mod clipfx_seam;
pub use fx::monster_fx_seam;
#[doc(hidden)]
pub use fx::fallen_decals::death_decal_seam;
#[doc(hidden)]
pub use fx::mounted_helm::controls as helm_fx;
#[doc(hidden)]
#[path = "bestiary_helm_fit.rs"]
pub mod helm_fit;
#[doc(hidden)]
pub use skills::curse::fx::knight_receiver_seam;
/// Client test seam of the plain monstats mode missiles (not in the viewer copy).
#[doc(hidden)]
#[path = "bestiary_mode_missile_seam.rs"]
pub mod mode_missile_seam;

/// Client test seam for camera orbit/zoom clamping and preview teardown checks.
#[doc(hidden)]
pub mod preview_seam {
    use super::*;

    pub fn orbit_lens_camera(yaw: f32, tilt_deg: f32, zoom: f32) -> ([f32; 16], [f32; 16], f32) {
        let envelope = [
            [-1.5, 0., -1.5], [1.5, 0., -1.5], [-1.5, 0., 1.5], [1.5, 0., 1.5],
            [-1.5, 6., -1.5], [1.5, 6., -1.5], [-1.5, 6., 1.5], [1.5, 6., 1.5],
        ];
        let fit = OrbitFit {
            envelope: &envelope,
            origin: [0.; 3],
            stance: [0.; 3],
            focus: [0., 5., 0.],
            strip: 1.,
            fill: FILL,
            target_h: 1080,
            floor_only: true,
        };
        let lens = OrbitLens::new(&fit, FocusCrop::Body(&envelope), 1920, 1080, Some([0., 3., 0.]), true)
            .expect("synthetic OrbitLens");
        let (view, proj) = lens.camera(yaw, tilt_deg, zoom);
        let applied_tilt = preview_tilt_from_view(&view);
        (view, proj, applied_tilt)
    }

    pub fn verify_activity_switch_and_release_teardown() {
        let mut view = BestiaryView::default();
        view.menu_open = true;
        view.showing_stone = true;
        view.clock = Some((1, Instant::now()));
        view.skill_source_actor = Some("diablo".into());
        let activity = view.activity.insert(Activity {
            serial: 1,
            monster: "diablo".into(),
            entity: "data/hd/character/enemy/diablo.json".into(),
            skill: ActivityChoice::GenericS2,
            state: SkillRead::Failed("synthetic".into()),
            direction: [0., 1.],
            framing_yaw: 0.5,
            projectile_fit: Some(ProjectileFit { viewport: (1920, 1080, 1.), distance_scale: 1.5 }),
            projectile_target: None,
            previous_elapsed: Some(0.25),
            skull: None,
            receiver_hit: Default::default(),
        });
        activity.receiver_hit.contact(0.1, 0.5);
        assert!(activity.receiver_hit.age(0.2, 0.5).is_some());

        // Switching animation/mode restarts serial and clears hit reaction, fit, and elapsed cursor.
        activity.restart(2, [1., 0.], 0.0);
        assert_eq!(activity.serial, 2);
        assert!(activity.projectile_fit.is_none());
        assert!(activity.previous_elapsed.is_none());
        assert_eq!(activity.receiver_hit.age(0.2, 0.5), None);

        // Releasing unit tears down activity, cached skill sources, clock, actor tracking, and orbit lens.
        view.release_unit();
        assert!(view.activity.is_none());
        assert!(view.skill_sources.0.is_empty());
        assert!(view.skill_source_actor.is_none());
        assert!(view.clock.is_none());
        assert!(view.orbit_lens.is_none());
        assert!(view.loaded.is_none());
        assert!(view.pending.is_none());
        assert!(view.key.is_none());
        assert!(view.targets.is_none());
        assert!(view.drawn.is_none());
    }

    pub fn verify_ghostly_surface_swap_state_machine() {
        use super::ghostly_prep::{Swap, swap};
        assert_eq!(swap(true, false, false, || unreachable!()), Ok(Swap::Keep));
        assert_eq!(swap(true, false, true, || unreachable!()), Ok(Swap::ShowGhostly));
        assert_eq!(swap(false, true, true, || Ok(false)), Ok(Swap::Keep));
        assert_eq!(swap(false, true, true, || Ok(true)), Ok(Swap::ShowNormal));
        // Rapid toggle back to Ghostly before Normal finishes swaps nothing.
        assert_eq!(swap(true, true, true, || unreachable!()), Ok(Swap::Keep));
    }

    pub fn verify_palette_selection_for_installed(
        tables: &d2r_bestiary::Tables,
        monster: &str,
        rank: d2r_bestiary::modifiers::Rank,
        difficulty: usize,
        named_row: Option<usize>,
        requested: Option<u8>,
    ) -> Option<d2r_bestiary::palette::Selection> {
        d2r_bestiary::palette::select_encounter(tables, monster, rank, difficulty, named_row, requested)
    }
}
