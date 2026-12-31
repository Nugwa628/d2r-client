//! Client bridge for live Authentic Diablo II Legacy 2D Graphics Mode (`G` toggle).
//!
//! Synchronizes live connected session state (local hero, equipped item codes & colors,
//! confirmed unit state IDs for auras/curses/shrines/tints, monsters/NPCs/hirelings/summons/bosses
//! with ranks & `0xAC` part variants, world objects & portals, ground items, other players,
//! hero/peer/monster skill casts, server-revealed missiles, Legacy Video Options, and `G` key
//! toggling) into `d2r_render::world_host::legacy::LegacyWorldView` while keeping the 3D
//! `WorldScene` warm for instantaneous 1-frame HD <-> Legacy switching.

use std::time::Instant;

use d2r_ui::options::store::{self, display as disp_opts};

/// Reads the clamped [`disp_opts::LegacyVideoOptions`] snapshot from the shared options store.
pub fn read_legacy_options(settings: &store::Shared) -> disp_opts::LegacyVideoOptions {
    settings
        .read()
        .map(|s| disp_opts::LegacyVideoOptions::from_store(&s))
        .unwrap_or_default()
}

#[cfg(feature = "world")]
fn resolve_widescreen(opts: &disp_opts::LegacyVideoOptions) -> bool {
    use d2r_render::d2r_legacy::blit::LegacyAspectMode;
    LegacyAspectMode::resolve(opts.widescreen) == LegacyAspectMode::WidescreenFit
}

#[cfg(not(feature = "world"))]
fn resolve_widescreen(opts: &disp_opts::LegacyVideoOptions) -> bool {
    std::env::var(disp_opts::LEGACY_ASPECT_ENV)
        .ok()
        .as_deref()
        .and_then(disp_opts::parse_legacy_aspect_env)
        .unwrap_or(opts.widescreen)
}

#[cfg(feature = "world")]
fn classic_geometry_for_options(
    opts: &disp_opts::LegacyVideoOptions,
    output: [u32; 2],
    widescreen: bool,
) -> ([f32; 4], [f32; 2]) {
    use d2r_render::d2r_legacy::blit::{compute_present_rect, LegacyAspectMode};
    use d2r_render::d2r_legacy::renderer::LegacyResolution;

    let aspect = if widescreen {
        LegacyAspectMode::WidescreenFit
    } else {
        LegacyAspectMode::Pillarbox4x3
    };
    let res = LegacyResolution::from_option_str(&opts.resolution);
    let (src_w, src_h) = res.effective_size((output[0], output[1]), aspect);
    let rect = compute_present_rect(src_w, src_h, output[0], output[1], aspect);
    (rect, [src_w as f32, src_h as f32])
}

#[cfg(not(feature = "world"))]
fn classic_geometry_for_options(
    opts: &disp_opts::LegacyVideoOptions,
    output: [u32; 2],
    widescreen: bool,
) -> ([f32; 4], [f32; 2]) {
    let (base_w, base_h) = if opts.resolution == "640x480" {
        (640u32, 480u32)
    } else {
        (800u32, 600u32)
    };
    let (dst_w, dst_h) = (output[0], output[1]);
    let (src_w, src_h) = if !widescreen || dst_w == 0 || dst_h == 0 {
        (base_w, base_h)
    } else {
        let max_w = (base_h * 16) / 9;
        let dw = u64::from(dst_w);
        let dh = u64::from(dst_h);
        let width = if dw * 9 >= dh * 16 {
            max_w
        } else if dw * 3 <= dh * 4 {
            base_w
        } else {
            ((u64::from(base_h) * dw) / dh) as u32
        };
        (width.clamp(base_w, max_w), base_h)
    };
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return ([0.0; 4], [src_w as f32, src_h as f32]);
    }
    let src_aspect = (src_w as f32) / (src_h as f32);
    let dst_aspect = (dst_w as f32) / (dst_h as f32);
    let (uv_scale, uv_offset) = if (dst_aspect - src_aspect).abs() < 1e-4 {
        ([1.0f32, 1.0], [0.0f32, 0.0])
    } else if dst_aspect > src_aspect {
        let scale_x = dst_aspect / src_aspect;
        ([scale_x, 1.0], [0.5 * (1.0 - scale_x), 0.0])
    } else {
        let scale_y = src_aspect / dst_aspect;
        ([1.0, scale_y], [0.0, 0.5 * (1.0 - scale_y)])
    };
    let dw = dst_w as f32;
    let dh = dst_h as f32;
    let x0 = (-uv_offset[0] / uv_scale[0]) * dw;
    let x1 = ((1.0 - uv_offset[0]) / uv_scale[0]) * dw;
    let y0 = (-uv_offset[1] / uv_scale[1]) * dh;
    let y1 = ((1.0 - uv_offset[1]) / uv_scale[1]) * dh;
    (
        [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)],
        [src_w as f32, src_h as f32],
    )
}

fn classic_ui_mode_for_options_with_aspect(
    opts: &disp_opts::LegacyVideoOptions,
    output: [u32; 2],
    widescreen: bool,
) -> d2r_ui::assets::UiMode {
    if !opts.active {
        return d2r_ui::assets::UiMode::Hd;
    }
    let (rect, ref_size) = classic_geometry_for_options(opts, output, widescreen);
    d2r_ui::assets::UiMode::classic(
        d2r_ui::draw::Rect::new(rect[0], rect[1], rect[2], rect[3]),
        ref_size,
    )
}

pub fn classic_ui_mode_for_options(
    opts: &disp_opts::LegacyVideoOptions,
    output: [u32; 2],
) -> d2r_ui::assets::UiMode {
    classic_ui_mode_for_options_with_aspect(opts, output, resolve_widescreen(opts))
}

/// Toggles `display.legacy_active` cleanly via `d2r_options::display::toggle_legacy_mode`
/// without disturbing unrelated pending Options edits or HD video settings.
pub fn toggle_legacy_mode_live(settings: &store::Shared, allowed: bool) -> Option<bool> {
    if !allowed {
        return None;
    }
    let mut s = settings.write().ok()?;
    match disp_opts::toggle_legacy_mode(&mut s, true) {
        Ok(active) => {
            println!(
                "d2r-client: Legacy 2D graphics mode {} (Legacy Toggle key)",
                if active { "ON" } else { "OFF (3D HD)" }
            );
            Some(active)
        }
        Err(e) => {
            eprintln!("d2r-client: legacy mode toggle persistence error: {e}");
            let next = !s.get_bool(disp_opts::ids::LEGACY_ACTIVE);
            s.set(disp_opts::ids::LEGACY_ACTIVE, serde_json::Value::Bool(next));
            Some(next)
        }
    }
}

/// Optional timestamped live `G` toggle schedule parsed from `D2R_LEGACY_TOGGLE_AT`
/// (comma-separated seconds after world ready, e.g. `"4.0,14.0,19.0"`).
#[derive(Clone, Debug, Default)]
pub struct LegacyToggleSchedule {
    times_s: Vec<f32>,
    next_idx: usize,
    ready_at: Option<Instant>,
}

impl LegacyToggleSchedule {
    pub fn from_env() -> Self {
        let raw = std::env::var("D2R_LEGACY_TOGGLE_AT").unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Self {
        let mut times_s: Vec<f32> = raw
            .split([',', ';'])
            .filter_map(|part| part.trim().parse::<f32>().ok())
            .filter(|t| t.is_finite() && *t >= 0.0)
            .collect();
        times_s.sort_by(|a, b| a.total_cmp(b));
        Self {
            times_s,
            next_idx: 0,
            ready_at: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.times_s.is_empty()
    }

    /// Returns `true` when the next scheduled toggle timestamp has elapsed since `world_ready`.
    pub fn poll(&mut self, world_ready: bool, now: Instant) -> bool {
        if self.next_idx >= self.times_s.len() {
            return false;
        }
        if !world_ready {
            return false;
        }
        let start = *self.ready_at.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        if elapsed >= self.times_s[self.next_idx] {
            self.next_idx += 1;
            true
        } else {
            false
        }
    }
}

/// Parses a difficulty string (`"normal"`, `"nightmare"`, `"hell"`, `"0".."2"`) to `0..=2`.
pub fn parse_difficulty_index(word: &str) -> u8 {
    match word.trim().to_ascii_lowercase().as_str() {
        "nightmare" | "1" => 1,
        "hell" | "2" => 2,
        _ => 0,
    }
}

/// Resolves the classic Legacy 2D viewport aspect mode from `D2R_LEGACY_ASPECT`
/// (`Pillarbox4x3` default, or `WidescreenFit` for `widescreen`/`stretch`/`fit`).
pub fn legacy_aspect_from_env() -> d2r_ui::legacy_assets::LegacyAspectMode {
    match std::env::var("D2R_LEGACY_ASPECT").ok().as_deref() {
        Some("widescreen" | "stretch" | "fit") => {
            d2r_ui::legacy_assets::LegacyAspectMode::WidescreenFit
        }
        _ => d2r_ui::legacy_assets::LegacyAspectMode::Pillarbox4x3,
    }
}

/// Returns the exact [`d2r_ui::legacy_assets::LegacyUiSpace`] aligned 1:1 with the active
/// `LegacyBlitPass` viewport, falling back cleanly to `800x600` (or `640x480` per `opts`)
/// before the first Legacy 2D world frame or in worldless test harnesses.
pub fn legacy_ui_space(
    active_viewport: Option<d2r_ui::legacy_assets::LegacyViewport>,
    opts: &disp_opts::LegacyVideoOptions,
    dst_size: [u32; 2],
) -> d2r_ui::legacy_assets::LegacyUiSpace {
    let dst = (dst_size[0].max(1), dst_size[1].max(1));
    if let Some(mut vp) = active_viewport {
        vp.dst_size = dst;
        return d2r_ui::legacy_assets::LegacyUiSpace::new(vp);
    }
    let widescreen = resolve_widescreen(opts);
    let (_, ref_size) = classic_geometry_for_options(opts, [dst.0, dst.1], widescreen);
    let src = (
        ref_size[0].round().max(1.0) as u32,
        ref_size[1].round().max(1.0) as u32,
    );
    let aspect = if widescreen {
        d2r_ui::legacy_assets::LegacyAspectMode::WidescreenFit
    } else {
        d2r_ui::legacy_assets::LegacyAspectMode::Pillarbox4x3
    };
    d2r_ui::legacy_assets::LegacyUiSpace::from_sizes(src, dst, aspect)
}

#[cfg(feature = "world")]
pub use live::LegacyClientBridge;
#[cfg(feature = "world")]
pub(super) use live::cast_rates;

#[cfg(feature = "world")]
mod live {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use d2_gs::d2gs::Position;
    use d2r_assets::monster_catalog::parts::PartChoice;
    use d2r_render::d2r_legacy::blit::LegacyAspectMode;
    use d2r_render::d2r_legacy::cof::{delta_to_dir64, Component};
    use d2r_render::d2r_legacy::tints::{
        EquipSlot, EquippedItem, MonsterRank as LegacyMonsterRank,
    };
    use d2r_render::equip::colour::ColourItem;
    use d2r_render::locomotion::{HeroMotion, Locomotion};
    use d2r_render::world_frame::unit_overlay::StagedOverlayOwner;
    use d2r_render::world_frame::{CastRates, OtherPlayer, OtherPlayerPose};
    use d2r_render::world_host::legacy::{
        LegacyAction, LegacyFrameInput, LegacyFrameOutput, LegacyGroundItemInput, LegacyHeroInput,
        LegacyHeroMode, LegacyMissileInput, LegacyMonsterInput, LegacyObjectInput,
        LegacyOtherPlayerInput, LegacyOverlayTracker, LegacySkillCastEvent, LegacyUiViewport,
        LegacyWorldView,
    };
    use d2r_ui::options::store::display::LegacyVideoOptions;

    use crate::ground_pick::GroundItemView;
    use crate::monster_motion::MonsterPath;
    use crate::monster_view::ActorKey;
    use crate::monsters::{MonsterInstance, MonsterRank};
    use crate::presentation::window::overhead::OverheadTarget;
    use crate::presentation::world_view::{actor_of_supplier, FrameBounds};
    use crate::world_feed::{MissileView, UnitCommand, WorldIdentity};

    type WornColoursMap = BTreeMap<u32, Vec<(String, ColourItem)>>;

    #[derive(Clone, Debug)]
    struct SyncedMonster {
        class_id: u32,
        monstats_id: Option<String>,
        unit_id: u32,
        subtile: [f32; 2],
        path: Option<MonsterPath>,
        path_synced_at: Instant,
        destination: Option<[f32; 2]>,
        dir64: u8,
        mode: u8,
        mode_started: Instant,
        rank: LegacyMonsterRank,
        superunique_key: Option<String>,
        name_seed: u16,
        ghostly: bool,
        component_overrides: Vec<(Component, String)>,
        frozen: bool,
        faded: bool,
        color_shift: Option<u32>,
        last_cast_rev: Option<u64>,
        is_npc: bool,
    }

    #[derive(Clone, Debug)]
    struct SyncedObject {
        objects_record: i32,
        subtile: [f32; 2],
        mode: u8,
        mode_started: Instant,
    }

    #[derive(Clone, Copy, Debug)]
    struct QueuedCast {
        event: LegacySkillCastEvent,
        queued_at: Instant,
    }

    /// A local cast whose action pose is not resolved yet (that needs the open view and the worn items).
    #[derive(Clone, Copy, Debug)]
    struct PendingAction {
        skill: u32,
        rates: CastRates,
        started: Instant,
    }

    /// states.txt `whirlwind`.
    const STATE_WHIRLWIND: u32 = 174;

    /// A player's running action pose.
    #[derive(Clone, Debug)]
    pub(super) struct ActionPose {
        action: LegacyAction,
        started: Instant,
        /// The unit stood still since the start: from then on, walking ends the action.
        stood: bool,
        /// The unit moved since the start: a travelling action ends its repeating part on arrival.
        moved: bool,
    }

    impl ActionPose {
        /// Starts `action`. A held channel cast again while it still plays waits on its hold row instead of
        /// raising the hands again (the server rewinds the sequence to that row on every held command).
        pub(super) fn start(action: LegacyAction, at: Instant, previous: Option<&Self>) -> Self {
            let mut pose = Self { action, started: at, stood: false, moved: false };
            if let Some(old) = previous.filter(|old| old.action == pose.action && old.frame(at).is_some()) {
                if let Some(hold) = pose.action.hold_s().map(Duration::from_secs_f32) {
                    let elapsed = at.saturating_duration_since(old.started).min(hold);
                    pose.started = at.checked_sub(elapsed).unwrap_or(at);
                }
            }
            pose
        }

        /// Repeats the travelling rows while the unit moves; on arrival the rest plays.
        fn step_travel(&mut self, now: Instant, moving: bool) {
            let Some(travel) = self.action.travel_s().map(Duration::from_secs_f32).filter(|t| !t.is_zero()) else {
                return;
            };
            let elapsed = now.saturating_duration_since(self.started);
            if moving {
                self.moved = true;
                if elapsed >= travel {
                    let into_round = Duration::from_nanos((elapsed.as_nanos() % travel.as_nanos()) as u64);
                    self.started = now.checked_sub(into_round).unwrap_or(now);
                }
            } else if std::mem::take(&mut self.moved) && elapsed < travel {
                self.started = now.checked_sub(travel).unwrap_or(now);
            }
        }

        fn frame(&self, now: Instant) -> Option<(LegacyHeroMode, u16)> {
            self.action.sample(now.saturating_duration_since(self.started).as_secs_f32())
        }

        /// The (mode, COF frame) at `now`; None when the action is over. `walking`: the unit is drawn walking;
        /// `whirling`: it has the Whirlwind state; `held`: the skill of the channel the player still holds.
        pub(super) fn step(
            &mut self,
            now: Instant,
            walking: bool,
            whirling: bool,
            held: Option<u32>,
        ) -> Option<(LegacyHeroMode, u16)> {
            self.stood |= !walking;
            if walking && self.stood && !self.action.travels() {
                return None;
            }
            self.step_travel(now, walking || whirling);
            if held == Some(self.action.skill) {
                if let Some(hold) = self.action.hold_s().map(Duration::from_secs_f32) {
                    if now.saturating_duration_since(self.started) > hold {
                        self.started = now.checked_sub(hold).unwrap_or(now);
                    }
                }
            }
            self.frame(now)
        }
    }

    /// The rates of a cast: unknown ones are the unmodified 100%.
    pub fn cast_rates(fcr: Option<u32>, attack: Option<d2r_render::attack::AttackRates>) -> CastRates {
        CastRates { fcr: fcr.unwrap_or(0), attack: attack.unwrap_or_default() }
    }

    fn is_walking(mode: LegacyHeroMode) -> bool {
        matches!(mode, LegacyHeroMode::Walk | LegacyHeroMode::Run)
    }

    #[derive(Clone, Debug)]
    struct TrackedPeer {
        subtile: [f32; 2],
        dir64: u8,
        /// The locomotion, death or standing mode under a running action.
        mode: LegacyHeroMode,
        mode_started: Instant,
        last_cast_serial: Option<u32>,
        pending_action: Option<PendingAction>,
        action: Option<ActionPose>,
        /// The action's (mode, COF frame) of this render frame.
        action_frame: Option<(LegacyHeroMode, u16)>,
    }

    /// Starts a pending cast and steps the running action of one player over its locomotion or life mode `base`.
    fn step_action(
        pending: &mut Option<PendingAction>,
        action: &mut Option<ActionPose>,
        now: Instant,
        base: LegacyHeroMode,
        whirling: bool,
        held: Option<u32>,
        resolve: impl FnOnce(u32, CastRates) -> Option<LegacyAction>,
    ) -> Option<(LegacyHeroMode, u16)> {
        if let Some(cast) = pending.take() {
            *action = resolve(cast.skill, cast.rates)
                .map(|a| ActionPose::start(a, cast.started, action.as_ref()));
        }
        let frame = action
            .as_mut()
            .filter(|_| base.is_alive())
            .and_then(|a| a.step(now, is_walking(base), whirling, held));
        if frame.is_none() {
            *action = None;
        }
        frame
    }

    /// Live client bridge attached to `WorldView` so toggling `G` switches instantaneously
    /// between 3D HD and classic 2D without dropping or reloading the 3D scene.
    pub struct LegacyClientBridge {
        view: Option<LegacyWorldView>,
        init_failed: bool,
        epoch: Instant,
        monsters: HashMap<u64, SyncedMonster>,
        objects: HashMap<u64, SyncedObject>,
        revealed_missiles: Vec<MissileView>,
        pending_casts: Vec<QueuedCast>,
        overlay_tracker: LegacyOverlayTracker,
        overlay_durations_seeded: HashSet<u32>,
        unit_states: HashMap<(u8, u32), Vec<u32>>,
        local_worn: Vec<(String, String)>,
        worn_colours: Option<Arc<WornColoursMap>>,
        peers: HashMap<(u32, u32), TrackedPeer>,
        last_hero_subtile: Option<[f32; 2]>,
        last_hero_dir64: u8,
        last_hero_mode: LegacyHeroMode,
        hero_mode_started: Instant,
        pending_action: Option<PendingAction>,
        hero_action: Option<ActionPose>,
        held_skill: Option<u32>,
        last_output: Option<LegacyFrameOutput>,
        last_opts: Option<LegacyVideoOptions>,
        aspect_override: Option<LegacyAspectMode>,
    }

    impl Default for LegacyClientBridge {
        fn default() -> Self {
            let now = Instant::now();
            Self {
                view: None,
                init_failed: false,
                epoch: now,
                monsters: HashMap::new(),
                objects: HashMap::new(),
                revealed_missiles: Vec::new(),
                pending_casts: Vec::new(),
                overlay_tracker: LegacyOverlayTracker::new(),
                overlay_durations_seeded: HashSet::new(),
                unit_states: HashMap::new(),
                local_worn: Vec::new(),
                worn_colours: None,
                peers: HashMap::new(),
                last_hero_subtile: None,
                last_hero_dir64: 0,
                last_hero_mode: LegacyHeroMode::TownNeutral,
                hero_mode_started: now,
                pending_action: None,
                hero_action: None,
                held_skill: None,
                last_output: None,
                last_opts: None,
                aspect_override: None,
            }
        }
    }

    fn monster_pose_at(m: &SyncedMonster, now: Instant) -> ([f32; 2], u8) {
        let pos = m.path.as_ref().map_or(m.subtile, |p| {
            let dt_ms = now.saturating_duration_since(m.path_synced_at).as_millis() as u64;
            p.at(p.since_ms.saturating_add(dt_ms))
        });
        let dir64 = m
            .destination
            .and_then(|dst| {
                let dx = dst[0] - pos[0];
                let dy = dst[1] - pos[1];
                (dx * dx + dy * dy > 0.04).then(|| delta_to_dir64(dx, dy))
            })
            .unwrap_or(m.dir64);
        (pos, dir64)
    }

    pub(super) fn project_overhead_points(
        roots: &[(usize, OverheadTarget, [f32; 3])],
        out: &LegacyFrameOutput,
        extent: [u32; 2],
    ) -> Vec<(usize, [f32; 2])> {
        if extent.contains(&0) {
            return Vec::new();
        }
        let rect_on_screen = |r: [f32; 4]| {
            r.iter().all(|v| v.is_finite())
                && r[2] > 0.0
                && r[3] > 0.0
                && r[0] < extent[0] as f32
                && r[1] < extent[1] as f32
                && r[0] + r[2] > 0.0
                && r[1] + r[3] > 0.0
        };
        roots
            .iter()
            .filter_map(|&(i, target, root)| {
                if let OverheadTarget::Object(guid) = target {
                    let &(_, pixel) = out.object_roots.iter().find(|(key, _)| *key as u32 == guid)?;
                    let inside = pixel.iter().all(|v| v.is_finite())
                        && pixel[0] >= 0.0
                        && pixel[1] >= 0.0
                        && pixel[0] < extent[0] as f32
                        && pixel[1] < extent[1] as f32;
                    return inside.then_some((i, pixel));
                }
                let drawn = match target {
                    OverheadTarget::Local => true,
                    OverheadTarget::OtherPlayer(id) => out
                        .player_bounds
                        .iter()
                        .any(|&(pid, r)| pid == id && rect_on_screen(r)),
                    OverheadTarget::Monster(key) => out.unit_bounds.iter().any(|&(supplier, r)| {
                        actor_of_supplier(supplier) == Some(key) && rect_on_screen(r)
                    }),
                    OverheadTarget::Object(_) => false,
                };
                if !drawn || !root[0].is_finite() || !root[2].is_finite() {
                    return None;
                }
                let (sx, sy) = out.viewport.world_to_screen(root[0], root[2]);
                (sx.is_finite() && sy.is_finite()).then_some((i, [sx, sy]))
            })
            .collect()
    }

    fn supplier_key_of(key: ActorKey) -> u64 {
        (u64::from(key.spawn) << 32) | u64::from(key.id.0)
    }

    fn monster_subtile_at(m: &SyncedMonster, now: Instant) -> [f32; 2] {
        m.path.as_ref().map_or(m.subtile, |p| {
            let dt_ms = now.saturating_duration_since(m.path_synced_at).as_millis() as u64;
            p.at(p.since_ms.saturating_add(dt_ms))
        })
    }

    fn convert_rank(rank: MonsterRank) -> LegacyMonsterRank {
        match rank {
            MonsterRank::Normal => LegacyMonsterRank::Normal,
            MonsterRank::Champion => LegacyMonsterRank::Champion,
            MonsterRank::Unique => LegacyMonsterRank::Unique,
            MonsterRank::SuperUnique => LegacyMonsterRank::SuperUnique,
            MonsterRank::Minion => LegacyMonsterRank::Minion,
        }
    }

    pub(super) fn slot_from_loc(loc: &str) -> Option<EquipSlot> {
        match loc.trim().to_ascii_lowercase().as_str() {
            "head" => Some(EquipSlot::Head),
            "tors" | "torso" => Some(EquipSlot::Torso),
            "rarm" | "right_arm" => Some(EquipSlot::RightArm),
            "larm" | "left_arm" => Some(EquipSlot::LeftArm),
            _ => None,
        }
    }

    fn extract_component_overrides(
        parts: &crate::monsters::ModelParts,
    ) -> Vec<(Component, String)> {
        let Some(sel) = parts.selection() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, choice) in sel.parts.iter().enumerate() {
            let Some(comp) = Component::from_u8(idx as u8) else {
                continue;
            };
            match choice {
                PartChoice::Code(c) => {
                    if c.eq_ignore_ascii_case("nil") {
                        out.push((comp, String::new()));
                    } else if !c.is_empty() {
                        out.push((comp, c.to_ascii_lowercase()));
                    }
                }
                PartChoice::Blank => {
                    out.push((comp, String::new()));
                }
                PartChoice::Unlisted
                | PartChoice::OutOfRange { .. }
                | PartChoice::ActUnknown { .. } => {}
            }
        }
        out
    }

    fn hero_mode_from_motion(
        motion: Option<HeroMotion>,
        life: Option<crate::play::movement::LifeState>,
        in_town: bool,
    ) -> LegacyHeroMode {
        use crate::play::movement::LifeState;
        match life {
            Some(LifeState::Dying) => return LegacyHeroMode::Death,
            Some(LifeState::Dead | LifeState::Resurrecting) => return LegacyHeroMode::Dead,
            _ => {}
        }
        match motion.map(|m| m.mode) {
            Some(Locomotion::Run) => LegacyHeroMode::Run,
            Some(Locomotion::Walk | Locomotion::TownWalk) => LegacyHeroMode::Walk,
            Some(Locomotion::TownNeutral) => LegacyHeroMode::TownNeutral,
            Some(Locomotion::Neutral) | None => {
                if in_town {
                    LegacyHeroMode::TownNeutral
                } else {
                    LegacyHeroMode::Neutral
                }
            }
        }
    }

    /// The mode under a running action: a casting unit stands in the pose's `stand` locomotion.
    fn hero_mode_from_other(pose: OtherPlayerPose) -> LegacyHeroMode {
        match pose {
            OtherPlayerPose::Death => LegacyHeroMode::Death,
            OtherPlayerPose::Dead => LegacyHeroMode::Dead,
            OtherPlayerPose::Cast { stand: m, .. } | OtherPlayerPose::Loco(m) => match m.mode {
                Locomotion::Run => LegacyHeroMode::Run,
                Locomotion::Walk | Locomotion::TownWalk => LegacyHeroMode::Walk,
                Locomotion::TownNeutral => LegacyHeroMode::TownNeutral,
                Locomotion::Neutral => LegacyHeroMode::Neutral,
            },
        }
    }

    /// Resolves equipped items for a player from `(code, loc)` worn slots and optional `WornColours`.
    pub(super) fn build_equipped_items(
        worn: &[(String, String)],
        colour_items: Option<&[(String, ColourItem)]>,
        resolve_color: impl Fn(&ColourItem) -> Option<String>,
    ) -> Vec<EquippedItem> {
        let mut out = Vec::new();
        for (code, loc) in worn {
            let Some(slot) = slot_from_loc(loc) else {
                continue;
            };
            let trimmed = code.trim();
            if trimmed.is_empty() {
                continue;
            }
            let matched = colour_items.and_then(|list| {
                list.iter()
                    .find(|(cloc, _)| cloc.eq_ignore_ascii_case(loc))
                    .map(|(_, ci)| ci)
            });
            let mut item = EquippedItem::new(slot, trimmed.to_ascii_lowercase());
            if let Some(ci) = matched {
                item.ethereal = ci.ethereal;
                item.color_code = resolve_color(ci);
            }
            out.push(item);
        }
        // If `worn` was empty but `colour_items` already populated (e.g. peer colour snapshot), use those.
        if out.is_empty() {
            if let Some(list) = colour_items {
                for (loc, ci) in list {
                    let Some(slot) = slot_from_loc(loc) else {
                        continue;
                    };
                    let trimmed = ci.code.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut item = EquippedItem::new(slot, trimmed.to_ascii_lowercase())
                        .with_ethereal(ci.ethereal);
                    item.color_code = resolve_color(ci);
                    out.push(item);
                }
            }
        }
        out
    }

    impl LegacyClientBridge {
        pub fn is_failed(&self) -> bool {
            self.init_failed
        }

        pub fn set_aspect(&mut self, aspect: LegacyAspectMode) {
            self.aspect_override = Some(aspect);
            if let Some(view) = self.view.as_mut() {
                view.set_aspect(aspect);
            }
        }

        pub fn clear_aspect_override(&mut self) {
            self.aspect_override = None;
            if let Some(view) = self.view.as_mut() {
                view.clear_aspect_override();
            }
        }

        #[allow(dead_code)]
        pub fn aspect_override(&self) -> Option<LegacyAspectMode> {
            self.aspect_override
        }

        pub fn last_ui_viewport(&self) -> Option<LegacyUiViewport> {
            self.view
                .as_ref()
                .and_then(LegacyWorldView::last_ui_viewport)
                .or_else(|| self.last_output.as_ref().map(|out| out.ui_viewport))
        }

        pub fn overlay_tracker_mut(&mut self) -> &mut LegacyOverlayTracker {
            &mut self.overlay_tracker
        }

        pub fn clear_active_overlays(&mut self) {
            self.overlay_tracker.clear_active();
        }

        /// Updates live local player worn equipment `(item_code, body_loc)`.
        pub fn set_local_worn(&mut self, worn: Option<Vec<(String, String)>>) {
            self.local_worn = worn.unwrap_or_default();
        }

        /// Updates live worn item colour & ethereal metadata for all players.
        pub fn set_worn_colours(&mut self, colours: Arc<WornColoursMap>) {
            self.worn_colours = Some(colours);
        }

        /// Synchronizes live confirmed `states.txt` state IDs for all known units (`(unit_type, unit_id)`).
        pub fn sync_unit_states(&mut self, states: &[((u8, u32), Vec<u16>)]) {
            self.unit_states.clear();
            for &((unit_type, unit_id), ref list) in states {
                if !list.is_empty() {
                    self.unit_states.insert(
                        (unit_type, unit_id),
                        list.iter().copied().map(u32::from).collect(),
                    );
                }
            }
        }

        pub fn sync_overlay_poses(
            &mut self,
            now: Instant,
            hero: Option<crate::connected_movement::ConfirmedHero>,
            hero_subtile: Option<[f32; 2]>,
            other_players: &[OtherPlayer],
        ) {
            self.overlay_tracker.set_now(now);
            self.overlay_tracker.clear_poses();

            if let Some(h) = hero {
                let pos = hero_subtile.unwrap_or([f32::from(h.position.x), f32::from(h.position.y)]);
                if let Some(prev) = self.last_hero_subtile {
                    let dx = pos[0] - prev[0];
                    let dy = pos[1] - prev[1];
                    if dx * dx + dy * dy > 1e-4 {
                        self.last_hero_dir64 = delta_to_dir64(dx, dy);
                    }
                }
                self.last_hero_subtile = Some(pos);
                self.overlay_tracker
                    .set_owner_pose(StagedOverlayOwner::Local(h.player), pos, self.last_hero_dir64);
            }

            for (&sk, m) in &self.monsters {
                let (pos, dir64) = monster_pose_at(m, now);
                self.overlay_tracker.set_owner_pose(
                    StagedOverlayOwner::Monster {
                        id: sk as u32,
                        spawn: (sk >> 32) as u32,
                    },
                    pos,
                    dir64,
                );
            }

            self.update_peers(now, hero, other_players);
            for p in other_players {
                let subtile = [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5];
                let dir64 = self.peers.get(&(p.id, p.generation)).map_or(0, |t| t.dir64);
                self.overlay_tracker.set_owner_pose(
                    StagedOverlayOwner::Other {
                        id: p.id,
                        generation: p.generation,
                    },
                    subtile,
                    dir64,
                );
            }
        }

        pub(super) fn update_peers(
            &mut self,
            now: Instant,
            hero: Option<crate::connected_movement::ConfirmedHero>,
            other_players: &[OtherPlayer],
        ) {
            let live_keys: HashSet<(u32, u32)> =
                other_players.iter().map(|p| (p.id, p.generation)).collect();
            self.peers.retain(|k, _| live_keys.contains(k));
            let local_id = hero.map(|h| h.player);

            for p in other_players {
                let key = (p.id, p.generation);
                let subtile = [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5];
                let mode = hero_mode_from_other(p.pose);
                let cast_info = match p.pose {
                    OtherPlayerPose::Cast {
                        skill,
                        serial,
                        target_hd,
                        ..
                    } => Some((skill, serial, target_hd)),
                    _ => None,
                };
                let cast_serial = cast_info.map(|(_, serial, _)| serial);
                let cast_dir = cast_info.and_then(|(_, _, target_hd)| {
                    let tgt = target_hd?;
                    let dx = tgt[0] * 0.5 - subtile[0];
                    let dy = tgt[1] * 0.5 - subtile[1];
                    (dx * dx + dy * dy > 1e-4).then(|| delta_to_dir64(dx, dy))
                });
                let mut prev = self.peers.remove(&key);
                let move_dir = prev.as_ref().and_then(|old| {
                    let dx = subtile[0] - old.subtile[0];
                    let dy = subtile[1] - old.subtile[1];
                    (dx * dx + dy * dy > 1e-4).then(|| delta_to_dir64(dx, dy))
                });
                let corpse_dir = prev.is_none().then(|| {
                    p.corpse_of.and_then(|owner| {
                        if local_id == Some(owner) {
                            Some(self.last_hero_dir64)
                        } else {
                            self.peers
                                .iter()
                                .find(|((pid, _), _)| *pid == owner)
                                .map(|(_, t)| t.dir64)
                        }
                    })
                }).flatten();
                let dir64 = cast_dir
                    .or(move_dir)
                    .or_else(|| prev.as_ref().map(|t| t.dir64))
                    .or(corpse_dir)
                    .unwrap_or(0);
                let mut pending_action = prev.as_ref().and_then(|old| old.pending_action);
                let action = prev.as_mut().and_then(|old| old.action.take());
                if let Some((skill, serial, target_hd)) = cast_info {
                    if prev.as_ref().and_then(|old| old.last_cast_serial) != Some(serial) {
                        let rates = match p.pose {
                            OtherPlayerPose::Cast { rates: Some(r), .. } => r,
                            _ => cast_rates(None, None),
                        };
                        pending_action = Some(PendingAction { skill, rates, started: now });
                        let target = target_hd
                            .map(|t| [t[0] * 0.5, t[1] * 0.5])
                            .unwrap_or_else(|| {
                                let v = d2r_render::d2r_legacy::missiles::dir64_to_unit_vec(dir64);
                                [subtile[0] + v[0] * 10.0, subtile[1] + v[1] * 10.0]
                            });
                        if let Ok(skill_id) = u16::try_from(skill) {
                            self.push_queued_cast(
                                LegacySkillCastEvent {
                                    skill_id,
                                    caster_subtile: subtile,
                                    target_subtile: target,
                                    skill_level: 1,
                                    dir64: Some(dir64),
                                    seed: (u64::from(p.id) << 32) | u64::from(serial),
                                },
                                now,
                            );
                        }
                    }
                }
                let mode_started =
                    prev.as_ref().filter(|old| old.mode == mode).map_or(now, |old| old.mode_started);
                self.peers.insert(
                    key,
                    TrackedPeer {
                        subtile,
                        dir64,
                        mode,
                        mode_started,
                        last_cast_serial: cast_serial.or_else(|| prev.and_then(|old| old.last_cast_serial)),
                        pending_action,
                        action,
                        action_frame: None,
                    },
                );
            }
        }

        /// Mirrors the session's drained `UnitCommand`s into the legacy entity table so
        /// switching to Legacy on any frame already has every live monster, NPC, and missile.
        pub fn sync_unit_commands(&mut self, commands: &[UnitCommand]) {
            let now = Instant::now();
            for cmd in commands {
                match cmd {
                    UnitCommand::Reset(_) => {
                        self.monsters.clear();
                        self.objects.clear();
                        self.revealed_missiles.clear();
                        self.pending_casts.clear();
                        self.peers.clear();
                        self.pending_action = None;
                        self.hero_action = None;
                        self.overlay_tracker.clear_active();
                        self.overlay_tracker.clear_poses();
                        if let Some(view) = self.view.as_mut() {
                            view.reset_simulation();
                        }
                    }
                    UnitCommand::Despawn(key) => {
                        self.monsters.remove(&supplier_key_of(*key));
                    }
                    UnitCommand::Spawn(u) | UnitCommand::Update(u) => {
                        let sk = supplier_key_of(u.key);
                        let prev = self.monsters.get(&sk);
                        let mode_changed = prev.is_none_or(|p| p.mode != u.mode);
                        let dir64 = u
                            .aim_direction
                            .or(u.direction)
                            .or_else(|| {
                                u.destination.map(|dst| {
                                    delta_to_dir64(dst[0] - u.subtile[0], dst[1] - u.subtile[1])
                                })
                            })
                            .or_else(|| {
                                prev.and_then(|p| {
                                    let dx = u.subtile[0] - p.subtile[0];
                                    let dy = u.subtile[1] - p.subtile[1];
                                    (dx * dx + dy * dy > 0.04).then(|| delta_to_dir64(dx, dy))
                                })
                            })
                            .or_else(|| prev.map(|p| p.dir64))
                            .unwrap_or(0);
                        let mode_started = if mode_changed {
                            now
                        } else {
                            prev.map_or(now, |p| p.mode_started)
                        };
                        let (rank, superunique_key, name_seed, ghostly) = match &u.instance {
                            MonsterInstance::Special {
                                rank,
                                info,
                                superunique,
                                ..
                            } => (
                                convert_rank(*rank),
                                superunique.as_ref().and_then(|su| su.key.clone()),
                                info.name_seed,
                                info.ghostly,
                            ),
                            _ => (LegacyMonsterRank::Normal, None, 0, false),
                        };
                        let prev_cast_rev = prev.and_then(|p| p.last_cast_rev);
                        let mut next_cast_rev = prev_cast_rev;
                        if let Some((skill_id, rev)) = u.cast {
                            if prev_cast_rev != Some(rev) {
                                next_cast_rev = Some(rev);
                                let aim = d2r_render::d2r_legacy::missiles::dir64_to_unit_vec(dir64);
                                let target = u.destination.unwrap_or([
                                    u.subtile[0] + aim[0] * 10.0,
                                    u.subtile[1] + aim[1] * 10.0,
                                ]);
                                self.push_queued_cast(
                                    LegacySkillCastEvent {
                                        skill_id,
                                        caster_subtile: u.subtile,
                                        target_subtile: target,
                                        skill_level: 1,
                                        dir64: Some(dir64),
                                        seed: sk ^ rev,
                                    },
                                    now,
                                );
                            }
                        }
                        self.monsters.insert(
                            sk,
                            SyncedMonster {
                                class_id: u32::from(u.class.class.0),
                                monstats_id: u.class.id.clone(),
                                unit_id: u.key.id.0,
                                subtile: u.subtile,
                                path: u.path.clone(),
                                path_synced_at: now,
                                destination: u.destination,
                                dir64,
                                mode: u.mode,
                                mode_started,
                                rank,
                                superunique_key,
                                name_seed,
                                ghostly,
                                component_overrides: extract_component_overrides(&u.parts),
                                frozen: u.frozen,
                                faded: u.faded,
                                color_shift: u.color_shift,
                                last_cast_rev: next_cast_rev,
                                is_npc: u.class.npc,
                            },
                        );
                    }
                    UnitCommand::RevealedMissile(None) => {
                        self.revealed_missiles.clear();
                    }
                    UnitCommand::RevealedMissile(Some(m)) => {
                        self.revealed_missiles.push(*m);
                    }
                    UnitCommand::Object(_) => {}
                }
            }
        }

        /// Mirrors drained server objects into the legacy object table.
        pub fn sync_objects(&mut self, objects: &[crate::stash_pick::HostObjectCommand]) {
            let now = Instant::now();
            for (key, obj) in objects {
                match obj {
                    Some((record, _path, ground_hd)) => {
                        let subtile = [ground_hd[0] * 0.5, ground_hd[1] * 0.5];
                        self.objects
                            .entry(*key)
                            .and_modify(|e| {
                                e.objects_record = *record;
                                e.subtile = subtile;
                            })
                            .or_insert(SyncedObject {
                                objects_record: *record,
                                subtile,
                                mode: 0,
                                mode_started: now,
                            });
                    }
                    None => {
                        self.objects.remove(key);
                    }
                }
            }
        }

        /// Syncs live object operating/opened modes (doors, chests, shrines, portals).
        pub fn sync_object_modes(&mut self, source: &crate::world_pointer::ObjectInput) {
            let Some(inputs) = source.0.as_ref() else {
                return;
            };
            let now = Instant::now();
            for (key, mode, _rev) in inputs.mode_snapshot() {
                if let Some(obj) = self.objects.get_mut(&key) {
                    if obj.mode != mode {
                        obj.mode = mode;
                        obj.mode_started = now;
                    }
                }
            }
        }

        /// Records a player skill cast so the hero plays the skill's classic action at `rates` and injects
        /// the cast into `LegacyMissileSim` + one-shot cast overlays.
        pub fn record_player_cast(
            &mut self,
            skill_id: u16,
            from_subtile: [f32; 2],
            target_subtile: [f32; 2],
            skill_level: u16,
            rates: CastRates,
        ) {
            let now = Instant::now();
            let caster = self.last_hero_subtile.unwrap_or(from_subtile);
            let dx = target_subtile[0] - caster[0];
            let dy = target_subtile[1] - caster[1];
            let dir64 = if dx * dx + dy * dy > 1e-4 {
                delta_to_dir64(dx, dy)
            } else {
                self.last_hero_dir64
            };
            self.last_hero_dir64 = dir64;
            self.pending_action = Some(PendingAction { skill: u32::from(skill_id), rates, started: now });

            let seed = u64::from(skill_id)
                ^ now.saturating_duration_since(self.epoch).as_millis() as u64;
            self.push_queued_cast(
                LegacySkillCastEvent {
                    skill_id,
                    caster_subtile: caster,
                    target_subtile,
                    skill_level: skill_level.max(1),
                    dir64: Some(dir64),
                    seed,
                },
                now,
            );
        }

        /// The channel the player still holds (`casts::CastFeed::held`): its action waits on the hold row, aimed at
        /// the last sent point.
        pub fn set_held(&mut self, held: Option<(u32, [f32; 2])>) {
            self.held_skill = held.map(|(skill, _)| skill);
            if let (Some((_, target)), Some(at)) = (held, self.last_hero_subtile) {
                let (dx, dy) = (target[0] - at[0], target[1] - at[1]);
                if dx * dx + dy * dy > 1e-4 {
                    self.last_hero_dir64 = delta_to_dir64(dx, dy);
                }
            }
        }

        /// The local hero's (mode, action frame) at `now` over its locomotion or life mode `base`.
        pub(super) fn step_hero(
            &mut self,
            now: Instant,
            base: LegacyHeroMode,
            resolve: impl FnOnce(u32, CastRates) -> Option<LegacyAction>,
        ) -> (LegacyHeroMode, Option<u16>) {
            let frame = step_action(
                &mut self.pending_action,
                &mut self.hero_action,
                now,
                base,
                false,
                self.held_skill,
                resolve,
            );
            let mode = frame.map_or(base, |(mode, _)| mode);
            if mode != self.last_hero_mode {
                self.last_hero_mode = mode;
                self.hero_mode_started = now;
            }
            (mode, frame.map(|(_, frame)| frame))
        }

        /// Steps the running actions of the drawn other players.
        pub(super) fn step_peers(
            &mut self,
            now: Instant,
            other_players: &[OtherPlayer],
            resolve: impl Fn(&OtherPlayer, u32, CastRates) -> Option<LegacyAction>,
        ) {
            for p in other_players {
                // Another player's position holds still while its skill travels; its state says when it ends.
                let whirling = self.unit_states.get(&(0, p.id)).is_some_and(|s| s.contains(&STATE_WHIRLWIND));
                if let Some(t) = self.peers.get_mut(&(p.id, p.generation)) {
                    t.action_frame = step_action(
                        &mut t.pending_action,
                        &mut t.action,
                        now,
                        t.mode,
                        whirling,
                        None,
                        |skill, rates| resolve(p, skill, rates),
                    );
                }
            }
        }

        #[cfg(test)]
        pub(super) fn peer_action_for_test(
            &self,
            id: u32,
            generation: u32,
        ) -> Option<(LegacyHeroMode, u16)> {
            self.peers.get(&(id, generation))?.action_frame
        }

        fn push_queued_cast(&mut self, event: LegacySkillCastEvent, now: Instant) {
            self.pending_casts.retain(|c| {
                now.saturating_duration_since(c.queued_at) < Duration::from_millis(1200)
            });
            self.pending_casts.push(QueuedCast {
                event,
                queued_at: now,
            });
            if self.pending_casts.len() > 64 {
                self.pending_casts.remove(0);
            }
        }

        /// Resolves an overhead label owner's subtile root `[subtile_x, 0.0, subtile_y]` for classic 2D projection.
        pub fn owner_subtile(
            &self,
            now: Instant,
            owner: StagedOverlayOwner,
            hero: Option<crate::connected_movement::ConfirmedHero>,
            hero_subtile: Option<[f32; 2]>,
            other_players: &[OtherPlayer],
        ) -> Option<[f32; 3]> {
            let pos = match owner {
                StagedOverlayOwner::Local(id) => {
                    let h = hero.filter(|h| h.player == id)?;
                    hero_subtile.unwrap_or([f32::from(h.position.x), f32::from(h.position.y)])
                }
                StagedOverlayOwner::Other { id, generation } => {
                    let p = other_players
                        .iter()
                        .find(|p| p.id == id && p.generation == generation)?;
                    [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5]
                }
                StagedOverlayOwner::Monster { id, spawn } => {
                    let sk = (u64::from(spawn) << 32) | u64::from(id);
                    monster_subtile_at(self.monsters.get(&sk)?, now)
                }
            };
            Some([pos[0], 0.0, pos[1]])
        }

        /// Renders and presents one classic 2D frame onto `swap` and returns interactive [`FrameBounds`].
        #[allow(clippy::too_many_arguments)]
        pub fn render_frame(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            swap: &wgpu::Texture,
            opts: &LegacyVideoOptions,
            identity: WorldIdentity,
            difficulty: u8,
            level_id: Option<u16>,
            camera_subtile: [f32; 2],
            hero: Option<crate::connected_movement::ConfirmedHero>,
            hero_subtile: Option<[f32; 2]>,
            hero_motion: Option<HeroMotion>,
            hero_life: Option<crate::play::movement::LifeState>,
            ground_items: Option<&[GroundItemView]>,
            other_players: &[OtherPlayer],
            overhead_roots: &[(usize, OverheadTarget, [f32; 3])],
            cursor_px: Option<[f32; 2]>,
        ) -> Option<FrameBounds> {
            if self.init_failed {
                return None;
            }
            if self.view.is_none() {
                match LegacyWorldView::open(opts) {
                    Ok(mut v) => {
                        if let Some(aspect) = self.aspect_override {
                            v.set_aspect(aspect);
                        }
                        self.view = Some(v);
                        self.last_opts = Some(opts.clone());
                    }
                    Err(e) => {
                        eprintln!("d2r-client legacy: failed to open LegacyWorldView: {e}");
                        self.init_failed = true;
                        return None;
                    }
                }
            }

            let (hovered_unit, hovered_object) =
                if let (Some(px), Some(prev)) = (cursor_px, self.last_output.as_ref()) {
                    let hit_rect = |r: &[f32; 4]| {
                        px[0] >= r[0] && px[0] <= r[0] + r[2] && px[1] >= r[1] && px[1] <= r[1] + r[3]
                    };
                    let hu = prev
                        .unit_bounds
                        .iter()
                        .rev()
                        .find(|(_, r)| hit_rect(r))
                        .map(|&(k, _)| k);
                    let ho = hu
                        .is_none()
                        .then(|| {
                            prev.object_bounds
                                .iter()
                                .rev()
                                .find(|(_, r)| hit_rect(r))
                                .map(|&(k, _)| k)
                        })
                        .flatten();
                    (hu, ho)
                } else {
                    (None, None)
                };

            let now = Instant::now();
            let now_s = now.saturating_duration_since(self.epoch).as_secs_f32();
            let in_town = matches!(level_id.unwrap_or(identity.area), 1 | 40 | 75 | 103 | 109);

            if let Some(view) = self.view.as_mut() {
                if self.last_opts.as_ref() != Some(opts) {
                    view.apply_options(opts);
                    self.last_opts = Some(opts.clone());
                }
            }

            let mut overlays = self.overlay_tracker.collect_inputs(now);
            if let Some(view) = self.view.as_mut() {
                let mut seeded_any = false;
                for ov in &overlays {
                    if self.overlay_durations_seeded.insert(ov.overlay_id) {
                        if let Some(dur) = view.overlay_duration_s(ov.overlay_id) {
                            self.overlay_tracker.set_overlay_duration(ov.overlay_id, dur);
                            seeded_any = true;
                        }
                    }
                }
                if seeded_any {
                    overlays = self.overlay_tracker.collect_inputs(now);
                }
            }

            // Detect new peer casts and update peer facing before draining `pending_casts`.
            self.update_peers(now, hero, other_players);
            // The view and the worn colours are lent out for the action lookups while `self` changes.
            let view = self.view.take().expect("view initialized");
            let worn_colours = self.worn_colours.clone();
            let equipped_of = |player: u32, worn: &[(String, String)]| {
                let colours = worn_colours.as_ref().and_then(|m| m.get(&player)).map(Vec::as_slice);
                build_equipped_items(worn, colours, |ci| view.resolve_worn_color_code(ci))
            };
            self.step_peers(now, other_players, |p, skill, rates| {
                view.player_action(p.class, &equipped_of(p.id, &p.worn), skill, rates)
            });
            let hero_pose = hero.map(|h| {
                let base = hero_mode_from_motion(hero_motion, hero_life, in_town);
                let worn = self.local_worn.clone();
                self.step_hero(now, base, |skill, rates| {
                    view.player_action(h.class, &equipped_of(h.player, &worn), skill, rates)
                })
            });
            self.view = Some(view);

            // Drain fresh skill casts into `LegacyWorldView` (drop stale casts queued while in HD mode).
            let skill_casts: Vec<LegacySkillCastEvent> = self
                .pending_casts
                .drain(..)
                .filter(|c| now.saturating_duration_since(c.queued_at) < Duration::from_millis(1200))
                .map(|c| c.event)
                .collect();

            // Resolve equipped item color codes using `view.resolve_worn_color_code`.
            let hero_input = hero.map(|h| {
                let pos = hero_subtile.unwrap_or([f32::from(h.position.x), f32::from(h.position.y)]);
                if let Some(prev) = self.last_hero_subtile {
                    let dx = pos[0] - prev[0];
                    let dy = pos[1] - prev[1];
                    if dx * dx + dy * dy > 1e-4 {
                        self.last_hero_dir64 = delta_to_dir64(dx, dy);
                    }
                }
                self.last_hero_subtile = Some(pos);
                let (mode, action_frame) = hero_pose.unwrap_or_default();
                let view_ref = self.view.as_ref().expect("view initialized");
                let colour_slice = self
                    .worn_colours
                    .as_ref()
                    .and_then(|m| m.get(&h.player))
                    .map(Vec::as_slice);
                let equipped = build_equipped_items(&self.local_worn, colour_slice, |ci| {
                    view_ref.resolve_worn_color_code(ci)
                });
                let active_states = self
                    .unit_states
                    .get(&(0, h.player))
                    .cloned()
                    .unwrap_or_default();
                let anim_rate_pct = hero_motion
                    .map(|m| (m.rate * 100.0).round().clamp(25.0, 250.0) as u32)
                    .unwrap_or(100);
                LegacyHeroInput {
                    class: h.class,
                    player_id: h.player,
                    subtile: pos,
                    dir64: self.last_hero_dir64,
                    mode,
                    equipped,
                    weapon_class: String::new(),
                    equipment: Vec::new(),
                    component_colors: Vec::new(),
                    active_states,
                    anim_rate_pct,
                    anim_time_s: now
                        .saturating_duration_since(self.hero_mode_started)
                        .as_secs_f32(),
                    action_frame,
                }
            });

            let monsters: Vec<LegacyMonsterInput> = self
                .monsters
                .iter()
                .map(|(&sk, m)| {
                    let (pos, dir64) = monster_pose_at(m, now);
                    let active_states = self
                        .unit_states
                        .get(&(1, m.unit_id))
                        .cloned()
                        .unwrap_or_default();
                    LegacyMonsterInput {
                        supplier_key: sk,
                        class_id: m.class_id,
                        monstats_id: m.monstats_id.clone(),
                        subtile: pos,
                        dir64,
                        mode: m.mode,
                        anim_time_s: now.saturating_duration_since(m.mode_started).as_secs_f32(),
                        rank: m.rank,
                        superunique_key: m.superunique_key.clone(),
                        unit_id: m.unit_id,
                        name_seed: m.name_seed,
                        ghostly: m.ghostly,
                        component_overrides: m.component_overrides.clone(),
                        active_states,
                        frozen: m.frozen,
                        faded: m.faded,
                        color_shift: m.color_shift,
                        selected: hovered_unit == Some(sk),
                        is_npc: m.is_npc,
                    }
                })
                .collect();

            // Server Objects (stash, waypoint, chests, shrines, doors, Town/Red Portals).
            let objects: Vec<LegacyObjectInput> = self
                .objects
                .iter()
                .map(|(&sk, o)| LegacyObjectInput {
                    supplier_key: sk,
                    objects_record: o.objects_record,
                    subtile: o.subtile,
                    mode: o.mode,
                    anim_time_s: now.saturating_duration_since(o.mode_started).as_secs_f32(),
                    selected: hovered_object == Some(sk),
                })
                .collect();

            let items: Vec<LegacyGroundItemInput> = ground_items
                .unwrap_or_default()
                .iter()
                .filter_map(|it| {
                    let sk = it.key.supplier_key()?;
                    let code = it.code.clone().unwrap_or_else(|| "gld".into());
                    let is_gold = matches!(it.amount, crate::ground_pick::GroundAmount::Gold(_))
                        || code.eq_ignore_ascii_case("gld");
                    Some(LegacyGroundItemInput {
                        supplier_key: sk,
                        code,
                        subtile: [f32::from(it.subtile[0]), f32::from(it.subtile[1])],
                        is_gold,
                        quality: it.quality,
                        quality_row: it.quality_row,
                        transform_color: None,
                    })
                })
                .collect();

            // Other players (equipped gear, item colors, states, facing).
            let view_ref = self.view.as_ref().expect("view initialized");
            let peers: Vec<LegacyOtherPlayerInput> = other_players
                .iter()
                .map(|p| {
                    let subtile = [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5];
                    let tracked = self.peers.get(&(p.id, p.generation));
                    let dir64 = tracked.map_or(0, |t| t.dir64);
                    let action = tracked.and_then(|t| t.action_frame);
                    let mode = action.map_or_else(|| hero_mode_from_other(p.pose), |(mode, _)| mode);
                    let anim_time_s = tracked.map_or(now_s, |t| {
                        now.saturating_duration_since(t.mode_started).as_secs_f32()
                    });
                    let colour_slice = self
                        .worn_colours
                        .as_ref()
                        .and_then(|m| m.get(&p.id))
                        .map(Vec::as_slice);
                    let equipped = build_equipped_items(&p.worn, colour_slice, |ci| {
                        view_ref.resolve_worn_color_code(ci)
                    });
                    let active_states = self
                        .unit_states
                        .get(&(0, p.id))
                        .cloned()
                        .unwrap_or_default();
                    let anim_rate_pct = match p.pose {
                        OtherPlayerPose::Loco(m) => {
                            (m.rate * 100.0).round().clamp(25.0, 250.0) as u32
                        }
                        _ => 100,
                    };
                    LegacyOtherPlayerInput {
                        player_id: p.id,
                        class: p.class,
                        subtile,
                        dir64,
                        mode,
                        equipped,
                        weapon_class: String::new(),
                        equipment: Vec::new(),
                        component_colors: Vec::new(),
                        active_states,
                        anim_rate_pct,
                        anim_time_s,
                        action_frame: action.map(|(_, frame)| frame),
                    }
                })
                .collect();

            // Server-revealed missiles (e.g. Fire Wall, Bone Wall/Prison, monster projectiles).
            self.revealed_missiles.retain(|m| m.expires > now);
            let missiles: Vec<LegacyMissileInput> = self
                .revealed_missiles
                .iter()
                .map(|m| {
                    let dir64 = m.first_point.map_or(0, |fp| {
                        delta_to_dir64((fp[0] - m.subtile[0]) as f32, (fp[1] - m.subtile[1]) as f32)
                    });
                    LegacyMissileInput {
                        missile_id: m.missile,
                        subtile: [m.subtile[0] as f32, m.subtile[1] as f32],
                        dir64,
                        anim_time_s: now.saturating_duration_since(m.received).as_secs_f32(),
                        z_px: 20,
                    }
                })
                .collect();

            let view = self.view.as_mut()?;
            let input = LegacyFrameInput {
                act: identity.act,
                difficulty,
                level_id: level_id.or(Some(identity.area)),
                camera_subtile,
                time_s: now_s,
                hero: hero_input,
                monsters,
                objects,
                ground_items: items,
                other_players: peers,
                missiles,
                overlays,
                skill_casts,
            };

            match view.render_and_present(device, queue, swap, &input) {
                Ok(out) => {
                    let overhead_points = project_overhead_points(
                        overhead_roots,
                        &out,
                        [swap.width(), swap.height()],
                    );
                    let bounds = FrameBounds {
                        waypoint_frame: None,
                        units: out.unit_bounds.clone(),
                        name_anchors: out.unit_name_anchors.clone(),
                        objects: out.object_bounds.clone(),
                        hidden_doors: Vec::new(),
                        object_roots: out.object_roots.clone(),
                        stash_root: out.stash_root,
                        items: out.item_bounds.clone(),
                        item_flights: Vec::new(),
                        players: out.player_bounds.clone(),
                        overhead_points,
                    };
                    self.last_output = Some(out);
                    Some(bounds)
                }
                Err(e) => {
                    eprintln!("d2r-client legacy: render_and_present failed: {e}");
                    None
                }
            }
        }

        /// Returns the active [`d2r_ui::legacy_assets::LegacyViewport`] from the last presented
        /// classic 2D world frame, updated with `extent` when non-zero.
        pub fn active_viewport(
            &self,
            extent: [u32; 2],
        ) -> Option<d2r_ui::legacy_assets::LegacyViewport> {
            let mut vp = self.last_output.as_ref()?.viewport;
            if extent[0] > 0 && extent[1] > 0 {
                vp.dst_size = (extent[0], extent[1]);
            }
            Some(vp)
        }

        /// Maps an output swapchain cursor pixel into act subtile `Position` using the last
        /// presented classic 2D viewport (supporting both pillarboxed 4:3 and widescreen fit).
        pub fn screen_to_world_pos(&self, pixel: [f32; 2], extent: [u32; 2]) -> Option<Position> {
            let mut vp = self.last_output.as_ref()?.viewport;
            if extent[0] > 0 && extent[1] > 0 {
                vp.dst_size = (extent[0], extent[1]);
            }
            let (wx, wy) = vp.screen_to_world_clamped(pixel[0], pixel[1]);
            if !wx.is_finite() || !wy.is_finite() || wx < 0.0 || wy < 0.0 {
                return None;
            }
            Some(Position {
                x: wx.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                y: wy.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            })
        }

        pub fn world_to_screen(&self, subtile: [f32; 2]) -> Option<[f32; 2]> {
            if !subtile[0].is_finite() || !subtile[1].is_finite() {
                return None;
            }
            let out = self.last_output.as_ref()?;
            let (sx, sy) = out.viewport.world_to_screen(subtile[0], subtile[1]);
            if !sx.is_finite() || !sy.is_finite() {
                return None;
            }
            let [vx, vy, vw, vh] = out.ui_viewport.rect;
            (sx >= vx && sx <= vx + vw && sy >= vy && sy <= vy + vh).then_some([sx, sy])
        }

        pub fn cursor_hits_units(&self, pixel: [f32; 2]) -> Vec<u64> {
            let Some(out) = self.last_output.as_ref() else {
                return Vec::new();
            };
            out.unit_bounds
                .iter()
                .filter(|(_, r)| {
                    r[2] > 0.0
                        && r[3] > 0.0
                        && pixel[0] >= r[0]
                        && pixel[0] <= r[0] + r[2]
                        && pixel[1] >= r[1]
                        && pixel[1] <= r[1] + r[3]
                })
                .map(|&(k, _)| k)
                .collect()
        }

        #[cfg(test)]
        pub(super) fn set_last_output_for_test(&mut self, out: LegacyFrameOutput) {
            self.last_output = Some(out);
        }

        #[cfg(test)]
        pub(super) fn debug_counts(&self) -> (usize, usize, usize) {
            (
                self.unit_states.len(),
                self.local_worn.len(),
                self.pending_casts.len(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::support;
    use d2r_ui::options::store::{MemBackend, Store, DOC};
    use d2r_ui::options::Support;
    use std::sync::{Arc, RwLock};

    fn test_store(env: &[(&str, &str)]) -> store::Shared {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let s = Store::load(Box::new(MemBackend::default()), move |k| {
            env.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.clone())
        });
        Arc::new(RwLock::new(s))
    }

    #[test]
    fn g_toggle_persists_respects_guard_and_startup_env() {
        let shared = test_store(&[]);
        assert!(!read_legacy_options(&shared).active);

        // Disallowed (e.g., chat or modal open) leaves mode unchanged.
        assert_eq!(toggle_legacy_mode_live(&shared, false), None);
        assert!(!read_legacy_options(&shared).active);

        // Allowed G toggle switches HD -> Legacy -> HD cleanly.
        assert_eq!(toggle_legacy_mode_live(&shared, true), Some(true));
        assert!(read_legacy_options(&shared).active);
        let raw = shared.read().unwrap().read_doc(DOC).unwrap().unwrap();
        assert!(raw.contains("\"display.legacy_active\": true"));

        assert_eq!(toggle_legacy_mode_live(&shared, true), Some(false));
        assert!(!read_legacy_options(&shared).active);

        // Startup D2R_LEGACY_MODE=1 activates Legacy mode immediately.
        let env_store = test_store(&[("D2R_LEGACY_MODE", "1")]);
        assert!(read_legacy_options(&env_store).active);
        assert!(read_legacy_options(&env_store).widescreen);

        let env_4x3 = test_store(&[(disp_opts::LEGACY_ASPECT_ENV, "4:3")]);
        assert!(!read_legacy_options(&env_4x3).widescreen);
        let env_16x9 = test_store(&[(disp_opts::LEGACY_ASPECT_ENV, "16:9")]);
        assert!(read_legacy_options(&env_16x9).widescreen);
    }

    #[test]
    fn legacy_video_options_are_supported_in_world_builds() {
        let ids = [
            disp_opts::ids::LEGACY_ACTIVE,
            disp_opts::ids::LEGACY_RESOLUTION,
            disp_opts::ids::LEGACY_WIDESCREEN,
            disp_opts::ids::LEGACY_EMULATION,
            disp_opts::ids::LEGACY_BLENDED_SHADOWS,
            disp_opts::ids::LEGACY_LIGHTING_QUALITY,
            disp_opts::ids::LEGACY_GAMMA,
            disp_opts::ids::LEGACY_CONTRAST,
        ];
        for id in ids {
            let status = support::option(id);
            if cfg!(feature = "world") {
                assert_eq!(
                    status,
                    Support::Applies,
                    "expected {id} to apply with feature world"
                );
            } else {
                assert!(matches!(status, Support::NotYet(_)));
            }
        }
    }

    #[test]
    fn legacy_toggle_schedule_fires_in_order_after_world_ready() {
        let mut sched = LegacyToggleSchedule::parse("5.0, 1.5, 9.0");
        assert!(!sched.is_empty());
        let t0 = Instant::now();
        // Does not fire before world is ready.
        assert!(!sched.poll(false, t0));
        // Ready starts clock at t0.
        assert!(!sched.poll(true, t0));
        assert!(sched.poll(true, t0 + std::time::Duration::from_millis(1500)));
        assert!(!sched.poll(true, t0 + std::time::Duration::from_millis(4000)));
        assert!(sched.poll(true, t0 + std::time::Duration::from_millis(5000)));
        assert!(sched.poll(true, t0 + std::time::Duration::from_millis(9500)));
        assert!(!sched.poll(true, t0 + std::time::Duration::from_millis(20_000)));
    }

    #[test]
    fn classic_ui_mode_for_options_handles_hd_pillarbox_and_widescreen() {
        use d2r_ui::assets::UiMode;

        let mut opts = disp_opts::LegacyVideoOptions::default();
        assert!(opts.widescreen);
        opts.active = false;
        assert_eq!(classic_ui_mode_for_options(&opts, [1920, 1080]), UiMode::Hd);
        assert_eq!(
            classic_ui_mode_for_options_with_aspect(&opts, [1920, 1080], true),
            UiMode::Hd
        );

        let no_env_override = std::env::var(disp_opts::LEGACY_ASPECT_ENV)
            .ok()
            .as_deref()
            .and_then(disp_opts::parse_legacy_aspect_env)
            .is_none();

        opts.active = true;
        opts.resolution = "800x600".into();

        // Default widescreen (true): 1066x600 at 1920x1080 without stretch.
        let mode_1080 = classic_ui_mode_for_options_with_aspect(&opts, [1920, 1080], opts.widescreen);
        if no_env_override {
            assert_eq!(classic_ui_mode_for_options(&opts, [1920, 1080]), mode_1080);
        }
        let UiMode::Classic { viewport, ref_size } = mode_1080 else {
            panic!("expected Classic mode for 800x600 widescreen at 1920x1080");
        };
        assert_eq!(ref_size, [1066.0, 600.0]);
        assert!(viewport.x >= 0.0 && viewport.x <= 1.0);
        assert!(viewport.y.abs() < 1e-2);
        assert!((viewport.w / viewport.h - 1066.0 / 600.0).abs() < 1e-4);
        assert!((viewport.h - 1080.0).abs() < 1e-2);

        // 16:10 (1920x1200): 960x600 fills the viewport without stretch.
        let mode_1200 = classic_ui_mode_for_options_with_aspect(&opts, [1920, 1200], opts.widescreen);
        if no_env_override {
            assert_eq!(classic_ui_mode_for_options(&opts, [1920, 1200]), mode_1200);
        }
        let UiMode::Classic { viewport, ref_size } = mode_1200 else {
            panic!("expected Classic mode for 800x600 widescreen at 1920x1200");
        };
        assert_eq!([viewport.x, viewport.y, viewport.w, viewport.h], [0.0, 0.0, 1920.0, 1200.0]);
        assert_eq!(ref_size, [960.0, 600.0]);

        // Ultrawide (2560x1080): clamped to 1066x600 with centered black side bars.
        let mode_uw = classic_ui_mode_for_options_with_aspect(&opts, [2560, 1080], opts.widescreen);
        if no_env_override {
            assert_eq!(classic_ui_mode_for_options(&opts, [2560, 1080]), mode_uw);
        }
        let UiMode::Classic { viewport, ref_size } = mode_uw else {
            panic!("expected Classic mode for 800x600 widescreen at 2560x1080");
        };
        assert_eq!(ref_size, [1066.0, 600.0]);
        assert!(viewport.x > 300.0);
        assert!(viewport.y.abs() < 1e-2);
        assert!((viewport.w / viewport.h - 1066.0 / 600.0).abs() < 1e-4);
        assert!((viewport.h - 1080.0).abs() < 1e-2);

        // 640x480 widescreen: 853x480 at 1920x1080, 768x480 at 1920x1200.
        opts.resolution = "640x480".into();
        let mode_480_1080 = classic_ui_mode_for_options_with_aspect(&opts, [1920, 1080], opts.widescreen);
        if no_env_override {
            assert_eq!(classic_ui_mode_for_options(&opts, [1920, 1080]), mode_480_1080);
        }
        let UiMode::Classic { viewport, ref_size } = mode_480_1080 else {
            panic!("expected Classic mode for 640x480 widescreen at 1920x1080");
        };
        assert_eq!(ref_size, [853.0, 480.0]);
        assert!((viewport.w / viewport.h - 853.0 / 480.0).abs() < 1e-4);
        assert!((viewport.h - 1080.0).abs() < 1e-2);

        let UiMode::Classic { viewport, ref_size } =
            classic_ui_mode_for_options_with_aspect(&opts, [1920, 1200], true)
        else {
            panic!("expected Classic mode for 640x480 widescreen at 1920x1200");
        };
        assert_eq!([viewport.x, viewport.y, viewport.w, viewport.h], [0.0, 0.0, 1920.0, 1200.0]);
        assert_eq!(ref_size, [768.0, 480.0]);

        // widescreen == false: 800x600 and 640x480 pillarboxed at 1920x1080.
        opts.widescreen = false;
        opts.resolution = "800x600".into();
        let mode_pillar = classic_ui_mode_for_options_with_aspect(&opts, [1920, 1080], opts.widescreen);
        if no_env_override {
            assert_eq!(classic_ui_mode_for_options(&opts, [1920, 1080]), mode_pillar);
        }
        let UiMode::Classic { viewport, ref_size } = mode_pillar else {
            panic!("expected Classic mode for 800x600 pillarbox");
        };
        assert!((viewport.x - 240.0).abs() < 1e-2);
        assert!(viewport.y.abs() < 1e-2);
        assert!((viewport.w - 1440.0).abs() < 1e-2);
        assert!((viewport.h - 1080.0).abs() < 1e-2);
        assert_eq!(ref_size, [800.0, 600.0]);

        opts.resolution = "640x480".into();
        let UiMode::Classic { viewport, ref_size } =
            classic_ui_mode_for_options_with_aspect(&opts, [1920, 1080], false)
        else {
            panic!("expected Classic mode for 640x480 pillarbox");
        };
        assert!((viewport.x - 240.0).abs() < 1e-2);
        assert!((viewport.w - 1440.0).abs() < 1e-2);
        assert_eq!(ref_size, [640.0, 480.0]);
    }

    #[test]
    fn difficulty_string_parsing_maps_all_classic_tiers() {
        assert_eq!(parse_difficulty_index("normal"), 0);
        assert_eq!(parse_difficulty_index("0"), 0);
        assert_eq!(parse_difficulty_index("Nightmare"), 1);
        assert_eq!(parse_difficulty_index("1"), 1);
        assert_eq!(parse_difficulty_index("HELL"), 2);
        assert_eq!(parse_difficulty_index("2"), 2);
    }

    #[cfg(feature = "world")]
    #[test]
    fn zero_reload_legacy_hd_roundtrip_preserves_bridge_state() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::d2r_legacy::renderer::{LegacyResolution, LegacyViewport};
        use d2r_render::world_host::legacy::LegacyUiViewport;
        use d2r_ui::assets::UiMode;

        for (res_str, res) in [
            ("640x480", LegacyResolution::Res640x480),
            ("800x600", LegacyResolution::Res800x600),
        ] {
            for dst in [(1920, 1080), (1920, 1200), (2560, 1080), (1024, 768)] {
                for aspect in [LegacyAspectMode::Pillarbox4x3, LegacyAspectMode::WidescreenFit] {
                    let src = res.effective_size(dst, aspect);
                    let vp = LegacyViewport::new(src, dst, aspect, (157.0, 82.0));
                    let ui_vp = LegacyUiViewport::from_viewport(&vp);
                    let mut opts = disp_opts::LegacyVideoOptions::default();
                    opts.active = true;
                    opts.resolution = res_str.into();
                    opts.widescreen = aspect == LegacyAspectMode::WidescreenFit;
                    let mode = classic_ui_mode_for_options_with_aspect(
                        &opts,
                        [dst.0, dst.1],
                        aspect == LegacyAspectMode::WidescreenFit,
                    );
                    assert_eq!(
                        mode,
                        UiMode::classic(
                            d2r_ui::draw::Rect::new(
                                ui_vp.rect[0],
                                ui_vp.rect[1],
                                ui_vp.rect[2],
                                ui_vp.rect[3],
                            ),
                            ui_vp.ref_size,
                        )
                    );
                    for (wx, wy) in [(157.0, 82.0), (162.5, 79.25), (150.0, 88.0)] {
                        let (sx, sy) = vp.world_to_screen(wx, wy);
                        let (rwx, rwy) = vp.screen_to_world(sx, sy).expect("in-bounds world point");
                        assert!(
                            (rwx - wx).abs() < 1e-3 && (rwy - wy).abs() < 1e-3,
                            "roundtrip mismatch dst={dst:?} src={src:?} aspect={aspect:?}: ({wx},{wy}) -> ({sx},{sy}) -> ({rwx},{rwy})"
                        );
                    }
                }
            }
        }
    }

    #[cfg(feature = "world")]
    #[test]
    fn legacy_bridge_retains_aspect_override_and_detects_widescreen_toggle() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;

        let mut bridge = LegacyClientBridge::default();
        assert_eq!(bridge.aspect_override(), None);

        bridge.set_aspect(LegacyAspectMode::Pillarbox4x3);
        assert_eq!(bridge.aspect_override(), Some(LegacyAspectMode::Pillarbox4x3));

        bridge.set_aspect(LegacyAspectMode::WidescreenFit);
        assert_eq!(bridge.aspect_override(), Some(LegacyAspectMode::WidescreenFit));

        bridge.clear_aspect_override();
        assert_eq!(bridge.aspect_override(), None);

        let wide = disp_opts::LegacyVideoOptions::default();
        let mut pillar = wide.clone();
        pillar.widescreen = false;
        assert_ne!(wide, pillar);
    }

    #[cfg(feature = "world")]
    #[test]
    fn legacy_bridge_tracks_peer_facing_overlays_and_overhead_projection() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::d2r_legacy::cof::delta_to_dir64;
        use d2r_render::d2r_legacy::renderer::LegacyViewport;
        use d2r_render::d2r_legacy::tints::EquipSlot;
        use d2r_render::locomotion::{HeroMotion, Locomotion};
        use d2r_render::world_frame::unit_overlay::{StagedOverlayOwner, StagedOverlays};
        use d2r_render::world_frame::{OtherPlayer, OtherPlayerPose};
        use d2r_render::world_host::legacy::{LegacyFrameOutput, LegacyUiViewport};

        let mut bridge = LegacyClientBridge::default();
        let t0 = Instant::now();
        let peer_a = OtherPlayer {
            id: 9,
            generation: 1,
            class: 1,
            ground_hd: [300.0, 200.0],
            pose: OtherPlayerPose::Loco(HeroMotion { mode: Locomotion::Run, rate: 1.0 }),
            worn: vec![("cap".into(), "head".into()), ("sst".into(), "rarm".into())],
            corpse_of: None,
        };
        let peer_eq = live::build_equipped_items(&peer_a.worn, None, |_| None);
        assert_eq!(peer_eq.len(), 2);
        assert_eq!(peer_eq[0].slot, EquipSlot::Head);
        assert_eq!(peer_eq[0].code, "cap");
        assert_eq!(peer_eq[1].slot, EquipSlot::RightArm);
        assert_eq!(peer_eq[1].code, "sst");
        bridge.sync_overlay_poses(t0, None, None, std::slice::from_ref(&peer_a));
        let mut peer_b = peer_a.clone();
        peer_b.ground_hd = [308.0, 208.0];
        bridge.sync_overlay_poses(
            t0 + std::time::Duration::from_millis(50),
            None,
            None,
            std::slice::from_ref(&peer_b),
        );
        let owner = StagedOverlayOwner::Other { id: 9, generation: 1 };
        let pose = bridge.overlay_tracker_mut().overlay_pose(owner).expect("peer pose");
        assert!((pose.at[0] - 154.0).abs() < 1e-3 && (pose.at[2] - 104.0).abs() < 1e-3);
        let serial = bridge.overlay_tracker_mut().start_overlay(26, pose).expect("start overlay");
        assert!(bridge.overlay_tracker_mut().overlay_playing(serial));
        let collected = bridge
            .overlay_tracker_mut()
            .collect_inputs(t0 + std::time::Duration::from_millis(100));
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].dir64, delta_to_dir64(4.0, 4.0));

        let vp = LegacyViewport::new((800, 600), (1920, 1080), LegacyAspectMode::Pillarbox4x3, (154.0, 104.0));
        let out = LegacyFrameOutput {
            viewport: vp,
            ui_viewport: LegacyUiViewport::from_viewport(&vp),
            unit_bounds: Vec::new(),
            unit_name_anchors: Vec::new(),
            object_bounds: Vec::new(),
            object_roots: vec![(77, [960.0, 500.0])],
            stash_root: None,
            item_bounds: Vec::new(),
            player_bounds: vec![(9, [920.0, 480.0, 80.0, 120.0])],
        };
        let roots = vec![
            (0, super::super::overhead::OverheadTarget::OtherPlayer(9), [154.0, 0.0, 104.0]),
            (1, super::super::overhead::OverheadTarget::Object(77), [f32::NAN; 3]),
        ];
        let pts = live::project_overhead_points(&roots, &out, [1920, 1080]);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].0, 0);
        assert!((pts[0].1[0] - 960.0).abs() < 1e-2 && (pts[0].1[1] - 540.0).abs() < 1e-2);
        assert_eq!(pts[1], (1, [960.0, 500.0]));
    }

    #[cfg(feature = "world")]
    #[test]
    fn legacy_world_to_screen_and_unit_hover_stay_inside_viewport() {
        use crate::monster_view::ActorKey;
        use crate::presentation::world_view::{actor_of_supplier, frame_picks, FrameBounds};
        use crate::presentation::{TargetRank, TargetView};
        use crate::world_pointer::{cursor_picks, frame_target_with_corpse, PointerSnapshot, PointerUnit};
        use d2_gs::d2gs::Position;
        use d2_gs::monsters::ServerUnitId;
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::d2r_legacy::renderer::LegacyViewport;
        use d2r_render::world_host::legacy::{LegacyFrameOutput, LegacyUiViewport};

        let mut bridge = LegacyClientBridge::default();
        assert_eq!(bridge.world_to_screen([150.0, 90.0]), None);

        let vp = LegacyViewport::new((800, 600), (800, 450), LegacyAspectMode::Pillarbox4x3, (150.0, 90.0));
        let ui_vp = LegacyUiViewport::from_viewport(&vp);
        let [vx, vy, vw, vh] = ui_vp.rect;
        assert!((vx - 100.0).abs() < 1e-2 && (vw - 600.0).abs() < 1e-2 && (vh - 450.0).abs() < 1e-2);

        let key = ActorKey { id: ServerUnitId(42), spawn: 3 };
        let supplier = (u64::from(key.spawn) << 32) | u64::from(key.id.0);
        let enemy_rect = vp.world_box_to_screen(152.0, 91.0, [-18, -56, 18, 4]);
        bridge.set_last_output_for_test(LegacyFrameOutput {
            viewport: vp,
            ui_viewport: ui_vp,
            unit_bounds: vec![(supplier, enemy_rect)],
            unit_name_anchors: vec![(supplier, [enemy_rect[0] + enemy_rect[2] * 0.5, enemy_rect[1]])],
            object_bounds: Vec::new(),
            object_roots: Vec::new(),
            stash_root: None,
            item_bounds: Vec::new(),
            player_bounds: Vec::new(),
        });

        let center = bridge.world_to_screen([150.0, 90.0]).expect("camera center projects");
        assert!((center[0] - 400.0).abs() < 1e-2 && (center[1] - 225.0).abs() < 1e-2);

        let near = bridge.world_to_screen([152.0, 91.0]).expect("nearby enemy projects inside viewport");
        assert!(near[0] >= vx && near[0] <= vx + vw && near[1] >= vy && near[1] <= vy + vh);
        assert_eq!(bridge.world_to_screen([500.0, 90.0]), None, "off-screen / pillarbox point rejected");
        assert_eq!(bridge.world_to_screen([f32::NAN, 90.0]), None);

        let hover_px = [enemy_rect[0] + enemy_rect[2] * 0.5, enemy_rect[1] + enemy_rect[3] * 0.5];
        let hits: Vec<ActorKey> = bridge.cursor_hits_units(hover_px).into_iter().filter_map(actor_of_supplier).collect();
        assert_eq!(hits, vec![key]);

        let pointer = PointerSnapshot {
            player: Some(Position { x: 150, y: 90 }),
            units: vec![PointerUnit {
                key,
                depth: 243.0,
                hoverable: true,
                corpse: false,
                allied_pet: false,
                owned_pet_assignment: None,
                pet: false,
                interact: false,
                title: Some(TargetView {
                    name: "Skeleton".into(),
                    life: 0.75,
                    rank: TargetRank::Normal,
                    corpse: false,
                    descriptor: None,
                    immunity_masks: [0; 3],
                }),
            }],
            ..Default::default()
        };
        let bounds = FrameBounds { units: vec![(supplier, enemy_rect)], ..Default::default() };
        let mut picks = (*frame_picks(Some(&pointer), Some(&bounds), [800.0, 450.0]).unwrap()).clone();
        cursor_picks(&mut picks, hover_px, &hits);
        let target = frame_target_with_corpse(Some(&pointer), Some(&picks), Some(hover_px), &[], None, false)
            .expect("hovered skeleton populates native monster target");
        assert_eq!(target.name, "Skeleton");
        assert!((target.life - 0.75).abs() < 1e-4);
    }

    #[cfg(feature = "world")]
    #[test]
    fn bridge_syncs_states_equipment_colors_and_skill_casts() {
        use d2r_render::d2r_legacy::tints::EquipSlot;
        use d2r_render::equip::colour::ColourItem;

        let mut bridge = LegacyClientBridge::default();
        bridge.sync_unit_states(&[((0, 1), vec![33, 128]), ((1, 42), vec![2, 9])]);
        bridge.set_local_worn(Some(vec![
            ("qui".into(), "tors".into()),
            ("ssd".into(), "rarm".into()),
            ("buc".into(), "larm".into()),
        ]));
        bridge.record_player_cast(112, [100.0, 100.0], [108.0, 102.0], 5, live::cast_rates(None, None));
        assert_eq!(bridge.debug_counts(), (2, 3, 1));

        let colours = vec![
            (
                "tors".into(),
                ColourItem {
                    code: "qui".into(),
                    ethereal: true,
                    ..Default::default()
                },
            ),
            (
                "rarm".into(),
                ColourItem {
                    code: "ssd".into(),
                    ethereal: false,
                    ..Default::default()
                },
            ),
        ];
        let worn = vec![("qui".into(), "tors".into()), ("ssd".into(), "rarm".into())];
        let equipped = live::build_equipped_items(&worn, Some(&colours), |ci| {
            (ci.code == "qui").then(|| "cblu".into())
        });
        assert_eq!(equipped.len(), 2);
        assert_eq!(equipped[0].slot, EquipSlot::Torso);
        assert_eq!(equipped[0].color_code.as_deref(), Some("cblu"));
        assert!(equipped[0].ethereal);
        assert_eq!(equipped[1].slot, EquipSlot::RightArm);
        assert_eq!(equipped[1].color_code, None);
    }

    /// Median XL 2012 skills.txt cells and installed animdata.d2 records, enough for the action poses below.
    #[cfg(feature = "world")]
    mod actions {
        use super::live::cast_rates;
        use super::*;
        use d2r_render::attack::{AttackRates, ModeTables};
        use d2r_render::d2r_legacy::anim_data::{AnimDataRecord, AnimDataTable, ANIM_DATA_FLAGS_LEN};
        use d2r_render::locomotion::{HeroMotion, Locomotion};
        use d2r_render::world_frame::{CastRates, OtherPlayer, OtherPlayerPose};
        use d2r_render::world_host::legacy::{LegacyAction, LegacyHeroMode as M};
        use std::time::Duration;

        const SKILLS: &str = "*Id\tanim\tseqtrans\tseqnum\tseqinput\tUseAttackRate\trepeat
0\tA1\tA1\t\t\t1\t
1\tKK\tKK\t\t\t\t
36\tSC\tSC\t\t\t\t
306\tTH\tTH\t\t\t1\t
309\tSQ\tSQ\t6\t10\t\t1
320\tA2\tA2\t\t\t1\t
356\t\t\t\t\t\t
107	SQ	A1	4		1	
151	SQ	SQ	10		1	
";
        const ANIMS: [(&str, u32, u32); 5] =
            [("AMA11HT", 15, 256), ("AMA21HT", 15, 256), ("AMTH1HT", 16, 256), ("AMKK1HT", 12, 256), ("AMSC1HT", 20, 320)];

        fn rate(attack: i32) -> AttackRates {
            AttackRates { attack, ..Default::default() }
        }

        fn resolve(skill: u32, rates: CastRates) -> Option<LegacyAction> {
            let mut anims = AnimDataTable::new();
            for (name, frames_per_dir, anim_speed) in ANIMS {
                anims.insert(AnimDataRecord { cof_name: name.into(), frames_per_dir, anim_speed, frame_flags: [0; ANIM_DATA_FLAGS_LEN] });
            }
            let tables = ModeTables::parse(anims.to_bytes(), b"Token\nAM\n", SKILLS.as_bytes());
            LegacyAction::resolve(&tables, "am", "1ht", skill, rates, &|_, wc| wc == "1ht")
        }

        fn cast(bridge: &mut LegacyClientBridge, skill: u16, rates: CastRates) -> Instant {
            bridge.record_player_cast(skill, [100., 100.], [108., 102.], 1, rates);
            Instant::now()
        }

        fn ms(at: Instant, ms: u64) -> Instant {
            at + Duration::from_millis(ms)
        }

        fn hero(bridge: &mut LegacyClientBridge, now: Instant, base: M) -> (M, Option<u16>) {
            bridge.step_hero(now, base, resolve)
        }

        #[test]
        fn the_hero_plays_the_mode_of_the_skill() {
            for (skill, mode) in [(0, M::Attack), (320, M::Attack2), (306, M::Throw), (1, M::Kick), (36, M::Cast), (309, M::Cast)] {
                let mut b = LegacyClientBridge::default();
                let t = cast(&mut b, skill, cast_rates(None, None));
                assert_eq!(hero(&mut b, t, M::Neutral), (mode, Some(0)), "skill {skill}");
            }
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 356, cast_rates(None, None));
            assert_eq!(hero(&mut b, t, M::Neutral), (M::Neutral, None), "a stance has no pose");
        }

        #[test]
        fn the_pose_lasts_the_animation_at_its_own_rate_and_ends() {
            let end = |skill: u16, rates: CastRates| {
                let mut b = LegacyClientBridge::default();
                let t = cast(&mut b, skill, rates);
                (0..2000).step_by(5).find(|&at| hero(&mut b, ms(t, at), M::Neutral).1.is_none()).expect("the pose ends")
            };
            let near = |got: u64, want: u64| assert!(got.abs_diff(want) <= 10, "{got} ms, want {want} ms");
            // Attack: 15 frames at 25 per second (the old pose ended at 360 ms), attack rate only.
            near(end(0, cast_rates(None, None)), 600);
            near(end(0, cast_rates(Some(200), Some(rate(150)))), 400);
            // Cast: 20 frames at speed 320, cast rate only.
            near(end(36, cast_rates(None, Some(rate(175)))), 640);
            near(end(36, cast_rates(Some(120), None)), 400);
        }

        #[test]
        fn a_repeated_attack_restarts_and_the_other_states_win() {
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 0, cast_rates(None, None));
            assert_eq!(hero(&mut b, ms(t, 400), M::Neutral), (M::Attack, Some(10)));
            let t = cast(&mut b, 0, cast_rates(None, None));
            assert_eq!(hero(&mut b, t, M::Neutral), (M::Attack, Some(0)));
            // Arriving at the target, then walking off: the walk shows and the swing does not come back.
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 0, cast_rates(None, None));
            assert_eq!(hero(&mut b, t, M::Run).0, M::Attack);
            assert_eq!(hero(&mut b, ms(t, 80), M::Neutral).0, M::Attack);
            assert_eq!(hero(&mut b, ms(t, 160), M::Run), (M::Run, None));
            assert_eq!(hero(&mut b, ms(t, 240), M::Neutral), (M::Neutral, None));
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 0, cast_rates(None, None));
            assert_eq!(hero(&mut b, t, M::Neutral).0, M::Attack);
            assert_eq!(hero(&mut b, ms(t, 80), M::Death), (M::Death, None));
            assert_eq!(hero(&mut b, ms(t, 160), M::Neutral), (M::Neutral, None));
        }

        #[test]
        fn a_travelling_skill_repeats_its_rows_until_arrival() {
            // Whirlwind: 8 rows (320 ms) for as long as the hero moves, then the stand.
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 151, cast_rates(None, None));
            for at in (0..1500).step_by(20) {
                assert_eq!(hero(&mut b, ms(t, at), M::Walk).0, M::Attack, "{at} ms");
            }
            assert_eq!(hero(&mut b, ms(t, 1600), M::Neutral), (M::Neutral, None));
            // Charge: the run repeats, and the swing starts on arrival.
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 107, cast_rates(None, None));
            for at in (0..1500).step_by(20) {
                assert_eq!(hero(&mut b, ms(t, at), M::Run).0, M::Run, "{at} ms");
            }
            assert_eq!(hero(&mut b, ms(t, 1510), M::Neutral), (M::Attack, Some(1)));
            assert_eq!(hero(&mut b, ms(t, 1700), M::Neutral).0, M::Attack);
            assert_eq!(hero(&mut b, ms(t, 1900), M::Neutral), (M::Neutral, None));
            // Another player spins for as long as it has the Whirlwind state.
            let stand = HeroMotion { mode: Locomotion::Neutral, rate: 1. };
            let pose = OtherPlayerPose::Cast { level: None, skill: 151, serial: 1, target_hd: None, stand, rates: None };
            let p = [OtherPlayer { id: 9, generation: 1, class: 0, ground_hd: [300., 200.], pose, worn: Vec::new(), corpse_of: None }];
            let mut b = LegacyClientBridge::default();
            let mut peer = |now, states: &[((u8, u32), Vec<u16>)]| {
                b.sync_unit_states(states);
                b.update_peers(now, None, &p);
                b.step_peers(now, &p, |_, skill, rates| resolve(skill, rates));
                b.peer_action_for_test(9, 1)
            };
            for at in (0..1500).step_by(20) {
                assert_eq!(peer(ms(t, at), &[((0, 9), vec![174])]).unwrap().0, M::Attack, "{at} ms");
            }
            assert_eq!(peer(ms(t, 1600), &[]), None);
            // Without movement the rows play once.
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 151, cast_rates(None, None));
            assert_eq!(hero(&mut b, t, M::Neutral), (M::Attack, Some(0)));
            assert_eq!(hero(&mut b, ms(t, 340), M::Neutral), (M::Neutral, None));
        }

        #[test]
        fn a_held_channel_waits_on_its_hold_row() {
            let mut b = LegacyClientBridge::default();
            let t = cast(&mut b, 309, cast_rates(None, None));
            b.set_held(Some((309, [108., 102.])));
            assert_eq!(hero(&mut b, ms(t, 200), M::Neutral), (M::Cast, Some(5)));
            for at in (500..5000).step_by(100) {
                assert_eq!(hero(&mut b, ms(t, at), M::Neutral), (M::Cast, Some(9)));
            }
            b.set_held(None);
            assert_eq!(hero(&mut b, ms(t, 5020), M::Neutral).0, M::Cast);
            assert_eq!(hero(&mut b, ms(t, 5200), M::Neutral), (M::Neutral, None));
        }

        #[test]
        fn other_players_play_the_mode_and_rate_of_their_skill() {
            let stand = HeroMotion { mode: Locomotion::Neutral, rate: 1. };
            let player = |pose| OtherPlayer { id: 9, generation: 1, class: 0, ground_hd: [300., 200.], pose, worn: Vec::new(), corpse_of: None };
            let casting = |skill, serial, rates| player(OtherPlayerPose::Cast { level: None, skill, serial, target_hd: None, stand, rates });
            let see = |b: &mut LegacyClientBridge, now, p: &OtherPlayer| {
                let p = std::slice::from_ref(p);
                // The overlay sync sees a cast first, as in a real frame.
                b.sync_overlay_poses(now, None, None, p);
                b.step_peers(now, p, |_, skill, rates| resolve(skill, rates));
                b.peer_action_for_test(9, 1)
            };
            let t = Instant::now();
            for (skill, mode) in [(0, M::Attack), (320, M::Attack2), (306, M::Throw), (1, M::Kick), (36, M::Cast)] {
                let mut b = LegacyClientBridge::default();
                assert_eq!(see(&mut b, t, &casting(skill, 1, None)), Some((mode, 0)), "skill {skill}");
            }
            // The attack rate times a swing; the cast rate a spell.
            let ends = |skill, rates| {
                let mut b = LegacyClientBridge::default();
                (0..2000).step_by(5).find(|&at| see(&mut b, ms(t, at), &casting(skill, 1, Some(rates))).is_none()).unwrap()
            };
            assert_eq!(ends(0, CastRates { fcr: 120, attack: rate(150) }), 400);
            assert_eq!(ends(36, CastRates { fcr: 120, attack: rate(15) }), 400);
            // The next serial restarts; standing keeps the swing; walking ends it.
            let mut b = LegacyClientBridge::default();
            assert_eq!(see(&mut b, t, &casting(0, 1, None)), Some((M::Attack, 0)));
            assert_eq!(see(&mut b, ms(t, 200), &casting(0, 1, None)), Some((M::Attack, 5)));
            assert_eq!(see(&mut b, ms(t, 240), &casting(0, 2, None)), Some((M::Attack, 0)));
            assert_eq!(see(&mut b, ms(t, 280), &player(OtherPlayerPose::Loco(stand))), Some((M::Attack, 1)));
            let run = HeroMotion { mode: Locomotion::Run, rate: 1. };
            assert_eq!(see(&mut b, ms(t, 320), &player(OtherPlayerPose::Loco(run))), None);
        }
    }
    #[cfg(feature = "world")]
    #[test]
    fn project_overhead_points_handles_local_peer_object_and_offscreen_culling() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::d2r_legacy::renderer::LegacyViewport;
        use d2r_render::world_host::legacy::{LegacyFrameOutput, LegacyUiViewport};

        let vp = LegacyViewport::new(
            (800, 600),
            (1920, 1080),
            LegacyAspectMode::Pillarbox4x3,
            (154.0, 104.0),
        );
        let out = LegacyFrameOutput {
            viewport: vp,
            ui_viewport: LegacyUiViewport {
                rect: [240.0, 0.0, 1440.0, 1080.0],
                ref_size: [800.0, 600.0],
                aspect: LegacyAspectMode::Pillarbox4x3,
            },
            unit_bounds: Vec::new(),
            unit_name_anchors: Vec::new(),
            object_bounds: Vec::new(),
            object_roots: vec![(77, [960.0, 500.0]), (78, [2500.0, 500.0])],
            stash_root: None,
            item_bounds: Vec::new(),
            player_bounds: vec![
                (9, [920.0, 480.0, 80.0, 120.0]),
                (10, [2100.0, 480.0, 80.0, 120.0]),
            ],
        };
        let roots = vec![
            (0, super::super::overhead::OverheadTarget::Local, [154.0, 0.0, 104.0]),
            (1, super::super::overhead::OverheadTarget::OtherPlayer(9), [154.0, 0.0, 104.0]),
            (2, super::super::overhead::OverheadTarget::OtherPlayer(10), [154.0, 0.0, 104.0]),
            (3, super::super::overhead::OverheadTarget::Object(77), [f32::NAN; 3]),
            (4, super::super::overhead::OverheadTarget::Object(78), [f32::NAN; 3]),
        ];
        let pts = live::project_overhead_points(&roots, &out, [1920, 1080]);
        assert_eq!(pts.len(), 3, "local, onscreen peer, and onscreen object project; offscreen entries culled");
        assert_eq!(pts[0].0, 0);
        assert!((pts[0].1[0] - 960.0).abs() < 1e-2 && (pts[0].1[1] - 540.0).abs() < 1e-2);
        assert_eq!(pts[1].0, 1);
        assert!((pts[1].1[0] - 960.0).abs() < 1e-2 && (pts[1].1[1] - 540.0).abs() < 1e-2);
        assert_eq!(pts[2], (3, [960.0, 500.0]));
    }
}
