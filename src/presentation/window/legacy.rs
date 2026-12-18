//! Client bridge for live Authentic Diablo II Legacy 2D Graphics Mode (`G` toggle).
//!
//! Synchronizes the live connected session state (local hero, monsters/town NPCs,
//! world objects, ground items, other players, server-revealed & player-cast missiles,
//! Legacy Video Options, and `G` key toggling) into `d2r_render::world_host::legacy::LegacyWorldView`
//! while keeping the 3D `WorldScene` warm for instantaneous 1-frame HD <-> Legacy switching.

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
                "d2r-client: Legacy 2D graphics mode {} (G toggle)",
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

#[cfg(feature = "world")]
pub use live::LegacyClientBridge;

#[cfg(feature = "world")]
mod live {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use d2_gs::d2gs::Position;
    use d2r_render::d2r_legacy::blit::LegacyAspectMode;
    use d2r_render::d2r_legacy::cof::{delta_to_dir64, Component};
    use d2r_render::equip::colour::{ColourItem, ColourTables};
    use d2r_render::locomotion::{HeroMotion, Locomotion};
    use d2r_render::world_frame::unit_overlay::StagedOverlayOwner;
    use d2r_render::world_frame::{OtherPlayer, OtherPlayerPose};
    use d2r_render::world_host::legacy::{
        LegacyFrameInput, LegacyFrameOutput, LegacyGroundItemInput, LegacyHeroInput,
        LegacyHeroMode, LegacyMissileInput, LegacyMonsterInput, LegacyObjectInput,
        LegacyOtherPlayerInput, LegacyOverlayTracker, LegacyUiViewport, LegacyWorldView,
    };
    use d2r_ui::options::store::display::LegacyVideoOptions;

    use crate::ground_pick::GroundItemView;
    use crate::monster_motion::MonsterPath;
    use crate::monster_view::ActorKey;
    use crate::monsters::MonsterRank;
    use crate::presentation::window::overhead::OverheadTarget;
    use crate::presentation::world_view::{actor_of_supplier, FrameBounds};
    use crate::world_feed::{MissileView, UnitCommand, WorldIdentity};

    struct GameFilesSource<'a>(&'a d2r_assets::gamefiles::GameFiles);

    impl d2r_assets::source::AssetSource for GameFilesSource<'_> {
        fn read(&mut self, original_path: &str) -> d2r_assets::Result<d2r_assets::source::AssetBytes> {
            let bytes = self.0.read(original_path)?;
            Ok(d2r_assets::source::AssetBytes::new(original_path, bytes))
        }
    }

    #[derive(Clone, Debug)]
    struct SyncedMonster {
        class_id: u32,
        subtile: [f32; 2],
        path: Option<MonsterPath>,
        path_synced_at: Instant,
        destination: Option<[f32; 2]>,
        dir64: u8,
        mode: u8,
        mode_started: Instant,
        palshift: Option<usize>,
        is_npc: bool,
    }

    #[derive(Clone, Debug)]
    struct SyncedObject {
        objects_record: i32,
        subtile: [f32; 2],
        mode: u8,
        mode_started: Instant,
    }

    #[derive(Clone, Debug)]
    struct ActiveCastMissile {
        missile_id: u16,
        from: [f32; 2],
        to: [f32; 2],
        dir64: u8,
        started: Instant,
        duration_s: f32,
    }

    #[derive(Clone, Copy, Debug)]
    struct TrackedPeer {
        subtile: [f32; 2],
        dir64: u8,
        mode: LegacyHeroMode,
        mode_started: Instant,
        last_cast_serial: Option<u32>,
    }

    pub struct LegacyClientBridge {
        view: Option<LegacyWorldView>,
        init_failed: bool,
        epoch: Instant,
        monsters: HashMap<u64, SyncedMonster>,
        objects: HashMap<u64, SyncedObject>,
        revealed_missiles: Vec<MissileView>,
        cast_missiles: Vec<ActiveCastMissile>,
        overlay_tracker: LegacyOverlayTracker,
        overlay_durations_seeded: HashSet<u32>,
        local_worn: Option<Vec<(u8, String)>>,
        worn_colours: Option<Arc<BTreeMap<u32, Vec<(String, ColourItem)>>>>,
        colour_tables: Option<ColourTables>,
        peers: HashMap<(u32, u32), TrackedPeer>,
        last_hero_subtile: Option<[f32; 2]>,
        last_hero_dir64: u8,
        last_hero_mode: LegacyHeroMode,
        hero_mode_started: Instant,
        cast_pose_until: Option<Instant>,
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
                cast_missiles: Vec::new(),
                overlay_tracker: LegacyOverlayTracker::new(),
                overlay_durations_seeded: HashSet::new(),
                local_worn: None,
                worn_colours: None,
                colour_tables: None,
                peers: HashMap::new(),
                last_hero_subtile: None,
                last_hero_dir64: 0,
                last_hero_mode: LegacyHeroMode::TownNeutral,
                hero_mode_started: now,
                cast_pose_until: None,
                last_output: None,
                last_opts: None,
                aspect_override: None,
            }
        }
    }

    pub(super) fn body_loc_of_slot(slot: &str) -> Option<u8> {
        match slot.trim().to_ascii_lowercase().as_str() {
            "head" => Some(1),
            "tors" => Some(3),
            "rarm" => Some(4),
            "larm" => Some(5),
            "srarm" | "rarm2" => Some(11),
            "slarm" | "larm2" => Some(12),
            _ => None,
        }
    }

    pub(super) fn worn_to_body_locs(worn: &[(String, String)]) -> Vec<(u8, String)> {
        worn.iter()
            .filter_map(|(code, loc)| Some((body_loc_of_slot(loc)?, code.clone())))
            .collect()
    }

    fn is_shield_item(tables: &ColourTables, code: &str) -> bool {
        !tables.is_type(code, "weap")
            && (tables.is_type(code, "shld")
                || tables.is_type(code, "shie")
                || tables.is_type(code, "ashd")
                || tables.is_type(code, "head"))
    }

    fn resolve_component_colors(
        colour_tables: Option<&ColourTables>,
        worn_colours: Option<&BTreeMap<u32, Vec<(String, ColourItem)>>>,
        player_id: u32,
        equipment: &[(Component, String)],
    ) -> Vec<(Component, u8)> {
        let (Some(tables), Some(entries)) = (colour_tables, worn_colours.and_then(|m| m.get(&player_id))) else {
            return Vec::new();
        };
        let mut out: Vec<(Component, u8)> = Vec::new();
        let mut push_color = |comp: Component, color: u8| {
            if let Some((_, existing)) = out.iter_mut().find(|(c, _)| *c == comp) {
                *existing = color;
            } else {
                out.push((comp, color));
            }
        };
        let has_comp = |comp: Component| equipment.iter().any(|(c, _)| *c == comp);
        let larm_has_weapon = entries.iter().any(|(loc, it)| {
            loc.eq_ignore_ascii_case("larm") && !is_shield_item(tables, &it.code)
        });
        for (slot_loc, item) in entries {
            let Some((_, color_row, _)) = tables.selector(item) else {
                continue;
            };
            let Ok(color_idx) = u8::try_from(color_row) else {
                continue;
            };
            match slot_loc.trim().to_ascii_lowercase().as_str() {
                "head" => push_color(Component::Hd, color_idx),
                "tors" => {
                    for comp in [
                        Component::Tr,
                        Component::Lg,
                        Component::Ra,
                        Component::La,
                        Component::S1,
                        Component::S2,
                    ] {
                        push_color(comp, color_idx);
                    }
                }
                "rarm" => {
                    if is_shield_item(tables, &item.code) {
                        push_color(Component::Sh, color_idx);
                    } else if has_comp(Component::Rh) {
                        push_color(Component::Rh, color_idx);
                        if has_comp(Component::Lh) && !larm_has_weapon {
                            push_color(Component::Lh, color_idx);
                        }
                    } else if has_comp(Component::Lh) {
                        push_color(Component::Lh, color_idx);
                    }
                }
                "larm" => {
                    if is_shield_item(tables, &item.code) {
                        push_color(Component::Sh, color_idx);
                    } else if has_comp(Component::Lh) {
                        push_color(Component::Lh, color_idx);
                    } else if has_comp(Component::Rh) {
                        push_color(Component::Rh, color_idx);
                    }
                }
                _ => {}
            }
        }
        out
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

    fn palshift_for_rank(rank: MonsterRank, color_shift: Option<u32>) -> Option<usize> {
        if let Some(shift) = color_shift {
            return Some((shift as usize) % 8);
        }
        match rank {
            MonsterRank::Normal | MonsterRank::Minion => None,
            MonsterRank::Champion => Some(2),
            MonsterRank::Unique | MonsterRank::SuperUnique => Some(4),
        }
    }

    fn hero_mode_from_motion(
        motion: Option<HeroMotion>,
        life: Option<crate::play::movement::LifeState>,
        casting: bool,
        in_town: bool,
    ) -> LegacyHeroMode {
        use crate::play::movement::LifeState;
        match life {
            Some(LifeState::Dying) => return LegacyHeroMode::Death,
            Some(LifeState::Dead | LifeState::Resurrecting) => return LegacyHeroMode::Dead,
            _ => {}
        }
        if casting {
            return LegacyHeroMode::Cast;
        }
        match motion.map(|m| m.mode) {
            Some(Locomotion::Run) => LegacyHeroMode::Run,
            Some(Locomotion::Walk | Locomotion::TownWalk) => LegacyHeroMode::Walk,
            Some(Locomotion::TownNeutral) => LegacyHeroMode::TownNeutral,
            Some(Locomotion::Neutral) => {
                if in_town {
                    LegacyHeroMode::TownNeutral
                } else {
                    LegacyHeroMode::Neutral
                }
            }
            None => {
                if in_town {
                    LegacyHeroMode::TownNeutral
                } else {
                    LegacyHeroMode::Neutral
                }
            }
        }
    }

    fn hero_mode_from_other(pose: OtherPlayerPose) -> LegacyHeroMode {
        match pose {
            OtherPlayerPose::Death => LegacyHeroMode::Death,
            OtherPlayerPose::Dead => LegacyHeroMode::Dead,
            OtherPlayerPose::Cast { .. } => LegacyHeroMode::Cast,
            OtherPlayerPose::Loco(m) => match m.mode {
                Locomotion::Run => LegacyHeroMode::Run,
                Locomotion::Walk | Locomotion::TownWalk => LegacyHeroMode::Walk,
                Locomotion::TownNeutral => LegacyHeroMode::TownNeutral,
                Locomotion::Neutral => LegacyHeroMode::Neutral,
            },
        }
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

        pub fn set_local_worn(&mut self, worn: Option<&[(String, String)]>) {
            self.local_worn = worn.map(worn_to_body_locs);
        }

        pub fn set_worn_colours(&mut self, colours: Arc<BTreeMap<u32, Vec<(String, ColourItem)>>>) {
            self.worn_colours = Some(colours);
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

        fn update_peers(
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
                let cast_serial = match p.pose {
                    OtherPlayerPose::Cast { serial, .. } => Some(serial),
                    _ => None,
                };
                let cast_dir = match p.pose {
                    OtherPlayerPose::Cast {
                        target_hd: Some(tgt),
                        ..
                    } => {
                        let dx = tgt[0] * 0.5 - subtile[0];
                        let dy = tgt[1] * 0.5 - subtile[1];
                        (dx * dx + dy * dy > 1e-4).then(|| delta_to_dir64(dx, dy))
                    }
                    _ => None,
                };
                let prev = self.peers.get(&key).copied();
                let move_dir = prev.and_then(|old| {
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
                    .or_else(|| prev.map(|t| t.dir64))
                    .or(corpse_dir)
                    .unwrap_or(0);
                let restart = prev.is_none_or(|old| {
                    old.mode != mode
                        || (cast_serial.is_some() && cast_serial != old.last_cast_serial)
                });
                let mode_started = if restart {
                    now
                } else {
                    prev.map_or(now, |old| old.mode_started)
                };
                self.peers.insert(
                    key,
                    TrackedPeer {
                        subtile,
                        dir64,
                        mode,
                        mode_started,
                        last_cast_serial: cast_serial.or_else(|| prev.and_then(|old| old.last_cast_serial)),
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
                        self.cast_missiles.clear();
                        self.peers.clear();
                        self.overlay_tracker.clear_active();
                        self.overlay_tracker.clear_poses();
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
                        self.monsters.insert(
                            sk,
                            SyncedMonster {
                                class_id: u32::from(u.class.class.0),
                                subtile: u.subtile,
                                path: u.path.clone(),
                                path_synced_at: now,
                                destination: u.destination,
                                dir64,
                                mode: u.mode,
                                mode_started,
                                palshift: palshift_for_rank(
                                    u.instance.rank().unwrap_or(MonsterRank::Normal),
                                    u.color_shift,
                                ),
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

        /// Syncs live object operating/opened modes (doors, chests, shrines).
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

        /// Records a player skill cast so the hero plays the classic cast pose and launches
        /// a classic 2D projectile when the skill maps to a missile in `skills.txt`.
        pub fn record_player_cast(
            &mut self,
            skill_id: u16,
            from_subtile: [f32; 2],
            target_subtile: [f32; 2],
        ) {
            let now = Instant::now();
            let dx = target_subtile[0] - from_subtile[0];
            let dy = target_subtile[1] - from_subtile[1];
            let dir64 = if dx * dx + dy * dy > 1e-4 {
                delta_to_dir64(dx, dy)
            } else {
                self.last_hero_dir64
            };
            self.last_hero_dir64 = dir64;
            self.cast_pose_until = Some(now + Duration::from_millis(360));
            self.hero_mode_started = now;

            let missile_id = self
                .view
                .as_ref()
                .and_then(|v| v.missile_for_skill(skill_id))
                .or(match skill_id {
                    36 => Some(30), // Fire Bolt
                    39 => Some(41), // Ice Bolt
                    47 => Some(54), // Fire Ball
                    _ => None,
                });
            if let Some(mid) = missile_id {
                let dist = dx.hypot(dy).max(1.0);
                let travel = 24.0f32;
                let nx = dx / dist;
                let ny = dy / dist;
                let to = [from_subtile[0] + nx * travel, from_subtile[1] + ny * travel];
                self.cast_missiles.push(ActiveCastMissile {
                    missile_id: mid,
                    from: from_subtile,
                    to,
                    dir64,
                    started: now,
                    duration_s: 0.95,
                });
                if self.cast_missiles.len() > 48 {
                    self.cast_missiles.remove(0);
                }
            }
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
                        if self.colour_tables.is_none() {
                            if let Some(gf) = d2r_assets::gamefiles::active() {
                                self.colour_tables = ColourTables::load(&mut GameFilesSource(gf)).ok();
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("d2r-client legacy: failed to open LegacyWorldView: {e}");
                        self.init_failed = true;
                        return None;
                    }
                }
            }

            let (hovered_unit, hovered_object) = if let (Some(px), Some(prev)) = (cursor_px, self.last_output.as_ref()) {
                let hit_rect = |r: &[f32; 4]| {
                    px[0] >= r[0] && px[0] <= r[0] + r[2] && px[1] >= r[1] && px[1] <= r[1] + r[3]
                };
                let hu = prev.unit_bounds.iter().rev().find(|(_, r)| hit_rect(r)).map(|&(k, _)| k);
                let ho = hu
                    .is_none()
                    .then(|| prev.object_bounds.iter().rev().find(|(_, r)| hit_rect(r)).map(|&(k, _)| k))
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
                let casting = self.cast_pose_until.is_some_and(|until| now < until);
                let mode = hero_mode_from_motion(hero_motion, hero_life, casting, in_town);
                if mode != self.last_hero_mode {
                    self.last_hero_mode = mode;
                    self.hero_mode_started = now;
                }
                let (weapon_class, equipment) = match (self.view.as_ref(), self.local_worn.as_deref()) {
                    (Some(view), Some(worn)) => view.resolve_classic_worn_equipment(h.class, worn),
                    _ => (String::new(), Vec::new()),
                };
                let component_colors = resolve_component_colors(
                    self.colour_tables.as_ref(),
                    self.worn_colours.as_deref(),
                    h.player,
                    &equipment,
                );
                LegacyHeroInput {
                    class: h.class,
                    subtile: pos,
                    dir64: self.last_hero_dir64,
                    mode,
                    weapon_class,
                    equipment,
                    component_colors,
                    anim_time_s: now.saturating_duration_since(self.hero_mode_started).as_secs_f32(),
                }
            });

            let monsters: Vec<LegacyMonsterInput> = self
                .monsters
                .iter()
                .map(|(&sk, m)| {
                    let (pos, dir64) = monster_pose_at(m, now);
                    LegacyMonsterInput {
                        supplier_key: sk,
                        class_id: m.class_id,
                        subtile: pos,
                        dir64,
                        mode: m.mode,
                        anim_time_s: now.saturating_duration_since(m.mode_started).as_secs_f32(),
                        palshift: m.palshift,
                        selected: hovered_unit == Some(sk),
                        is_npc: m.is_npc,
                    }
                })
                .collect();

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

            self.update_peers(now, hero, other_players);
            let peers: Vec<LegacyOtherPlayerInput> = other_players
                .iter()
                .map(|p| {
                    let subtile = [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5];
                    let tracked = self.peers.get(&(p.id, p.generation));
                    let dir64 = tracked.map_or(0, |t| t.dir64);
                    let mode = tracked.map_or_else(|| hero_mode_from_other(p.pose), |t| t.mode);
                    let anim_time_s = tracked.map_or(now_s, |t| {
                        now.saturating_duration_since(t.mode_started).as_secs_f32()
                    });
                    let worn_locs = worn_to_body_locs(&p.worn);
                    let (weapon_class, equipment) = if let Some(view) = self.view.as_ref() {
                        view.resolve_classic_worn_equipment(p.class, &worn_locs)
                    } else {
                        (String::new(), Vec::new())
                    };
                    let component_colors = resolve_component_colors(
                        self.colour_tables.as_ref(),
                        self.worn_colours.as_deref(),
                        p.id,
                        &equipment,
                    );
                    LegacyOtherPlayerInput {
                        player_id: p.id,
                        class: p.class,
                        subtile,
                        dir64,
                        mode,
                        weapon_class,
                        equipment,
                        component_colors,
                        anim_time_s,
                    }
                })
                .collect();

            self.revealed_missiles.retain(|m| m.expires > now);
            self.cast_missiles.retain(|m| {
                now.saturating_duration_since(m.started).as_secs_f32() < m.duration_s
            });
            let mut missiles = Vec::with_capacity(self.revealed_missiles.len() + self.cast_missiles.len());
            for m in &self.revealed_missiles {
                let dir64 = m
                    .first_point
                    .map_or(0, |fp| delta_to_dir64((fp[0] - m.subtile[0]) as f32, (fp[1] - m.subtile[1]) as f32));
                missiles.push(LegacyMissileInput {
                    missile_id: m.missile,
                    subtile: [m.subtile[0] as f32, m.subtile[1] as f32],
                    dir64,
                    anim_time_s: now.saturating_duration_since(m.received).as_secs_f32(),
                    z_px: 20,
                });
            }
            for m in &self.cast_missiles {
                let age = now.saturating_duration_since(m.started).as_secs_f32();
                let t = (age / m.duration_s).clamp(0.0, 1.0);
                let sx = m.from[0] + (m.to[0] - m.from[0]) * t;
                let sy = m.from[1] + (m.to[1] - m.from[1]) * t;
                missiles.push(LegacyMissileInput {
                    missile_id: m.missile_id,
                    subtile: [sx, sy],
                    dir64: m.dir64,
                    anim_time_s: age,
                    z_px: 24,
                });
            }

            let view = self.view.as_mut()?;
            let input = LegacyFrameInput {
                act: identity.act,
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
                assert_eq!(status, Support::Applies, "expected {id} to apply with feature world");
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
        assert_eq!(
            live::worn_to_body_locs(&peer_a.worn),
            vec![(1, "cap".into()), (4, "sst".into())]
        );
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
}
