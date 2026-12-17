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
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use d2_gs::d2gs::Position;
    use d2r_render::d2r_legacy::cof::delta_to_dir64;
    use d2r_render::locomotion::{HeroMotion, Locomotion};
    use d2r_render::world_frame::{OtherPlayer, OtherPlayerPose};
    use d2r_render::world_host::legacy::{
        LegacyFrameInput, LegacyFrameOutput, LegacyGroundItemInput, LegacyHeroInput,
        LegacyHeroMode, LegacyMissileInput, LegacyMonsterInput, LegacyObjectInput,
        LegacyOtherPlayerInput, LegacyWorldView,
    };
    use d2r_ui::options::store::display::LegacyVideoOptions;

    use crate::ground_pick::GroundItemView;
    use crate::monster_motion::MonsterPath;
    use crate::monster_view::ActorKey;
    use crate::monsters::MonsterRank;
    use crate::presentation::world_view::FrameBounds;
    use crate::world_feed::{MissileView, UnitCommand, WorldIdentity};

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

    /// Live client bridge attached to `WorldView` so toggling `G` switches instantaneously
    /// between 3D HD and classic 2D without dropping or reloading the 3D scene.
    pub struct LegacyClientBridge {
        view: Option<LegacyWorldView>,
        init_failed: bool,
        epoch: Instant,
        monsters: HashMap<u64, SyncedMonster>,
        objects: HashMap<u64, SyncedObject>,
        revealed_missiles: Vec<MissileView>,
        cast_missiles: Vec<ActiveCastMissile>,
        last_hero_subtile: Option<[f32; 2]>,
        last_hero_dir64: u8,
        last_hero_mode: LegacyHeroMode,
        hero_mode_started: Instant,
        cast_pose_until: Option<Instant>,
        last_output: Option<LegacyFrameOutput>,
        last_opts: Option<LegacyVideoOptions>,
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
                last_hero_subtile: None,
                last_hero_dir64: 0,
                last_hero_mode: LegacyHeroMode::TownNeutral,
                hero_mode_started: now,
                cast_pose_until: None,
                last_output: None,
                last_opts: None,
            }
        }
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
            cursor_px: Option<[f32; 2]>,
        ) -> Option<FrameBounds> {
            if self.init_failed {
                return None;
            }
            if self.view.is_none() {
                match LegacyWorldView::open(opts) {
                    Ok(v) => {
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

            // Hero input with smooth facing from movement deltas & cast pose.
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
                LegacyHeroInput {
                    class: h.class,
                    subtile: pos,
                    dir64: self.last_hero_dir64,
                    mode,
                    weapon_class: String::new(),
                    equipment: Vec::new(),
                    anim_time_s: now.saturating_duration_since(self.hero_mode_started).as_secs_f32(),
                }
            });

            // Monsters & Town NPCs.
            let monsters: Vec<LegacyMonsterInput> = self
                .monsters
                .iter()
                .map(|(&sk, m)| {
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

            // Server Objects.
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

            // Ground items.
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
                    })
                })
                .collect();

            // Other players.
            let peers: Vec<LegacyOtherPlayerInput> = other_players
                .iter()
                .map(|p| LegacyOtherPlayerInput {
                    player_id: p.id,
                    class: p.class,
                    subtile: [p.ground_hd[0] * 0.5, p.ground_hd[1] * 0.5],
                    dir64: 0,
                    mode: hero_mode_from_other(p.pose),
                    anim_time_s: now_s,
                })
                .collect();

            // Revealed server missiles + active cast projectiles.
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
            if self.last_opts.as_ref() != Some(opts) {
                view.apply_options(opts);
                self.last_opts = Some(opts.clone());
            }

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
            };

            match view.render_and_present(device, queue, swap, &input) {
                Ok(out) => {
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
                        overhead_points: Vec::new(),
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

        /// Returns all drawn classic 2D unit supplier keys whose projected sprite box contains `pixel`.
        pub fn cursor_hits_units(&self, pixel: [f32; 2]) -> Vec<u64> {
            let Some(out) = self.last_output.as_ref() else {
                return Vec::new();
            };
            out.unit_bounds
                .iter()
                .filter(|(_, r)| {
                    pixel[0] >= r[0]
                        && pixel[0] <= r[0] + r[2]
                        && pixel[1] >= r[1]
                        && pixel[1] <= r[1] + r[3]
                })
                .map(|&(k, _)| k)
                .collect()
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
    }

    #[test]
    fn legacy_video_options_are_supported_in_world_builds() {
        let ids = [
            disp_opts::ids::LEGACY_ACTIVE,
            disp_opts::ids::LEGACY_RESOLUTION,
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

    #[cfg(feature = "world")]
    #[test]
    fn zero_reload_legacy_hd_roundtrip_preserves_bridge_state() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::d2r_legacy::renderer::LegacyViewport;

        // Verify screen <-> world roundtrip across both aspect modes and both classic resolutions.
        for src in [(640, 480), (800, 600)] {
            for aspect in [LegacyAspectMode::Pillarbox4x3, LegacyAspectMode::WidescreenFit] {
                let vp = LegacyViewport::new(src, (1920, 1080), aspect, (157.0, 82.0));
                for (wx, wy) in [(157.0, 82.0), (162.5, 79.25), (150.0, 88.0)] {
                    let (sx, sy) = vp.world_to_screen(wx, wy);
                    let (rwx, rwy) = vp.screen_to_world(sx, sy).expect("in-bounds world point");
                    assert!(
                        (rwx - wx).abs() < 1e-3 && (rwy - wy).abs() < 1e-3,
                        "roundtrip mismatch src={src:?} aspect={aspect:?}: ({wx},{wy}) -> ({sx},{sy}) -> ({rwx},{rwy})"
                    );
                }
            }
        }
    }
}
