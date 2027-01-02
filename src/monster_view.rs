//! monster_view: the bridge from the client monster registry to a gameplay world view.
//!
//! The view has three layers.
//! 1. [`ActorSync`] turns the registry into the **server unit -> actor input contract** ([`ActorInput`] keyed by
//!    [`ActorKey`]) with spawn / despawn / change deltas, so a renderer keeps per-instance state for exactly the
//!    live units.
//! 2. [`GameplayView`] projects an actor's server subtile onto the screen with the original gameplay camera.
//! 3. [`hover`] / [`target_view`] turn a hover over what the world renderer drew into the presentation's
//!    `TargetView`.
//!
//! It does not draw and never invents what it does not know:
//! - no pick box: a unit is offered to the hover pick only with the rectangle the world renderer reports for that
//!   exact instance, from the body it actually drew;
//! - no pose: the contract carries the server mode and when the client saw it begin; the renderer derives frames from
//!   the installed animation data;
//! - no part guess: [`ActorInput::parts`] is the server's component choice as HD part variants (monsters.rs "Model
//!   parts"); the renderer intersects it with the class entity (`monster_catalog::parts::declared_part_variants`,
//!   `PartSelection::drawable`) and keeps its own policy only where that leaves a part unlisted or unknown;
//! - no facing: see UNRESOLVED;
//! - no terrain height: projections are on the player's ground plane.
//!
//! Without renderer bounds, [`hover`] returns `None` and the title stays hidden.
//!
//! # Data lifetime
//!
//! - `MonsterRegistry` owns the live units of the current act. Its `Arc<MonsterClassView>` cache (installed name,
//!   HD token, entity path) lives as long as the registry, across acts.
//! - [`ActorSync`] owns one [`ActorInput`] per live instance. It rebuilds them only when the registry revision
//!   moves. Each input holds the class `Arc` (one shared, immutable resolution per class; no per-frame string
//!   copies) and plain copied unit fields. Nothing borrows the registry beyond a call.
//! - Renderer side, which the contract implies:
//!   - immutable mesh, texture, animation and audio resources are keyed per class (`class.entity_path`) and shared
//!     by every instance;
//!   - per-instance state (pose clock, instance slot) is keyed by [`ActorKey`];
//!   - instance state is created on [`ActorDelta::spawned`] and dropped on [`ActorDelta::despawned`].
//!   - A server id reused after a removal, or a second `0xAC` for a live id, has a new `spawn`, so it is a new
//!     instance. An act change despawns every instance.
//! - [`ViewUnit`] borrows the sync's inputs for one frame. [`TargetView`] is owned, for the presentation snapshot.
//!
//! # Projection
//!
//! `d2r_ui::monster_target::subtile_to_classic` maps ground coordinates to classic pixels
//! as `(16 * (x - y), 8 * (x + y))`. One subtile spans two HD units. The orthographic camera
//! has yaw -135 degrees and pitch 30 degrees. Projecting one subtile onto the screen-right axis
//! gives [`HD_PER_CLASSIC_PIXEL`], checked against `camera` in the tests.
//!
//! At zoom 1, mode 1 spans 800 by 600 classic pixels. For an output of height `h`, one classic
//! pixel spans `h / 600` output pixels. The focus is eight classic pixels above the center.
//! Panel state 1 shifts the scene left by `h / 3` (360 pixels at 1920 by 1080), state 2 right.
//!
//! # Eligibility and title
//!
//! Selection follows `monster_target`. Living units require monstats2 `isSel` and settled corpses
//! require `corpseSel`. Dying units and classes without a selection row are ineligible.
//!
//! - The name comes from `MonsterInstance::title`. Plain units and minions show their localized
//!   class name, superuniques use their superuniques.txt `Name`, champions show `<title> <class>`
//!   and uniques use a fixed or seed-generated name. Debug labels are never displayed here.
//! - descriptor: `TargetView::descriptor` / [`target_descriptor`], the line under the name ("[Demon|Undead]
//!   <modifier words>", or "[Demon |Undead ]Minion"), built once per spawn with the title; the presentation model
//!   draws it as the title widget's `Unique` line;
//! - no title, so [`target_view`] is `None` and nothing is shown, when the title is not known: an unresolved class
//!   name, a superunique id without a row or without a localized name, a name the installed tables cannot build
//!   (missing table or string, other languages' grammar markup), or a unique section that did not decode
//!   (components without tables, truncated, malformed);
//! - life: `Life128 / 128`, 0 for a corpse;
//! - rank: the `0xAC` flags (`MonsterRank`, precedence HYPOTHESIS in monsters.rs), one to one onto the shared
//!   `Rank`, which only colours the name;
//! - corpse: the same instance title, which the shared `TargetStrings::title` wraps in `MonsterCorpseNameFormat`.
//!   That a champion or superunique corpse keeps its rank colour is HYPOTHESIS;
//! - identity: only the exact [`ActorKey`] (id and spawn) of a live instance has a title. A reused server id is a
//!   new spawn, so an old key never shows the new unit's title, nor the reverse.
//!
//! # UNRESOLVED, kept explicit
//!
//! - **Facing.** Directions have 64 steps starting on the +x+y subtile diagonal.
//!   - `0x69` carries a direction for DEATH and DEAD ([`ActorInput::direction`]).
//!   - `0x68`, `0x6A`, `0x6C` and `0x6B` can carry a target (`MonsterPacket::aim`). GET_HIT
//!     has no target. [`ActorInput::aim_direction`] uses `path_direction` with the positions
//!     sampled when the action arrives. Immediate turning is an assumption. Whether turning
//!     continues as the target moves and at what rate remains unresolved.
//!   - A walk supplies [`ActorInput::destination`] for `world_feed::host_commands`.
//!   - `0xAC` has no heading, and the mode byte of `0x6A` is zero for targeted modes. Without
//!     a direction, target or destination, the initial heading remains unknown here.
//!   - [`ActorSync::set_player`] resolves the local player. Targeted actions and unit casts can also
//!     sample a live remote player at receipt. Later assignments never change a sampled direction.
//! - **Mode restart.** Hireling actions restart on entry, even after an interruption between syncs.
//!   Ordinary repeats keep the clock across retargets and casts. Each sequence starts afresh.
//!   Other monsters restart on a change of mode or a new cast.
//! - **Mode start time.** The clock uses the first sync that sees the mode. Two mode changes
//!   between syncs show only the last.
//! - **Side panels.** If the panel state is unknown, [`ViewPan::Unresolved`] prevents projection.
//! - **Zoom.** The view scales classic pixels by the supplied zoom. Exact parity is unverified.
//! - **Terrain height.** There is none on the client. **Mode 0** (640 x 480) is not implemented.
//! - **Position between updates.** clientwire HOOK: [`ActorInput::path`] is the drawn travel of a walking or
//!   running unit (`monster_motion`); the host draws along it. `subtile` stays the last server point.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use d2r_game::units::HD_UNITS_PER_SUBTILE;
use d2r_ui::draw::Rect;
use d2r_ui::monster_target::{iso_depth, pick, subtile_to_classic, PickCandidate, SelectionFlags};
use d2_gs::d2gs::Position;
use d2_gs::monsters::{mode, path_direction, Aim, MonsterPacket, ServerUnitId, UNIT_MONSTER};

/// Unit type 0, a player (the classic unit type numbering `d2_gs::monsters` uses for `UNIT_MONSTER` = 1).
const UNIT_PLAYER: u8 = 0;

use crate::monsters::{ModelParts, MonsterClassView, MonsterInstance, MonsterRank, MonsterRegistry, MonsterTitle, MonsterUnit};
use crate::presentation::{TargetRank, TargetView};

// ---------------------------------------------------------------------------------------------------------------
// Actor input contract
// ---------------------------------------------------------------------------------------------------------------

/// Identity of one drawn instance: the server unit id plus the registry's spawn counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActorKey {
    pub id: ServerUnitId,
    pub spawn: u32,
}

/// Presentation sampled when this Act II hireling cast Jab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HirelingJab {
    pub owner: u32,
    pub revision: u64,
    pub target: ActorKey,
    pub target_position: Position,
    pub root: [f32; 2],
}

impl HirelingJab {
    pub fn direction(self) -> Option<u8> {
        let [x, y] = self.root;
        path_direction(Position { x: x.floor() as u16, y: y.floor() as u16 }, self.target_position)
    }
}

/// What the client knows about one live monster that a renderer needs: nothing derived, nothing guessed.
#[derive(Clone, Debug, PartialEq)]
pub struct ActorInput {
    pub key: ActorKey,
    /// Shared installed resolution of the class: entity path, HD token, localized name. One `Arc` per class.
    pub class: Arc<MonsterClassView>,
    /// Last current server position, subtiles.
    pub subtile: [f32; 2],
    /// Path destination of the last `0x67` walk, subtiles.
    pub destination: Option<[f32; 2]>,
    /// The last classic path direction the server sent for this spawn (0..64, `MonsterPacket::direction`: only a
    /// DEATH / DEAD `0x69`). None = no direction was sent: unknown, never a default (module notes "Facing").
    pub direction: Option<u8>,
    /// Classic path direction (0..64) from the unit's position toward the target of its current mode
    /// (`MonsterUnit::aim`, `d2_gs::monsters::path_direction`), resolved when this input was built, that
    /// is at the mode packet. None when:
    /// - the current mode has no target;
    /// - the client does not know where the target is: another player, an object, or a monster not in the
    ///   registry;
    /// - the target is on the unit's own subtile.
    ///
    /// See the module notes, "Facing".
    pub aim_direction: Option<u8>,
    /// monmode row (`d2_gs::monsters::mode`).
    pub mode: u8,
    pub corpse_presentation: crate::monsters::CorpsePresentation,
    /// Server-confirmed body colour shift (108 freeze/cold/holywindcold, 104 poison, 73 revive).
    pub color_shift: Option<u32>,
    /// Server-confirmed `freeze` (state 1).
    pub frozen: bool,
    /// Server-confirmed `shatter` (state 107).
    pub shattered: bool,
    /// Server-confirmed monster visual state flags (freeze/cold/poison).
    pub state_flags: Option<u8>,
    /// The ridden mount (unit id, spawn) while the `attached` state is on.
    pub mount: Option<(u32, u32)>,
    pub rode: bool,
    /// Server-confirmed `fade` (state 159) makes the hireling or monster translucent.
    pub faded: bool,
    /// Host time (ms, caller clock) of the sync that first saw this mode on this instance (see module notes).
    pub mode_started_ms: u64,
    /// Hireling action entry, independent of the sync clock and skill receipt.
    pub(crate) hireling_action_revision: Option<u64>,
    /// Last action byte of a mode packet.
    pub action: Option<u8>,
    /// `Life128 / 128`, 0..=1.
    pub life: f32,
    /// `MonsterUnit::hit_class`, the last hit class the server sent.
    pub hit_class: Option<u8>,
    /// `MonsterUnit::hit_refresh`: the registry revision of the last `0x0C` refresh.
    pub hit_refresh: Option<u64>,
    /// The `0xAC` unique section as the registry resolved it (rank, superunique row). Fixed for a spawn: a later
    /// `0xAC` for the id is a new spawn. Cheap to copy (the superunique row is an `Arc`).
    pub instance: MonsterInstance,
    /// The `0xAC` component choice as HD part variants (`ModelParts`; fixed for a spawn, shared `Arc`).
    pub parts: ModelParts,
    /// Registry revision of the unit's last change.
    pub changed_at: u64,
    /// The drawn travel while the unit walks or runs (`monster_motion`); None: it stands at
    /// `subtile`.
    pub path: Option<crate::monster_motion::MonsterPath>,
    /// The confirmed Act II Jab of this spawn, held at its root and facing its sampled target.
    pub(crate) hireling_jab: Option<HirelingJab>,
    /// Where the unit stands when it has no path: the start point of its last update
    /// (`monster_motion::start_point`). A tolerated update keeps the existing drawn point.
    pub stand: [f32; 2],
    /// `MonsterUnit::point` revision this input saw (a new one is an update that carried a point).
    pub(crate) point_rev: u64,
    /// `MonsterUnit::place_rev` revision this input saw.
    pub(crate) place_rev: u64,
    /// `MonsterUnit::cast`, the used skill and cast revision of the current mode.
    pub cast: Option<(u16, u64)>,
    /// Native hireling effective attack/cast animation rates (`None` in classic 1.14d and for non-hirelings).
    pub hireling_anim_rates: Option<crate::monsters::HirelingAnimRates>,
    /// True once this spawn has received native hireling speeds.
    pub had_hireling_anim_rates: bool,
}

impl ActorInput {
    /// Settled corpse (DEAD).
    pub fn corpse(&self) -> bool {
        self.mode == mode::DEAD
    }
    /// Dying (DEATH).
    pub fn dying(&self) -> bool {
        self.mode == mode::DEATH
    }
    /// The hover title, as `MonsterUnit::title`.
    pub fn title(&self) -> MonsterTitle<'_> {
        self.instance.title(&self.class)
    }
    /// The descriptor line, as `MonsterUnit::descriptor`.
    pub fn descriptor(&self) -> Option<&str> {
        self.instance.descriptor()
    }
    /// The HUD subtitle line under the health bar (`MonsterUnit::subtitle`).
    pub fn subtitle(&self) -> Option<&str> {
        self.instance.subtitle(&self.class)
    }
    /// Rank from the `0xAC` flags (promoting plain Act Bosses / Ubers / Clones to gold);
    /// `None` while the unique section is undecoded.
    pub fn rank(&self) -> Option<MonsterRank> {
        self.instance.rank_for(&self.class)
    }
    /// Elemental status tint of the monster health bar fill (Poison takes priority over Cold/Freeze).
    pub fn health_tint(&self) -> d2r_ui::monster_target::HealthTint {
        use d2r_ui::monster_target::HealthTint;
        if self.corpse() {
            return HealthTint::Normal;
        }
        if self.state_flags.is_some_and(|f| f & 0x04 != 0) || self.color_shift == Some(104) {
            HealthTint::Poisoned
        } else if self.frozen || self.state_flags.is_some_and(|f| f & 0x03 != 0) || self.color_shift == Some(108) {
            HealthTint::Chilled
        } else {
            HealthTint::Normal
        }
    }

    /// The drawn point at `now_ms` (lane clock): the held root during Jab, along the path, else
    /// the server point.
    pub fn drawn(&self, now_ms: u64) -> [f32; 2] {
        if let Some(jab) = self.hireling_jab {
            return jab.root;
        }
        self.path.map_or(self.stand, |p| p.at(now_ms))
    }

    fn from_unit(
        u: &MonsterUnit,
        mode_started_ms: u64,
        hireling_action_revision: Option<u64>,
        aim_direction: Option<u8>,
        (path, stand): (Option<crate::monster_motion::MonsterPath>, [f32; 2]),
    ) -> Self {
        let at = |p: Position| [f32::from(p.x), f32::from(p.y)];
        Self {
            key: ActorKey { id: u.id, spawn: u.spawn },
            class: u.class.clone(),
            subtile: at(u.position),
            destination: u.destination.map(at),
            direction: u.direction,
            aim_direction,
            mode: u.mode,
            corpse_presentation: u.corpse_presentation,
            color_shift: u.color_shift,
            frozen: u.frozen,
            shattered: u.shattered,
            state_flags: u.state_flags,
            mount: u.mount.map(|(id, spawn)| (id.0, spawn)),
            rode: u.rode,
            faded: u.faded,
            mode_started_ms,
            hireling_action_revision,
            action: u.action,
            life: d2r_ui::monster_target::wire_life_fraction(u.life.0, u.alive()),
            hit_class: u.hit_class,
            hit_refresh: u.hit_refresh,
            instance: u.instance.clone(),
            parts: u.parts.clone(),
            changed_at: u.changed_at,
            path,
            hireling_jab: None,
            stand: stand,
            point_rev: u.point.0,
            place_rev: u.place_rev,
            cast: u.cast,
            hireling_anim_rates: u.hireling_anim_rates,
            had_hireling_anim_rates: u.had_hireling_anim_rates,
        }
    }
}

/// Instance changes of one sync, each in key order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActorDelta {
    /// New instances: create renderer state.
    pub spawned: Vec<ActorKey>,
    /// Gone instances (removed, replaced by a new spawn, or act change): drop renderer state.
    pub despawned: Vec<ActorKey>,
    /// Live instances whose input changed (position, mode, life, action).
    pub changed: Vec<ActorKey>,
}

impl ActorDelta {
    pub fn is_empty(&self) -> bool {
        self.spawned.is_empty() && self.despawned.is_empty() && self.changed.is_empty()
    }
}

/// A validated Jab overrides the drawn action without changing the registry's mode.
/// Remember the first mode receipt after it, even when both arrive between syncs.
#[derive(Clone, Debug)]
struct JabInterruption {
    action_revision: u64,
    awaiting_mode: bool,
}

/// The actor inputs of the live registry units, kept in step by [`ActorSync::sync`].
#[derive(Clone, Debug, Default)]
pub struct ActorSync {
    revision: Option<u64>,
    hireling_jabs: BTreeMap<ActorKey, HirelingJab>,
    jab_interruptions: HashMap<ActorKey, JabInterruption>,
    actors: BTreeMap<ActorKey, ActorInput>,
    /// The local player's server id and position ([`ActorSync::set_player`]), for targets of unit type 0.
    player: Option<(u32, Position)>,
    /// Heading sampled when the mode packet was applied, keyed by server id and guarded by the spawn generation.
    /// A recorded None means the target was unknown when the packet arrived.
    observed_aim: HashMap<ServerUnitId, (u32, Option<u8>)>,
    /// Drawn-versus-server samples (`monster_motion::Drift`).
    pub drift: crate::monster_motion::Drift,
    /// Plan collision grid used to route `0x67` walks and guard against wall-stuck interpolation.
    planner: Option<d2r_game::click_path::WalkPlanner>,
    /// Set when a fresh collision grid replaces `planner`, so live actors whose drawn position
    /// wandered into a wall before the grid loaded snap to their confirmed walkable coordinate.
    planner_changed: bool,
}

impl ActorSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// The local player's last confirmed placement. The ordinary producer updates it from server events
    /// before observing the aim of later mode packets.
    pub fn set_player(&mut self, id: Option<u32>, position: Option<Position>) {
        self.player = id.zip(position);
    }

    /// realm-live 1211: the plan collision (server objects stamped) later `0x67` walks are routed on; None keeps every
    /// walk straight.
    pub fn set_planner(&mut self, planner: Option<d2r_game::click_path::WalkPlanner>) {
        let same = match (&self.planner, &planner) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.planner_changed = planner.is_some();
            self.planner = planner;
        }
    }

    /// realm-live 1211: whether a routed walk has reached a corner by `now_ms` (its next segment is due).
    pub fn corner_due(&self, now_ms: u64) -> bool {
        self.actors.values().filter_map(|a| a.path).any(|p| p.advance(now_ms).is_some())
    }

    /// realm-live 1211: the routed walks that reached a corner go on with their next segment; each is a changed actor.
    fn corners(&mut self, now_ms: u64, delta: &mut ActorDelta) {
        let mut moved = false;
        for (key, a) in self.actors.iter_mut() {
            if let Some(next) = a.path.and_then(|p| p.advance(now_ms)) {
                a.path = Some(next);
                if !delta.changed.contains(key) {
                    delta.changed.push(*key);
                }
                moved = true;
            }
        }
        if moved {
            delta.changed.sort();
        }
    }

    pub(crate) fn reset_observations(&mut self) {
        self.player = None;
        self.observed_aim.clear();
        self.jab_interruptions.clear();
    }

    pub(crate) fn observe_jab_start(&mut self, caster: &MonsterUnit) {
        if let Some(action_revision) = caster.hireling_action_revision() {
            let key = ActorKey { id: caster.id, spawn: caster.spawn };
            self.jab_interruptions.entry(key)
                .and_modify(|jab| jab.awaiting_mode = true)
                .or_insert(JabInterruption { action_revision, awaiting_mode: true });
        }
    }

    /// Called after the registry applies the packet, so both the source position carried by a mode packet
    /// and the last confirmed target position are sampled before later events can move either unit.
    pub(crate) fn observe_monster(&mut self, packet: &MonsterPacket, registry: &MonsterRegistry,
        remote: impl FnOnce(u32) -> Option<Position>) {
        if !packet.is_monster() || matches!(packet, MonsterPacket::UnitLife { .. }) {
            return;
        }
        let id = packet.unit_id();
        if !self.jab_interruptions.is_empty() && let Some(unit) = registry.get(id) {
            let key = ActorKey { id, spawn: unit.spawn };
            if let Some(interruption) = self.jab_interruptions.get_mut(&key)
                && interruption.awaiting_mode && !packet.modes().is_empty()
            {
                interruption.action_revision = unit.changed_at;
                interruption.awaiting_mode = false;
            }
        }
        if packet.aim().is_some() && let Some(unit) = registry.get(id) {
            let remote = |id| match packet {
                MonsterPacket::TargetAction { .. } | MonsterPacket::TargetActionAt { .. } => remote(id),
                _ => None,
            };
            let heading = self.event_direction(unit, registry, remote);
            self.observed_aim.insert(id, (unit.spawn, heading));
        } else {
            self.observed_aim.remove(&id);
        }
    }

    /// Sample aim direction for a monster skill cast (`0x4C` / `0x4D`).
    pub(crate) fn observe_cast_aim(&mut self, packet: &d2_gs::skill_casts::CastPacket, registry: &MonsterRegistry,
        remote: impl FnOnce(u32) -> Option<Position>) {
        use d2_gs::skill_casts::CastPacket;
        let (id, queued, skill) = match *packet {
            CastPacket::OnUnit { unit_type: UNIT_MONSTER, unit_id, queued, skill, .. } => (ServerUnitId(unit_id), queued, u32::from(skill)),
            CastPacket::AtPoint { unit_type: UNIT_MONSTER, unit_id, queued, skill, .. } => (ServerUnitId(unit_id), queued, skill),
            _ => return,
        };
        if let Some(unit) = registry.get(id) && unit.aim.is_some() && !unit.ignores_hireling_cast(queued, skill) {
            // A zero-point cast retains the old registry aim. Only a fresh unit target
            // can identify the current occupant of a reused player ID.
            let remote = |id| match packet {
                CastPacket::OnUnit { target_type: UNIT_PLAYER, target_id, .. }
                    if *target_id == id && unit.alive() => remote(id),
                _ => None,
            };
            let heading = self.event_direction(unit, registry, remote);
            self.observed_aim.insert(id, (unit.spawn, heading));
        }
    }

    fn event_direction(&self, unit: &MonsterUnit, registry: &MonsterRegistry,
        remote: impl FnOnce(u32) -> Option<Position>) -> Option<u8> {
        let target = self.target_point(unit, registry).or_else(|| match unit.aim? {
            Aim::Unit(t) if t.unit_type == UNIT_PLAYER => remote(t.id.0),
            _ => None,
        })?;
        path_direction(unit.position, target)
    }

    fn aim_direction(&self, u: &MonsterUnit, registry: &MonsterRegistry) -> Option<u8> {
        u.aim?;
        match self.observed_aim.get(&u.id) {
            Some(&(spawn, heading)) if spawn == u.spawn => heading,
            _ => self.direction_to_target(u, registry),
        }
    }

    /// The classic direction from `u` toward the target of its current mode, when the client knows where that is: a
    /// point, a registry monster's last current position, or the local player's position.
    fn direction_to_target(&self, u: &MonsterUnit, registry: &MonsterRegistry) -> Option<u8> {
        path_direction(u.position, self.target_point(u, registry)?)
    }

    /// Where the target of `u`'s current mode is, when the client knows it (module notes "Facing").
    fn target_point(&self, u: &MonsterUnit, registry: &MonsterRegistry) -> Option<Position> {
        Some(match u.aim? {
            Aim::Point(p) => p,
            Aim::Unit(t) if t.unit_type == UNIT_MONSTER => registry.get(t.id)?.position,
            Aim::Unit(t) if t.unit_type == UNIT_PLAYER => self.player.filter(|(id, _)| *id == t.id.0)?.1,
            Aim::Unit(_) => return None,
        })
    }

    /// The drawn path of `u` after this update (`monster_motion::next`) and its start point
    /// (move, `monster_motion::start_point`); `prev`: its input before (None: a new spawn). Samples the drift
    /// when a travelling unit gets a new server point.
    fn path_of(&self, drift: &mut crate::monster_motion::Drift, u: &MonsterUnit, prev: Option<&ActorInput>, registry: &MonsterRegistry, now_ms: u64) -> (Option<crate::monster_motion::MonsterPath>, [f32; 2]) {
        use crate::monster_motion as motion;
        let at = |p: Position| [f32::from(p.x), f32::from(p.y)];
        let server = at(u.position);
        // An update that carried a current point (its rule decides whether the drawn point is kept).
        // An explicit `0x15` reassign placement (`place_rev`) always
        // wins over a same-batch `0x68` (Tolerate, 15-subtile threshold) or `0x69` (Keep) packet.
        let warped = merc_teleport_place_on()
            && prev.is_some_and(|p| p.place_rev != u.place_rev);
        let point = if warped {
            Some(crate::monsters::PointRule::Place)
        } else {
            prev.filter(|p| p.point_rev != u.point.0).map(|_| u.point.1)
        };
        if let Some(path) = prev.and_then(|p| p.path).filter(|_| point.is_some()) {
            drift.sample(&path, server, now_ms, u.id.0);
        }
        let mut from = motion::start_point(prev.map(|p| p.drawn(now_ms)), server, point, prev.map_or(u.mode, |p| p.mode));
        if u.position != (Position { x: 0, y: 0 })
            && let Some(planner) = self.planner.as_ref()
            && motion::blocked_drawn_with_walkable_server(planner, from, server, u.class.size_x)
        {
            from = server;
        }
        // A 0x68 chase aims at where its target is drawn now and ends within range (`monster_motion` "Chase").
        let chase = match (u.destination, u.aim, u.steps) {
            (None, Some(Aim::Unit(t)), Some(steps)) if motion::chase_on() => self.chase_size(t, registry).zip(u.class.size_x).map(|sizes| motion::Chase {
                target: (t.unit_type, t.id.0),
                step_num: motion::step_num(steps),
                sizes,
                aimed: server,
            }),
            _ => None,
        };
        let target = match u.destination {
            Some(d) => Some(at(d)),
            None => match chase {
                Some(c) => self.chase_point(c.target, registry, now_ms),
                None => self.target_point(u, registry).map(at),
            },
        };
        let speed = u.class.velocity.zip(u.velocity_percent).map(|(v, pct)| motion::subtiles_per_second(v, pct));
        let step = motion::Step { from, mode: u.mode, target, speed, chase };
        let mut path = motion::next(step, now_ms);
        // realm-live 1211: a `0x67` walk goes around what its straight line would cross (module note in
        // `monster_motion`, "Route around obstacles").
        if let (Some(p), Some(planner), Some(_)) = (path.as_mut(), self.planner.as_ref(), u.destination)
            && p.chase.is_none()
            && motion::route_on()
            && let Some((first, corners)) = motion::route(planner, p.from, p.to, u.class.size_x)
        {
            static LINES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if LINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 80 {
                eprintln!(
                    "monster route unit {} {}: 0x67 walk {:?} -> {:?} blocked straight, routed via {:?} then {:?}",
                    u.id.0,
                    u.class.label,
                    p.from,
                    p.to,
                    first,
                    corners.as_slice()
                );
            }
            p.to = first;
            p.corners = corners;
        }
        (path, from)
    }

    /// Where a chase target is drawn now: a monster on its drawn path (else its registry
    /// point), the local player at its last confirmed placement.
    fn chase_point(&self, target: (u8, u32), registry: &MonsterRegistry, now_ms: u64) -> Option<[f32; 2]> {
        let (unit_type, id) = target;
        if unit_type == UNIT_MONSTER {
            if let Some(a) = self.actors.values().find(|a| a.key.id.0 == id) {
                return Some(a.drawn(now_ms));
            }
            return registry.get(ServerUnitId(id)).map(|m| [f32::from(m.position.x), f32::from(m.position.y)]);
        }
        if unit_type == UNIT_PLAYER {
            return self.player.filter(|(pid, _)| *pid == id).map(|(_, p)| [f32::from(p.x), f32::from(p.y)]);
        }
        None
    }

    /// Chase target size from monstats2 `SizeX` for monsters, or 2 for a player.
    fn chase_size(&self, target: d2_gs::monsters::UnitRef, registry: &MonsterRegistry) -> Option<i32> {
        match target.unit_type {
            UNIT_MONSTER => registry.get(target.id)?.class.size_x,
            UNIT_PLAYER => Some(2),
            _ => None,
        }
    }

    /// The chases whose target moved more than the re-path distance get a new drawn path from
    /// their drawn point (`monster_motion::reaim`); each is a changed actor.
    fn reaim(&mut self, registry: &MonsterRegistry, now_ms: u64, delta: &mut ActorDelta) {
        let again: Vec<_> = self
            .actors
            .iter()
            .filter_map(|(key, a)| {
                let path = a.path?;
                let target = self.chase_point(path.chase?.target, registry, now_ms)?;
                Some((*key, crate::monster_motion::reaim(&path, target, now_ms)?))
            })
            .collect();
        for (key, path) in again {
            if let Some(a) = self.actors.get_mut(&key) {
                a.path = Some(path);
            }
            if !delta.changed.contains(&key) {
                delta.changed.push(key);
            }
        }
        delta.changed.sort();
    }

    /// Brings the inputs up to the registry. `now_ms` is the caller's host clock. Nothing is rebuilt when the
    /// registry revision has not moved.
    pub fn sync(&mut self, registry: &MonsterRegistry, now_ms: u64) -> ActorDelta {
        self.sync_with_jabs(registry, now_ms, &BTreeMap::new())
    }

    /// Snap any live actor whose drawn coordinate lies inside a blocked wall cell onto its confirmed
    /// walkable server coordinate once a fresh collision grid arrives (e.g. after Harrogath loads).
    fn recover_wall_stuck_actors(&mut self, now_ms: u64, delta: &mut ActorDelta) {
        let Some(planner) = self.planner.as_ref() else { return };
        let mut recovered = false;
        for (key, actor) in self.actors.iter_mut() {
            if actor.hireling_jab.is_some() || actor.subtile == [0., 0.] {
                continue;
            }
            let drawn = actor.drawn(now_ms);
            if crate::monster_motion::blocked_drawn_with_walkable_server(planner, drawn, actor.subtile, actor.class.size_x) {
                actor.stand = actor.subtile;
                if let Some(path) = actor.path.as_mut() {
                    path.from = actor.subtile;
                    path.since_ms = now_ms;
                    path.corners = crate::monster_motion::Corners::NONE;
                }
                if !delta.changed.contains(key) {
                    delta.changed.push(*key);
                }
                recovered = true;
            }
        }
        if recovered {
            delta.changed.sort();
        }
    }

    /// A cast can change just its caster's input without changing the registry revision.
    pub(crate) fn sync_with_jabs(&mut self, registry: &MonsterRegistry, now_ms: u64, jabs: &BTreeMap<ActorKey, HirelingJab>) -> ActorDelta {
        let mut delta = ActorDelta::default();
        let jabs_changed = &self.hireling_jabs != jabs;
        let planner_changed = std::mem::take(&mut self.planner_changed);
        if self.revision == Some(registry.revision()) && !jabs_changed {
            if planner_changed {
                self.recover_wall_stuck_actors(now_ms, &mut delta);
            }
            self.reaim(registry, now_ms, &mut delta);
            self.corners(now_ms, &mut delta);
            return delta;
        }
        self.revision = Some(registry.revision());
        if jabs_changed {
            self.hireling_jabs.clone_from(jabs);
        }
        let mut drift = self.drift;
        let mut next = BTreeMap::new();
        for u in registry.units() {
            let key = ActorKey { id: u.id, spawn: u.spawn };
            let jab = jabs.get(&key).copied();
            let action_revision = u.hireling_action_revision().map(|revision| {
                self.jab_interruptions.get(&key).map_or(revision, |jab| revision.max(jab.action_revision))
            });
            let input = match self.actors.get(&key) {
                Some(prev) if prev.changed_at == u.changed_at && prev.hireling_jab == jab => prev.clone(),
                Some(prev) => {
                    delta.changed.push(key);
                    let same_entry = match action_revision {
                        Some(_) => prev.hireling_action_revision == action_revision,
                        None => u.cast.is_none() || prev.cast == u.cast,
                    };
                    let started = if prev.mode == u.mode && same_entry {
                        prev.mode_started_ms
                    } else {
                        now_ms
                    };
                    let warped = merc_teleport_place_on() && prev.place_rev != u.place_rev;
                    // The warp clears a stale
                    // Jab, the one already drawn before it. A Jab the server starts after the 0x15 in the same drain is a
                    // new revision (`HirelingJabFeed::observe` ends the old one at the 0x15) and plays from the placed
                    // root. `D2R_JAB_AFTER_WARP=0`: every Jab is dropped at a warp, as before.
                    let new_jab = jab.is_some() && jab != prev.hireling_jab
                        && std::env::var("D2R_JAB_AFTER_WARP").as_deref() != Ok("0");
                    let jab = if warped && !new_jab { None } else { jab };
                    let path = if jab.is_none() { self.path_of(&mut drift, u, Some(prev), registry, now_ms) } else { (None, prev.drawn(now_ms)) };
                    let mut out = ActorInput::from_unit(u, started, action_revision, self.aim_direction(u, registry), path);
                    out.hireling_jab = jab;
                    out
                }
                None => {
                    delta.spawned.push(key);
                    let path = if jab.is_none() { self.path_of(&mut drift, u, None, registry, now_ms) } else { (None, [f32::from(u.position.x), f32::from(u.position.y)]) };
                    let mut out = ActorInput::from_unit(u, now_ms, action_revision, self.aim_direction(u, registry), path);
                    out.hireling_jab = jab;
                    out
                }
            };
            next.insert(key, input);
        }
        delta.despawned = self.actors.keys().filter(|k| !next.contains_key(k)).copied().collect();
        self.jab_interruptions.retain(|key, _| next.contains_key(key));
        delta.spawned.sort();
        delta.changed.sort();
        self.actors = next;
        self.drift = drift;
        if planner_changed {
            self.recover_wall_stuck_actors(now_ms, &mut delta);
        }
        self.reaim(registry, now_ms, &mut delta);
        self.corners(now_ms, &mut delta);
        delta
    }

    /// Live inputs in key order.
    pub fn actors(&self) -> impl Iterator<Item = &ActorInput> {
        self.actors.values()
    }
    pub fn get(&self, key: ActorKey) -> Option<&ActorInput> {
        self.actors.get(&key)
    }
    pub fn len(&self) -> usize {
        self.actors.len()
    }
    pub fn is_empty(&self) -> bool {
        self.actors.is_empty()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Projection
// ---------------------------------------------------------------------------------------------------------------

/// Mode 1 uses a logical width of 800 and a height of 600 classic pixels.
pub const CLASSIC_WIDTH: f32 = 800.;
pub const CLASSIC_HEIGHT: f32 = 600.;
/// The focus sits eight classic pixels (0.7071 HD units) above the screen center.
pub const FOCUS_ABOVE_CENTRE_CLASSIC: f32 = 8.;
/// Screen rise per HD unit of height at a fixed 30 degree pitch.
pub const COS_PITCH: f32 = 0.866_025_4;
/// Depth shift per HD unit of height at a fixed 30 degree pitch (`sin 30 deg`).
const SIN_PITCH: f32 = 0.5;
/// View-depth change per vertical HD unit along the ground plane (`cot 30 deg = sqrt(3)`).
const COT_PITCH: f32 = 1.732_050_8;
/// Original mode-1 camera eye distance from focus in HD units (`d2r_render_core::map_viewer::ORIGINAL_MODE1_DISTANCE`).
const PERSPECTIVE_DISTANCE_HD: f32 = 885.108_5;
/// Original perspective vertical scale (`1 / tan(vfov/2) = 1 / 0.03`).
const PERSPECTIVE_P11: f32 = 33.333_336;
/// Original projection near plane in HD units.
const PERSPECTIVE_NEAR_HD: f32 = 10.;
/// A +x subtile step projects to 16 classic pixels horizontally. Its screen-right component
/// in HD units is `HD_UNITS_PER_SUBTILE` divided by the square root of two.
pub const HD_PER_CLASSIC_PIXEL: f32 = HD_UNITS_PER_SUBTILE * std::f32::consts::FRAC_1_SQRT_2 / 16.;

/// Side-panel pan of the camera (camera `PanelState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPan {
    /// No side panel: no pan.
    Closed,
    /// Camera panel state 1: the scene moves left by trunc(800 / 4) classic pixels.
    State1,
    /// Camera panel state 2: the scene moves right by the same amount.
    State2,
    /// A side panel is open, but which state it sets is UNRESOLVED: nothing projects.
    Unresolved,
}

impl ViewPan {
    /// Horizontal pan in classic pixels (`-200` for state 1, `+200` for state 2). `None` when unresolved.
    pub fn classic(self) -> Option<f32> {
        let q = (CLASSIC_WIDTH as i32 / 4) as f32; // Truncate the panel shift toward zero.
        Some(match self {
            ViewPan::Closed => 0.,
            ViewPan::State1 => -q,
            ViewPan::State2 => q,
            ViewPan::Unresolved => return None,
        })
    }

    /// Horizontal pan in output pixels for an output `h` rows high: -h / 3 for state 1 (camera
    /// `panel_shift_pixels`: -360 at 1920 x 1080). `None` when unresolved.
    pub fn pixels(self, h: f32) -> Option<f32> {
        Some(self.classic()? * h / CLASSIC_HEIGHT)
    }
}

/// The on-foot gameplay view of one frame at zoom 1: the player's subtile is the camera focus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameplayView {
    /// Focus: the player's subtile position (`ClientWorld::position`).
    pub focus: [f32; 2],
    /// Output size in pixels.
    pub size: [f32; 2],
    pub pan: ViewPan,
    /// Live camera zoom scale (`1.0`..=`2.25`) so portal/object projection stays pixel-accurate while zoomed.
    pub zoom: f32,
    /// Whether the retail `Perspective` option is active (reversed-infinite perspective instead of orthographic).
    pub perspective: bool,
}

impl GameplayView {
    /// The view for the player at `position`. `None` before the server places the player, or for an empty
    /// output.
    pub fn new(position: Option<Position>, size: [f32; 2], pan: ViewPan) -> Option<Self> {
        let p = position?;
        (size[0] > 0. && size[1] > 0.).then_some(Self {
            focus: [f32::from(p.x), f32::from(p.y)],
            size,
            pan,
            zoom: 1.0,
            perspective: false,
        })
    }

    pub fn with_zoom(mut self, zoom: f32) -> Self {
        self.zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        self
    }

    pub fn with_perspective(mut self, perspective: bool) -> Self {
        self.perspective = perspective;
        self
    }

    /// Output pixels per classic pixel.
    pub fn scale(&self) -> f32 {
        (self.size[1] / CLASSIC_HEIGHT) * self.zoom
    }

    /// Screen pixel (x right, y down) of the focus point.
    pub fn origin(&self) -> Option<[f32; 2]> {
        if self.perspective {
            return self.project(self.focus, 0.);
        }
        let pan = self.pan.pixels(self.size[1])?;
        Some([self.size[0] / 2. + pan, self.size[1] / 2. - FOCUS_ABOVE_CENTRE_CLASSIC * self.scale()])
    }

    /// Screen pixel of `subtile`, `up` HD units above the focus plane. Pass 0: the client has no terrain height.
    /// `None` while the side-panel pan is unresolved or behind the perspective near plane.
    pub fn project(&self, subtile: [f32; 2], up: f32) -> Option<[f32; 2]> {
        let c = subtile_to_classic([subtile[0] - self.focus[0], subtile[1] - self.focus[1]]);
        if self.perspective {
            let pan_classic = self.pan.classic()?;
            let dy_hd = c[1] * HD_PER_CLASSIC_PIXEL;
            let x_v = (c[0] + pan_classic / self.zoom) * HD_PER_CLASSIC_PIXEL;
            let y_v = FOCUS_ABOVE_CENTRE_CLASSIC * HD_PER_CLASSIC_PIXEL - dy_hd + COS_PITCH * up;
            let z_v = PERSPECTIVE_DISTANCE_HD - dy_hd * COT_PITCH - SIN_PITCH * up;
            if z_v <= PERSPECTIVE_NEAR_HD {
                return None;
            }
            let p11 = PERSPECTIVE_P11 * self.zoom;
            let p00 = p11 * (self.size[1] / self.size[0]);
            let x_ndc = x_v * p00 / z_v;
            let y_ndc = y_v * p11 / z_v;
            return Some([self.size[0] * 0.5 * (1. + x_ndc), self.size[1] * 0.5 * (1. - y_ndc)]);
        }
        let origin = self.origin()?;
        let rise = COS_PITCH * up / HD_PER_CLASSIC_PIXEL;
        let s = self.scale();
        Some([origin[0] + c[0] * s, origin[1] + (c[1] - rise) * s])
    }

    /// Inverse of [`Self::project`] on the focus ground plane (`up = 0`), supporting both orthographic and
    /// `Perspective` projections at any zoom and aspect ratio.
    pub fn unproject_ground(&self, pixel: [f32; 2]) -> Option<[f32; 2]> {
        let (cx, cy) = if self.perspective {
            let pan_classic = self.pan.classic()?;
            let x_ndc = 2. * pixel[0] / self.size[0] - 1.;
            let y_ndc = 1. - 2. * pixel[1] / self.size[1];
            let p11 = PERSPECTIVE_P11 * self.zoom;
            let p00 = p11 * (self.size[1] / self.size[0]);
            let denom = p11 - y_ndc * COT_PITCH;
            if denom.abs() < 1e-6 {
                return None;
            }
            let dy_hd = (p11 * FOCUS_ABOVE_CENTRE_CLASSIC * HD_PER_CLASSIC_PIXEL - y_ndc * PERSPECTIVE_DISTANCE_HD) / denom;
            let z_v = PERSPECTIVE_DISTANCE_HD - dy_hd * COT_PITCH;
            if z_v <= PERSPECTIVE_NEAR_HD {
                return None;
            }
            let x_v = x_ndc * z_v / p00;
            (x_v / HD_PER_CLASSIC_PIXEL - pan_classic / self.zoom, dy_hd / HD_PER_CLASSIC_PIXEL)
        } else {
            let origin = self.origin()?;
            let s = self.scale();
            ((pixel[0] - origin[0]) / s, (pixel[1] - origin[1]) / s)
        };
        // subtile_to_classic: [16 (x - y), 8 (x + y)]
        let (dx, dy) = ((cx / 16. + cy / 8.) / 2., (cy / 8. - cx / 16.) / 2.);
        Some([self.focus[0] + dx, self.focus[1] + dy])
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Frame snapshot, hover and title
// ---------------------------------------------------------------------------------------------------------------

/// One actor as the view sees it this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewUnit<'a> {
    pub actor: &'a ActorInput,
    /// Foot point on the player's ground plane, output pixels.
    pub foot: [f32; 2],
    /// Classic draw order (x + y): larger is in front.
    pub depth: f32,
    /// monstats2 eligibility in the current state. `None` when the class has no selection row (not offered).
    pub hoverable: Option<bool>,
}

/// The live actors projected with `view`, sorted back to front: the order a renderer draws, and the order
/// [`hover`] breaks depth ties by. Empty while the view's pan is unresolved.
pub fn snapshot<'a>(actors: &'a ActorSync, view: &GameplayView, selection: &HashMap<String, SelectionFlags>) -> Vec<ViewUnit<'a>> {
    let mut units: Vec<ViewUnit<'a>> = actors
        .actors()
        .filter(|a| !a.corpse_presentation.hidden)
        .filter_map(|a| {
            Some(ViewUnit {
                actor: a,
                foot: view.project(a.subtile, 0.)?,
                depth: iso_depth(a.subtile),
                hoverable: a.class.id.as_deref().and_then(|id| selection.get(id))
                    .map(|f| a.corpse_presentation.allows_selection() && f.hoverable(a.corpse())),
            })
        })
        .collect();
    units.sort_by(|a, b| a.depth.total_cmp(&b.depth).then(a.actor.key.cmp(&b.actor.key)));
    units
}

/// The actor under `cursor`. `drawn` returns the screen rectangle (output pixels) of the body the world renderer
/// drew for that exact instance this frame, or `None` when it drew none. There is no fallback box: without drawn
/// bounds nothing is picked.
pub fn hover(units: &[ViewUnit], cursor: [f32; 2], mut drawn: impl FnMut(ActorKey) -> Option<Rect>) -> Option<ActorKey> {
    pick(
        units.iter().filter(|u| !u.actor.dying()).filter_map(|u| {
            let selectable = u.hoverable?;
            Some(PickCandidate { key: u.actor.key, rect: drawn(u.actor.key)?, depth: u.depth, selectable })
        }),
        cursor,
    )
}

/// The presentation title for the hovered instance: its confirmed title, rank and descriptor line (module notes).
/// `None` without a live instance of that exact key, or when the title is not known (unresolved name, undecoded
/// unique section).
pub fn target_view(actors: &ActorSync, hovered: Option<ActorKey>) -> Option<TargetView> {
    let a = actors.get(hovered?)?;
    if !a.corpse_presentation.allows_selection() {
        return None;
    }
    let name = a.title().known()?.to_owned();
    let rank = target_rank(a.rank()?);
    let descriptor = a.subtitle().map(str::to_owned);
    let umods = a.instance.umods();
    // Only classic titles carry table estimates. Native resistance changes are observer-specific.
    let immunity_masks = if a.corpse() || crate::ruleset::d2r() {
        [0; 3]
    } else {
        std::array::from_fn(|diff| d2r_assets::monster_catalog::monster_immunities_mask(a.class.resists[diff], umods))
    };
    Some(TargetView {
        name,
        life: if a.corpse() { 0. } else { a.life },
        rank,
        corpse: a.corpse(),
        descriptor,
        immunity_masks,
    })
}

/// Keep the key and title of one live pick together. Match the title bar's eligibility and corpse
/// gate even when renderer highlighting is disabled. A published preview has no live key.
pub fn native_hover_target(
    pointer: &crate::world_pointer::PointerSnapshot,
    picks: Option<&crate::presentation::WorldPicks>,
    cursor: Option<[f32; 2]>,
    covered: &[Rect],
    allow_corpse: bool,
) -> Option<(ActorKey, TargetView)> {
    use crate::stash_pick::{pick_world, WorldPick};

    let (picks, cursor) = (picks?, cursor?);
    if covered.iter().any(|rect| rect.contains(cursor)) {
        return None;
    }
    let hide_corpses = !allow_corpse && crate::world_pointer::corpse_hover_gate_on();
    let monsters = picks.monsters.iter().filter_map(|candidate| {
        let unit = pointer.units.iter().find(|unit| unit.key == candidate.key)?;
        if hide_corpses && unit.corpse {
            return None;
        }
        Some(PickCandidate { selectable: unit.hoverable, ..*candidate })
    });
    let winner = pick_world(monsters, picks.objects.iter().copied(), cursor)?;
    let WorldPick::Monster(key) = winner else { return None };
    Some((key, crate::world_pointer::hover_title(pointer, Some(winner))?))
}

/// Remap `0xE3 MonsterStatus` wire immunity bits (`0..=5`: physical, magic, fire, lightning, cold, poison)
/// into the HUD immunity bitmask order (`0..=5`: fire, cold, lightning, poison, physical, magic).
/// Rejects reserved high bits (`0xC0`).
pub fn decode_wire_immunities(wire_bits: u8) -> Option<u8> {
    if wire_bits & !0x3f != 0 {
        return None;
    }
    let mut mask = 0u8;
    for (hud, bit) in [2, 4, 3, 5, 0, 1].into_iter().enumerate() {
        if wire_bits & (1 << bit) != 0 {
            mask |= 1 << hud;
        }
    }
    Some(mask)
}

/// A complete observer update is authoritative even for level zero or an empty mask.
/// Return (level, HUD mask) only for the current spawn. No difficulty, charm or zone adjustment.
pub fn native_hover_status(key: ActorKey, wire: &crate::wire::WireView, caps: u32) -> Option<(u8, u8)> {
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_MONSTER_STATUS, REQUIRED_CAPABILITIES};

    let required = REQUIRED_CAPABILITIES | CAP_MONSTER_STATUS;
    if caps & required != required || caps & !ALL_CAPABILITIES != 0 {
        return None;
    }
    let status = wire.native.monster_status.get(&key.id.0)?;
    if status.spawn != key.spawn {
        return None;
    }
    let mask = decode_wire_immunities(status.immunities)?;
    Some((status.level, mask))
}

/// Return the observer's native base+gear hireling speeds for the exact spawn when `CAP_HIRELING_SPEEDS` is active.
pub fn native_hireling_speeds(
    key: ActorKey,
    wire: &crate::wire::WireView,
    caps: u32,
) -> Option<crate::wire::native::HirelingSpeeds> {
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_HIRELING_SPEEDS, CAP_WIDE_STATS, REQUIRED_CAPABILITIES, STASH_CAPABILITIES};

    let base = caps & !CAP_WIDE_STATS;
    let valid_caps = base == STASH_CAPABILITIES
        || (base & REQUIRED_CAPABILITIES == REQUIRED_CAPABILITIES && base & !ALL_CAPABILITIES == 0);
    if !valid_caps || caps & CAP_HIRELING_SPEEDS == 0 {
        return None;
    }
    let speeds = *wire.native.hireling_speeds.get(&key.id.0)?;
    (speeds.spawn == key.spawn).then_some(speeds)
}

/// The descriptor line of the hovered instance (module notes): `None` without a live instance of that exact key,
/// without a known title (as [`target_view`]), or without a line. [`target_view`] carries the same text in
/// `TargetView::descriptor`.
pub fn target_descriptor(actors: &ActorSync, hovered: Option<ActorKey>) -> Option<String> {
    let a = actors.get(hovered?)?;
    a.title().known()?;
    a.descriptor().map(str::to_owned)
}

fn target_rank(rank: MonsterRank) -> TargetRank {
    match rank {
        MonsterRank::Normal => TargetRank::Normal,
        MonsterRank::Champion => TargetRank::Champion,
        MonsterRank::Unique => TargetRank::Unique,
        MonsterRank::SuperUnique => TargetRank::SuperUnique,
        MonsterRank::Minion => TargetRank::Minion,
    }
}

#[cfg(test)]
mod tests {
    //! Exercise packet decoding, the registry, actor inputs, projection, hover and titles together.
    //! The fixtures use synthetic class rows, names, unit IDs and positions. Fallen1 and foulcrow1
    //! have `isSel` and `corpseSel` set, and cow has `noSel` set. Superunique rows use the installed
    //! columns `Superunique`, `Name`, `Class` and `hcIdx`. Test rectangles stand in for drawn bounds.

    use super::*;
    use std::collections::HashSet;

    use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
    use d2_gs::monsters::{decode, Life128, MonsterPacket, OP_ACTION, OP_ASSIGN, OP_REMOVE_UNIT, OP_STOP, OP_UNIT_LIFE, UNIT_MONSTER};

    struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
    impl MonsterFiles for Fake {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.1.contains(rel)
        }
    }

    const MONSTATS: &str = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\n\
        fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\n\
        foulcrow1\t20\tfoulcrow1\tFoulCrow\tfoulcrow1\tBH\t1\n\
        cow\t21\tcow\tCow\tcow\tCW\t1\n\
        nameless\t22\tnameless\tNoSuchKey\tfallen1\tFA\t1\n";
    const MONSTATS2: &str = "Id\tisSel\talSel\tnoSel\tshiftSel\tcorpseSel\n\
        fallen1\t1\t0\t0\t0\t1\n\
        foulcrow1\t1\t0\t0\t0\t1\n\
        cow\t0\t0\t1\t0\t0\n";

    /// Id 0 resolves; id 1's Name key is in no string file; there is no id 2 or higher.
    const SUPERUNIQUES: &str = "Superunique\tName\tClass\thcIdx\n\
        Bishibosh\tBishibosh\tfallen1\t0\n\
        Ghost Boss\tNoSuchKey\tfallen1\t1\n";

    fn registry() -> MonsterRegistry {
        let strings = br#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"FoulCrow","enUS":"Foul Crow"},{"Key":"Cow","enUS":"Cow"},{"Key":"Bishibosh","enUS":"Bishibosh"},
            {"id":3221,"Key":"minion","enUS":"Minion"},{"id":3205,"Key":"uniquextrastrong","enUS":"Extra Strong"},{"id":3211,"Key":"monsteruniqueprop2","enUS":"Lightning Enchanted"}]"#;
        // Title strings by their installed classic id (d2r-assets `monster_catalog::titles`); test affix rows.
        let ui = br#"[{"id":1721,"Key":"Monster1Format","enUS":"%0 %1"},{"id":1722,"Key":"Monster2Format","enUS":"%0 %1 %2"},{"id":11072,"Key":"strChampionFormatXp","enUS":"%0 %1"}]"#;
        let affixes = br#"[{"Key":"GloomUM","enUS":"Gloom"},{"Key":"Gray","enUS":"Gray"},{"Key":"DireUM","enUS":"Dire"},{"Key":"touchUM","enUS":"Touch"},
            {"Key":"spellUM","enUS":"Spell"},{"Key":"feast","enUS":"Feast"},{"Key":"wound","enUS":"Wound"},{"Key":"the Hammer","enUS":"the Hammer"},
            {"Key":"the Axe","enUS":"the Axe"},{"Key":"the Sharp","enUS":"the Sharp"},{"id":3220,"Key":"Champion","enUS":"Champion"}]"#;
        let hd = br#"{"fallen1":"fallen1","foulcrow1":"foulcrow1","cow":"cow","nameless":"fallen1"}"#;
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, MONSTATS.as_bytes().to_vec());
        files.insert(cat::SUPERUNIQUES, SUPERUNIQUES.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        files.insert(cat::STRING_FILES[4], ui.to_vec());
        files.insert(cat::titles::TITLE_STRING_FILES[0], affixes.to_vec());
        files.insert(cat::titles::UNIQUE_PREFIX, b"Name\nGloomUM\nGray\nDireUM\n".to_vec());
        files.insert(cat::titles::UNIQUE_SUFFIX, b"Name\ntouchUM\nspellUM\nfeast\nwound\n".to_vec());
        files.insert(cat::titles::UNIQUE_APPELLATION, b"Name\nthe Hammer\nthe Axe\nthe Sharp\n".to_vec());
        let exists = ["fallen1", "foulcrow1", "cow"].map(|t| cat::entity_path(EntityFolder::Enemy, t)).into_iter().collect();
        MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))))
    }

    fn selection() -> HashMap<String, SelectionFlags> {
        d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2)
    }

    /// Decodes one wire packet (it must be complete and alone) and applies it.
    fn feed(r: &mut MonsterRegistry, bytes: &[u8]) {
        let (packet, len): (MonsterPacket, usize) = decode(bytes).unwrap().unwrap();
        assert_eq!(len, bytes.len());
        r.apply(&packet);
    }

    fn assign(id: u32, class: u16, x: u16, y: u16, life: u8, monmode: u8) -> Vec<u8> {
        let mut p = vec![OP_ASSIGN];
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&class.to_le_bytes());
        p.extend_from_slice(&x.to_le_bytes());
        p.extend_from_slice(&y.to_le_bytes());
        p.push(life);
        p.push(14);
        p.push(monmode); // 4 mode bits, then no components / unique data / owner / stats
        p
    }

    /// Unique section flags in wire order.
    #[derive(Clone, Copy, Default)]
    struct Flags {
        champion: bool,
        unique: bool,
        superunique: bool,
        minion: bool,
    }

    /// `0xAC` for a fallen1 (class 19) at (x, 5100), full life, with a unique section and nothing else. Bit order
    /// follows `d2_gs::monsters::decode_assign_bits`, LSB first. Mode 4, components 0,
    /// unique data 1, champion, unique, superunique, minion, ghostly 0, superunique id 16 (when set), umods 8 each
    /// then 8-bit 0, name seed 16, hireling 0, stored owner 0, stats 0.
    fn special(id: u32, x: u16, monmode: u8, f: Flags, superunique: Option<u16>, umods: &[u8], seed: u16) -> Vec<u8> {
        let mut bits = Vec::new();
        let mut put = |v: u32, n: u32| (0..n).for_each(|k| bits.push(v >> k & 1 != 0));
        put(u32::from(monmode), 4);
        put(0, 1);
        put(1, 1);
        for flag in [f.champion, f.unique, f.superunique, f.minion, false] {
            put(u32::from(flag), 1);
        }
        if let Some(su) = superunique {
            put(u32::from(su), 16);
        }
        for &m in umods {
            put(u32::from(m), 8);
        }
        put(0, 8);
        put(u32::from(seed), 16);
        put(0, 3);
        let mut stream = vec![0u8; bits.len().div_ceil(8)];
        for (i, _) in bits.iter().enumerate().filter(|(_, b)| **b) {
            stream[i / 8] |= 1 << (i % 8);
        }
        let mut p = assign(id, 19, x, 5100, 128, monmode);
        p.pop();
        p[12] = (13 + stream.len()) as u8;
        p.extend(stream);
        p
    }

    fn with_id(op: u8, id: u32, tail: &[u8]) -> Vec<u8> {
        let mut p = vec![op];
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(tail);
        p
    }

    fn unit_ref(op: u8, id: u32, tail: &[u8]) -> Vec<u8> {
        let mut p = vec![op, UNIT_MONSTER];
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(tail);
        p
    }

    /// Plain assignment for server id 0x11223344, class 19, (5000, 5100), life 128, NEUTRAL.
    const PLAIN: [u8; 14] = [0xAC, 0x44, 0x33, 0x22, 0x11, 0x13, 0x00, 0x88, 0x13, 0xEC, 0x13, 0x80, 0x0E, 0x01];
    const A: ServerUnitId = ServerUnitId(0x1122_3344);

    fn key(id: ServerUnitId, spawn: u32) -> ActorKey {
        ActorKey { id, spawn }
    }

    #[test]
    fn native_hover_status_tracks_the_current_observer_and_spawn() {
        use crate::wire::{native::MonsterStatus, WireView};
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_MONSTER_STATUS, REQUIRED_CAPABILITIES};

        let mut wire = WireView::default();
        let actor = key(A, 2);
        let caps = REQUIRED_CAPABILITIES | CAP_MONSTER_STATUS;
        assert_eq!(native_hover_status(actor, &wire, caps), None);
        let status = MonsterStatus { spawn: 2, level: 96, immunities: 0x14 };
        wire.native.monster_status.insert(A.0, status);
        for bad in [0, REQUIRED_CAPABILITIES, CAP_MONSTER_STATUS, caps | 0x8000] {
            assert_eq!(native_hover_status(actor, &wire, bad), None);
        }
        assert_eq!(native_hover_status(key(A, 1), &wire, caps), None);
        assert_eq!(native_hover_status(key(ServerUnitId(A.0 + 1), 2), &wire, caps), None);
        assert_eq!(native_hover_status(actor, &wire, caps), Some((96, 3)));
        // A newer status can remove fire alone, then all immunities, without a new assignment.
        for (immunities, level, mask) in [(0x10, 96, 2), (0, 0, 0), (0x3f, 255, 0x3f)] {
            wire.native.monster_status.insert(A.0, MonsterStatus { immunities, level, ..status });
            assert_eq!(native_hover_status(actor, &wire, ALL_CAPABILITIES), Some((level, mask)));
        }
        for immunities in 0u8..64 {
            let expected = [16u8, 32, 1, 4, 2, 8].into_iter().enumerate()
                .filter(|(bit, _)| immunities & (1 << *bit) != 0)
                .fold(0, |mask, (_, value)| mask | value);
            wire.native.monster_status.insert(A.0, MonsterStatus { immunities, ..status });
            assert_eq!(native_hover_status(actor, &wire, caps), Some((96, expected)));
        }
        wire.native.monster_status.insert(A.0, MonsterStatus { immunities: 0x40, ..status });
        assert_eq!(native_hover_status(actor, &wire, caps), None);
        wire.native.monster_status.clear();
        assert_eq!(native_hover_status(actor, &wire, caps), None);
    }

    #[test]
    fn plain_demon_undead_boss_gold_rank_health_tint_and_one_hp_clamping() {
        use d2r_ui::monster_target::HealthTint;

        const RICH_MONSTATS: &str = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tdemon\tlUndead\thUndead\tprimeevil\n\
            fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\t1\t\t\t\n\
            skeleton1\t20\tskeleton1\tSkeleton\tskeleton1\tSK\t1\t\t1\t\t\n\
            andariel\t156\tandariel\tAndariel\tandariel\tAN\t1\t1\t\t\t1\n\
            baalclone\t570\tbaalclone\tBaal\tbaalclone\t5B\t1\t1\t\t\t1\n\
            quillrat1\t21\tquillrat1\tQuillRat\tquillrat1\tSI\t1\t\t\t\t\n";
        let strings = br#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"Skeleton","enUS":"Skeleton"},
            {"Key":"Andariel","enUS":"Andariel"},{"Key":"Baal","enUS":"Baal"},{"Key":"QuillRat","enUS":"Quill Rat"},
            {"id":10077,"Key":"UndeadDescriptX","enUS":"Undead"},{"id":10078,"Key":"DemonID","enUS":"Demon"}]"#;
        let hd = br#"{"fallen1":"fallen1","skeleton1":"skeleton1","andariel":"andariel","baalclone":"baalclone","quillrat1":"quillrat1"}"#;
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, RICH_MONSTATS.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        let exists = ["fallen1", "skeleton1", "andariel", "baalclone", "quillrat1"]
            .map(|t| cat::entity_path(EntityFolder::Enemy, t))
            .into_iter()
            .collect();
        let mut r = MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))));

        // Plain Demon, Plain Undead, Plain Beast, Plain Act Bosses (Andariel & Baal Clone), plus 1-HP living unit (Life128(0)).
        feed(&mut r, &assign(101, 19, 5000, 5100, 0, mode::NEUTRAL));
        feed(&mut r, &assign(102, 20, 5001, 5100, 1, mode::NEUTRAL));
        feed(&mut r, &assign(103, 21, 5002, 5100, 128, mode::NEUTRAL));
        feed(&mut r, &assign(104, 156, 5003, 5100, 64, mode::NEUTRAL));
        feed(&mut r, &assign(105, 570, 5004, 5100, 128, mode::NEUTRAL));
        feed(&mut r, &assign(106, 19, 5005, 5100, 0, mode::DEAD));

        let mut s = ActorSync::new();
        s.sync(&r, 0);

        // Plain Demon at Life128(0) while alive never drops to 0.0 empty bar, and shows Demon subtitle.
        let fallen = target_view(&s, Some(key(ServerUnitId(101), 1))).unwrap();
        assert_eq!((fallen.name.as_str(), fallen.rank, fallen.descriptor.as_deref()), ("Fallen", TargetRank::Normal, Some("Demon")));
        assert_eq!(fallen.life, 1.0 / 128.0);

        // Plain Undead shows Undead subtitle.
        let skel = target_view(&s, Some(key(ServerUnitId(102), 1))).unwrap();
        assert_eq!((skel.name.as_str(), skel.rank, skel.descriptor.as_deref()), ("Skeleton", TargetRank::Normal, Some("Undead")));
        assert_eq!(skel.life, 1.0 / 128.0);

        // Plain Beast has no Demon/Undead subtitle.
        let rat = target_view(&s, Some(key(ServerUnitId(103), 1))).unwrap();
        assert_eq!((rat.name.as_str(), rat.rank, rat.descriptor.as_deref()), ("Quill Rat", TargetRank::Normal, None));

        // Act Bosses / Clones take gold rank (SuperUnique) and Demon subtitle even on plain 0xAC.
        let andy = target_view(&s, Some(key(ServerUnitId(104), 1))).unwrap();
        assert_eq!((andy.name.as_str(), andy.rank, andy.descriptor.as_deref(), andy.life), ("Andariel", TargetRank::SuperUnique, Some("Demon"), 0.5));
        let baal = target_view(&s, Some(key(ServerUnitId(105), 1))).unwrap();
        assert_eq!((baal.name.as_str(), baal.rank, baal.descriptor.as_deref()), ("Baal", TargetRank::SuperUnique, Some("Demon")));

        // Corpse keeps 0.0 empty bar.
        let dead = target_view(&s, Some(key(ServerUnitId(106), 1))).unwrap();
        assert!(dead.corpse && dead.life == 0.0);

        // Health bar fill tint responds to Poison (priority) and Cold/Freeze state flags, clearing on corpse.
        let mut actor = s.get(key(ServerUnitId(101), 1)).unwrap().clone();
        assert_eq!(actor.health_tint(), HealthTint::Normal);
        actor.state_flags = Some(0x02); // cold
        assert_eq!(actor.health_tint(), HealthTint::Chilled);
        actor.state_flags = Some(0x06); // cold + poison -> poison wins
        assert_eq!(actor.health_tint(), HealthTint::Poisoned);
        actor.state_flags = None;
        actor.color_shift = Some(108);
        assert_eq!(actor.health_tint(), HealthTint::Chilled);
        actor.mode = mode::DEAD;
        assert_eq!(actor.health_tint(), HealthTint::Normal, "corpse clears elemental fill tint");

        // Wire immunity decoder maps all 6 bits cleanly and rejects reserved high bits.
        assert_eq!(decode_wire_immunities(0), Some(0));
        assert_eq!(decode_wire_immunities(0b00_0100), Some(0b00_0001)); // wire fire -> HUD fire
        assert_eq!(decode_wire_immunities(0b01_0000), Some(0b00_0010)); // wire cold -> HUD cold
        assert_eq!(decode_wire_immunities(0b00_1000), Some(0b00_0100)); // wire light -> HUD light
        assert_eq!(decode_wire_immunities(0b10_0000), Some(0b00_1000)); // wire poison -> HUD poison
        assert_eq!(decode_wire_immunities(0b00_0001), Some(0b01_0000)); // wire phys -> HUD phys
        assert_eq!(decode_wire_immunities(0b00_0010), Some(0b10_0000)); // wire magic -> HUD magic
        assert_eq!(decode_wire_immunities(0b01_00_0000), None);
    }

    #[test]
    fn native_hover_target_pairs_the_title_with_the_live_winner() {
        use crate::presentation::WorldPicks;
        use crate::world_pointer::{frame_target_with_corpse, PointerSnapshot, PointerUnit};

        let live = key(A, 2);
        let corpse = key(ServerUnitId(A.0 + 1), 1);
        let unit = |key, corpse| PointerUnit {
            key, depth: 0., hoverable: true, corpse, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false,
            title: Some(TargetView {
                name: "Fallen".into(), rank: TargetRank::Normal, life: if corpse { 0. } else { 1. },
                corpse, descriptor: None, immunity_masks: [0; 3],
            }),
        };
        let mut pointer = PointerSnapshot { units: vec![unit(live, false), unit(corpse, true)], ..Default::default() };
        let rect = Rect::new(0., 0., 100., 100.);
        let candidate = |key, depth| PickCandidate { key, rect, depth, selectable: true };
        let picks = WorldPicks {
            monsters: vec![candidate(live, 1.), candidate(corpse, 2.), candidate(key(A, 1), 3.)],
            objects: vec![],
        };
        let cursor = Some([50., 50.]);
        for allow in [true, false] {
            let target = native_hover_target(&pointer, Some(&picks), cursor, &[], allow).unwrap();
            assert_eq!(target.0, if allow || !crate::world_pointer::corpse_hover_gate_on() { corpse } else { live });
            assert_eq!(Some(target.1), frame_target_with_corpse(Some(&pointer), Some(&picks), cursor, &[], None, allow));
        }
        assert!(native_hover_target(&pointer, Some(&picks), cursor, &[rect], true).is_none());
        assert!(native_hover_target(&pointer, Some(&picks), None, &[], true).is_none());
        assert!(native_hover_target(&pointer, None, cursor, &[], true).is_none());
        let mut object = picks.clone();
        object.objects.push(PickCandidate {
            key: crate::stash_pick::ObjectKey { guid: 17, generation: 1 }, rect, depth: 4., selectable: true,
        });
        assert!(native_hover_target(&pointer, Some(&object), cursor, &[], true).is_none());
        pointer.units[1].hoverable = false;
        assert_eq!(native_hover_target(&pointer, Some(&picks), cursor, &[], true).unwrap().0, live);
        pointer.units[0].title = None;
        assert!(native_hover_target(&pointer, Some(&picks), cursor, &[], true).is_none());
    }

    /// Position updates use the previous mode's threshold. A `0x6D` within
    /// 15 subtiles of a NEUTRAL unit keeps the drawn point, a `0x6C` 20 away moves it, a `0x69` never moves it, an
    /// attacking unit keeps 5 only, an `0xAB` keeps the drawn point, and the engine is fed the kept point.
    #[test]
    fn move_units_stand_where_the_classic_client_keeps_them() {
        use d2_gs::monsters::{OP_TARGET_ACTION_AT, OP_TARGET_ACTION};
        let xy = |x: u16, y: u16| [x.to_le_bytes(), y.to_le_bytes()].concat();
        let mut r = registry();
        let mut s = ActorSync::new();
        feed(&mut r, &PLAIN); // NEUTRAL at (5000, 5100)
        s.sync(&r, 0);
        let stand = |s: &ActorSync, ms| s.get(key(A, 1)).unwrap().drawn(ms);
        assert_eq!(stand(&s, 0), [5000., 5100.]);

        feed(&mut r, &with_id(OP_STOP, A.0, &[xy(5010, 5100), vec![128]].concat()));
        s.sync(&r, 40);
        assert_eq!(stand(&s, 40), [5000., 5100.], "10 off a NEUTRAL unit: kept");
        assert_eq!(s.get(key(A, 1)).unwrap().subtile, [5010., 5100.], "the server point stays known");

        // 0x6C ATTACK1 (targeted action 10) on player 1 at (5020, 5100): 20 off, moved.
        let attack = |x: u16| [vec![10, 0], 1u32.to_le_bytes().to_vec(), vec![0], xy(x, 5100)].concat();
        feed(&mut r, &with_id(OP_TARGET_ACTION_AT, A.0, &attack(5020)));
        s.sync(&r, 80);
        assert_eq!(stand(&s, 80), [5020., 5100.]);

        // 0x69 ATTACK1 at (5030, 5100) leaves the drawn position unchanged.
        feed(&mut r, &with_id(OP_ACTION, A.0, &[vec![11], xy(5030, 5100), vec![0, 0]].concat()));
        s.sync(&r, 120);
        assert_eq!(stand(&s, 120), [5020., 5100.]);

        // 0x6D from ATTACK1 (threshold 5): 4 off is kept, then 6 off is moved.
        feed(&mut r, &with_id(OP_STOP, A.0, &[xy(5024, 5100), vec![128]].concat()));
        s.sync(&r, 160);
        assert_eq!(stand(&s, 160), [5020., 5100.]);
        feed(&mut r, &with_id(OP_TARGET_ACTION_AT, A.0, &attack(5021)));
        s.sync(&r, 200);
        assert_eq!(stand(&s, 200), [5020., 5100.], "NEUTRAL before: 1 off, kept");
        feed(&mut r, &with_id(OP_STOP, A.0, &[xy(5026, 5100), vec![128]].concat()));
        s.sync(&r, 240);
        assert_eq!(stand(&s, 240), [5026., 5100.], "ATTACK1 before: 6 off, moved");

        // 0x6A and 0xAB carry no point: the unit stays.
        feed(&mut r, &with_id(OP_STOP, A.0, &[xy(5030, 5100), vec![128]].concat()));
        s.sync(&r, 280);
        assert_eq!(stand(&s, 280), [5026., 5100.]);
        feed(&mut r, &with_id(OP_TARGET_ACTION, A.0, &[vec![10, 0], 1u32.to_le_bytes().to_vec(), vec![0]].concat()));
        feed(&mut r, &unit_ref(OP_UNIT_LIFE, A.0, &[50]));
        s.sync(&r, 320);
        assert_eq!(stand(&s, 320), [5026., 5100.]);
        assert_eq!(s.get(key(A, 1)).unwrap().stand, [5026., 5100.]);
    }

    #[test]
    fn wire_to_actor_lifecycle() {
        let mut r = registry();
        let mut s = ActorSync::new();
        assert!(s.sync(&r, 0).is_empty() && s.is_empty());

        feed(&mut r, &PLAIN);
        feed(&mut r, &assign(7, 20, 5002, 5100, 0, mode::DEAD)); // Assign a settled corpse.
        feed(&mut r, &assign(8, 21, 4990, 5100, 128, mode::NEUTRAL));
        feed(&mut r, &assign(9, 19, 5004, 5100, 128, mode::NEUTRAL));
        let d = s.sync(&r, 10);
        assert_eq!(d.spawned, [key(ServerUnitId(7), 1), key(ServerUnitId(8), 1), key(ServerUnitId(9), 1), key(A, 1)]);
        assert!(d.despawned.is_empty() && d.changed.is_empty());
        let a = s.get(key(A, 1)).unwrap();
        assert_eq!((a.subtile, a.mode, a.mode_started_ms, a.life), ([5000., 5100.], mode::NEUTRAL, 10, 1.));
        assert_eq!(a.class.entity_path.as_deref(), Some("data/hd/character/enemy/fallen1.json"));
        assert!(Arc::ptr_eq(&a.class, &s.get(key(ServerUnitId(9), 1)).unwrap().class), "one class resolution shared");
        assert_eq!(a.parts, ModelParts::NotSent, "plain assignment leaves the component flag clear");
        assert!(s.get(key(ServerUnitId(7), 1)).unwrap().corpse());

        // Same registry revision: nothing rebuilt.
        assert!(s.sync(&r, 20).is_empty());

        // 0x69 ATTACK1 (untargeted action code 11) at (5001, 5100): mode change restarts the clock.
        feed(&mut r, &with_id(OP_ACTION, A.0, &[11, 0x89, 0x13, 0xEC, 0x13, 0, 0]));
        let d = s.sync(&r, 40);
        assert_eq!((d.changed.as_slice(), d.spawned.len(), d.despawned.len()), ([key(A, 1)].as_slice(), 0, 0));
        let a = s.get(key(A, 1)).unwrap();
        assert_eq!((a.mode, a.mode_started_ms, a.subtile, a.action), (mode::ATTACK1, 40, [5001., 5100.], Some(11)));

        // 0xAB life message: a change, but no mode change, so the clock stays (raw value kept out of `life`).
        feed(&mut r, &unit_ref(OP_UNIT_LIFE, A.0, &[50]));
        let d = s.sync(&r, 80);
        assert_eq!(d.changed, [key(A, 1)]);
        assert_eq!((s.get(key(A, 1)).unwrap().mode_started_ms, s.get(key(A, 1)).unwrap().life), (40, 1.));

        // 0x6D stop at (5001, 5100), life 64: NEUTRAL from 120, half life.
        feed(&mut r, &with_id(OP_STOP, A.0, &[0x89, 0x13, 0xEC, 0x13, 64]));
        s.sync(&r, 120);
        let a = s.get(key(A, 1)).unwrap();
        assert_eq!((a.mode, a.mode_started_ms, a.life), (mode::NEUTRAL, 120, 0.5));

        // 0x0A removal and a new 0xAC for the same server id: a new instance, the old one is dropped.
        feed(&mut r, &unit_ref(OP_REMOVE_UNIT, A.0, &[]));
        feed(&mut r, &PLAIN);
        let d = s.sync(&r, 160);
        assert_eq!((d.spawned, d.despawned), (vec![key(A, 2)], vec![key(A, 1)]));
        assert_eq!(s.get(key(A, 2)).unwrap().mode_started_ms, 160);

        // A removal of another unit type touches nothing.
        let mut other = unit_ref(OP_REMOVE_UNIT, 8, &[]);
        other[1] = 0;
        feed(&mut r, &other);
        assert!(s.sync(&r, 170).is_empty());

        // Act change: every instance despawns; spawn counters stay in the registry.
        r.reset_act(2);
        let d = s.sync(&r, 200);
        assert_eq!(d.despawned.len(), 4);
        assert!(s.is_empty() && d.spawned.is_empty());
    }

    /// A mode target gives a direction only for a known position (point, registry monster
    /// or local player).
    #[test]
    fn aim_faces_the_mode_target_only_when_its_position_is_known() {
        use d2_gs::monsters::{OP_ACTION_AT, OP_TARGET_ACTION, OP_TARGET_ACTION_AT};
        let mut r = registry();
        let mut s = ActorSync::new();
        s.set_player(Some(77), Some(Position { x: 4996, y: 5096 }));
        feed(&mut r, &PLAIN); // A at (5000, 5100)
        feed(&mut r, &assign(9, 19, 5004, 5100, 128, mode::NEUTRAL)); // 4 subtiles along +x
        s.sync(&r, 0);
        let aim = |s: &ActorSync| s.get(key(A, 1)).map(|a| (a.aim_direction, a.direction));
        assert_eq!(aim(&s), Some((None, None)), "0xAC: no target, no direction");

        // 0x6B A1 at (5003, 5103) from (5000, 5100): +x+y, sector 0.
        feed(&mut r, &with_id(OP_ACTION_AT, A.0, &[11, 0x8B, 0x13, 0xEF, 0x13, 0, 0, 0x88, 0x13, 0xEC, 0x13]));
        s.sync(&r, 10);
        assert_eq!(aim(&s), Some((Some(0), None)));
        // 0x6C A1 on monster 9: +x, 56.
        feed(&mut r, &with_id(OP_TARGET_ACTION_AT, A.0, &[10, UNIT_MONSTER, 9, 0, 0, 0, 0, 0x88, 0x13, 0xEC, 0x13]));
        s.sync(&r, 20);
        assert_eq!(aim(&s), Some((Some(56), None)));
        // 0xAB keeps the mode target.
        feed(&mut r, &unit_ref(OP_UNIT_LIFE, A.0, &[50]));
        s.sync(&r, 30);
        assert_eq!(aim(&s), Some((Some(56), None)));
        // 0x6A BL on the local player at (4996, 5096): -x-y, 32.
        feed(&mut r, &with_id(OP_TARGET_ACTION, A.0, &[18, 0, 77, 0, 0, 0, 0]));
        s.sync(&r, 40);
        assert_eq!((s.get(key(A, 1)).unwrap().mode, aim(&s)), (mode::BLOCK, Some((Some(32), None))));
        // Unknown target positions: another player, an object, a monster not in the registry.
        for (unit_type, id) in [(0u8, 78u8), (2, 77), (UNIT_MONSTER, 99)] {
            feed(&mut r, &with_id(OP_TARGET_ACTION, A.0, &[18, unit_type, id, 0, 0, 0, 0]));
            s.sync(&r, 50);
            assert_eq!(aim(&s), Some((None, None)), "target type {unit_type} id {id}");
        }
        // 0x6D stop clears the target; a reused id starts with none.
        feed(&mut r, &with_id(OP_TARGET_ACTION_AT, A.0, &[10, UNIT_MONSTER, 9, 0, 0, 0, 0, 0x88, 0x13, 0xEC, 0x13]));
        feed(&mut r, &with_id(OP_STOP, A.0, &[0x88, 0x13, 0xEC, 0x13, 128]));
        s.sync(&r, 60);
        assert_eq!(aim(&s), Some((None, None)));
        feed(&mut r, &with_id(OP_TARGET_ACTION_AT, A.0, &[10, UNIT_MONSTER, 9, 0, 0, 0, 0, 0x88, 0x13, 0xEC, 0x13]));
        feed(&mut r, &unit_ref(OP_REMOVE_UNIT, A.0, &[]));
        feed(&mut r, &PLAIN);
        s.sync(&r, 70);
        assert_eq!(s.get(key(A, 2)).map(|a| a.aim_direction), Some(None));
    }

    #[test]
    fn snapshot_hover_and_title_over_actors() {
        let mut r = registry();
        feed(&mut r, &PLAIN); // fallen1, alive, at the focus
        feed(&mut r, &assign(7, 20, 5001, 5101, 0, mode::DEAD)); // foulcrow1 corpse, in front
        feed(&mut r, &assign(8, 21, 5002, 5102, 128, mode::NEUTRAL)); // cow: noSel, frontmost
        feed(&mut r, &assign(9, 19, 5003, 5103, 128, mode::DEATH)); // dying fallen1
        feed(&mut r, &assign(10, 22, 5004, 5104, 128, mode::NEUTRAL)); // selectable row, unresolved name
        let mut s = ActorSync::new();
        s.sync(&r, 0);
        let sel = selection();
        let view = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Closed).unwrap();
        let units = snapshot(&s, &view, &sel);
        assert_eq!(units.len(), 5);
        assert!(units.windows(2).all(|w| w[0].depth <= w[1].depth), "back to front");
        let fallen = units.iter().find(|u| u.actor.key == key(A, 1)).unwrap();
        assert_eq!(fallen.foot, view.origin().unwrap());
        assert_eq!(units.iter().find(|u| u.actor.key.id == ServerUnitId(8)).unwrap().hoverable, Some(false));

        let everywhere = Rect { x: 0., y: 0., w: 1920., h: 1080. };
        // No renderer bounds: nothing.
        assert_eq!(hover(&units, [960., 500.], |_| None), None);
        // All drawn over the cursor: the cow (noSel) and the dying unit are skipped; the unnamed one is in front.
        let front = hover(&units, [960., 500.], |_| Some(everywhere));
        assert_eq!(front, Some(key(ServerUnitId(10), 1)));
        assert_eq!(target_view(&s, front), None, "no title without a localized name");
        // Only the fallen and the corpse drawn: the corpse (corpseSel) is in front.
        let corpse = hover(&units, [960., 500.], |k| (k.id == A || k.id == ServerUnitId(7)).then_some(everywhere));
        let t = target_view(&s, corpse).unwrap();
        assert_eq!((t.name.as_str(), t.life, t.corpse, t.rank), ("Foul Crow", 0., true, TargetRank::Normal));
        let alive = hover(&units, [960., 500.], |k| (k.id == A).then_some(everywhere));
        let t = target_view(&s, alive).unwrap();
        assert_eq!((t.name.as_str(), t.life, t.corpse), ("Fallen", 1., false));
        // Outside the drawn rectangle: nothing.
        assert_eq!(hover(&units, [5., 5.], |k| (k.id == A).then_some(Rect { x: 900., y: 400., w: 100., h: 100. })), None);

        // A side panel with an unresolved pan state: nothing projects, so nothing hovers.
        let panel = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Unresolved).unwrap();
        assert!(snapshot(&s, &panel, &sel).is_empty());
        // A despawned key has no title.
        r.reset_act(1);
        s.sync(&r, 10);
        assert_eq!(target_view(&s, alive), None);
    }

    #[test]
    fn instance_title_and_rank_reach_the_target_view() {
        // The server gives superuniques and champions the unique bit too; the name builder needs it and a modifier.
        let su = Flags { superunique: true, unique: true, ..Flags::default() };
        let mut r = registry();
        feed(&mut r, &special(30, 5000, mode::NEUTRAL, su, Some(0), &[5], 0));
        feed(&mut r, &special(31, 5001, mode::NEUTRAL, Flags { champion: true, unique: true, ..Flags::default() }, None, &[16], 0));
        feed(&mut r, &special(32, 5002, mode::NEUTRAL, Flags { unique: true, ..Flags::default() }, None, &[5, 17], 0x1234));
        feed(&mut r, &special(33, 5003, mode::NEUTRAL, Flags { minion: true, ..Flags::default() }, None, &[], 0));
        feed(&mut r, &special(34, 5004, mode::NEUTRAL, su, Some(1), &[5], 0)); // Name key in no string file
        feed(&mut r, &special(35, 5005, mode::NEUTRAL, su, Some(2), &[5], 0)); // no superuniques.txt row
        feed(&mut r, &special(36, 5006, mode::DEAD, su, Some(0), &[5], 0)); // superunique corpse
        feed(&mut r, &special(38, 5008, mode::NEUTRAL, Flags { superunique: true, ..Flags::default() }, Some(0), &[5], 0)); // no unique bit
        // Components flag set: this fixture catalog has no monstats2 widths, so the unique section is undecoded.
        feed(&mut r, &assign(37, 19, 5007, 5100, 128, mode::NEUTRAL | 0x10));
        feed(&mut r, &PLAIN);
        let mut s = ActorSync::new();
        s.sync(&r, 0);
        let title = |id: u32, spawn: u32| target_view(&s, Some(key(ServerUnitId(id), spawn))).map(|t| (t.name, t.rank, t.life, t.corpse));
        let named = |n: &str, rank: TargetRank, life: f32, corpse: bool| Some((n.to_owned(), rank, life, corpse));

        assert_eq!(title(30, 1), named("Bishibosh", TargetRank::SuperUnique, 1., false), "the exact row's Name");
        assert_eq!(title(31, 1), named("Champion Fallen", TargetRank::Champion, 1., false), "champion format over the class name");
        assert_eq!(title(33, 1), named("Fallen", TargetRank::Minion, 1., false), "a minion keeps the class name");
        assert_eq!(title(36, 1), named("Bishibosh", TargetRank::SuperUnique, 0., true), "corpse: same title, empty bar");
        assert_eq!(title(38, 1), named("Fallen", TargetRank::SuperUnique, 1., false), "no unique bit: the builder does not run");
        assert_eq!(title(A.0, 1), named("Fallen", TargetRank::Normal, 1., false));
        // Random unique: the name generated from the seed over the fixture rows.
        let unique = s.get(key(ServerUnitId(32), 1)).unwrap();
        assert_eq!((unique.rank(), unique.title()), (Some(MonsterRank::Unique), MonsterTitle::Unique("Gloom Touch the Sharp")));
        assert_eq!(title(32, 1), named("Gloom Touch the Sharp", TargetRank::Unique, 1., false));
        // Descriptor lines (no type word: this fixture's monstats has no demon / undead column).
        let line = |id: u32| target_descriptor(&s, Some(key(ServerUnitId(id), 1)));
        assert_eq!((line(32), line(30), line(33)), (Some("Extra Strong Lightning Enchanted".into()), Some("Extra Strong".into()), Some("Minion".into())));
        assert_eq!((line(31), line(A.0), line(34)), (None, None, None), "no word, plain unit, unknown title");
        let full = |id: u32| target_view(&s, Some(key(ServerUnitId(id), 1))).and_then(|t| t.descriptor);
        assert_eq!((full(32), full(33), full(31)), (line(32), line(33), None), "the title view carries the same line");
        // Unresolved superunique names and an undecoded section: no title, no class fallback.
        for id in [34, 35] {
            assert_eq!(s.get(key(ServerUnitId(id), 1)).unwrap().title(), MonsterTitle::Unresolved { class: Some("Fallen") }, "{id}");
            assert_eq!(title(id, 1), None, "{id}");
        }
        let undecoded = s.get(key(ServerUnitId(37), 1)).unwrap();
        assert!(matches!(undecoded.instance, MonsterInstance::Undecoded(_)));
        assert_eq!(undecoded.parts, ModelParts::Unknown, "components sent, no widths: no part guess");
        assert_eq!((undecoded.rank(), title(37, 1)), (None, None));

        // Panel input through the real path: drawn bounds for the superunique only, then the title.
        let view = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Closed).unwrap();
        let units = snapshot(&s, &view, &selection());
        let everywhere = Rect { x: 0., y: 0., w: 1920., h: 1080. };
        let hovered = hover(&units, [960., 500.], |k| (k.id == ServerUnitId(30)).then_some(everywhere));
        assert_eq!(hovered, Some(key(ServerUnitId(30), 1)));
        assert_eq!(target_view(&s, hovered).map(|t| t.name), Some("Bishibosh".to_owned()));

        // Identity: id 30 removed and reassigned as a plain unit, id 32 sent again (a missed 0x0A) with another
        // seed and modifier. The old keys have no title or line; the new spawns show only their own text.
        feed(&mut r, &unit_ref(OP_REMOVE_UNIT, 30, &[]));
        feed(&mut r, &assign(30, 19, 5000, 5100, 128, mode::NEUTRAL));
        feed(&mut r, &special(32, 5002, mode::NEUTRAL, Flags { unique: true, ..Flags::default() }, None, &[1], 0xFFFF));
        let d = s.sync(&r, 10);
        assert_eq!((d.spawned, d.despawned), (vec![key(ServerUnitId(30), 2), key(ServerUnitId(32), 2)], vec![key(ServerUnitId(30), 1), key(ServerUnitId(32), 1)]));
        let title = |id: u32, spawn: u32| target_view(&s, Some(key(ServerUnitId(id), spawn))).map(|t| (t.name, t.rank));
        let line = |id: u32, spawn: u32| target_descriptor(&s, Some(key(ServerUnitId(id), spawn)));
        assert_eq!((title(30, 1), line(30, 1)), (None, None));
        assert_eq!((title(30, 2), line(30, 2)), (Some(("Fallen".to_owned(), TargetRank::Normal)), None));
        assert_eq!((title(32, 1), line(32, 1)), (None, None));
        assert_eq!((title(32, 2), line(32, 2)), (Some(("Dire Spell".to_owned(), TargetRank::Unique)), None), "rndname has no word");
        assert_eq!(target_view(&s, hovered), None, "a stale hover key shows nothing");
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn projection_matches_camera_and_subtile_scale() {
        // Derived HD per classic pixel equals camera's 70.71068 / 800.
        assert!((HD_PER_CLASSIC_PIXEL - 70.710_68 / 800.).abs() < 1e-6);
        // camera: mode 1 volume height 53.033 HD = 600 classic rows.
        assert!(close(70.710_68 * 0.75 / HD_PER_CLASSIC_PIXEL, CLASSIC_HEIGHT));
        // Focus 0.7071 HD above the centre = 8 classic px = 28.8 px at 2160 rows.
        assert!(close(0.707_106_8 / HD_PER_CLASSIC_PIXEL, FOCUS_ABOVE_CENTRE_CLASSIC));
        let v = GameplayView::new(Some(Position { x: 100, y: 100 }), [3840., 2160.], ViewPan::Closed).unwrap();
        assert!(close(v.scale(), 3.6));
        assert_eq!(v.origin().map(|o| [close(o[0], 1920.), close(o[1], 1080. - 28.8)]), Some([true, true]));
        // Classic pixel steps are (16, 8) along +x and (-16, 8) along +y.
        let v = GameplayView::new(Some(Position { x: 100, y: 100 }), [800., 600.], ViewPan::Closed).unwrap();
        let o = v.origin().unwrap();
        let px = v.project([101., 100.], 0.).unwrap();
        let py = v.project([100., 101.], 0.).unwrap();
        assert!(close(px[0] - o[0], 16.) && close(px[1] - o[1], 8.) && close(py[0] - o[0], -16.) && close(py[1] - o[1], 8.));
        // camera cross-check: forward component of the same step times sin 30 = 8 classic px.
        assert!(close(HD_UNITS_PER_SUBTILE * std::f32::consts::FRAC_1_SQRT_2 * 0.5 / HD_PER_CLASSIC_PIXEL, 8.));
        // Height: cos 30 per HD unit.
        let b = v.project([100., 100.], HD_PER_CLASSIC_PIXEL).unwrap();
        assert!(close(o[1] - b[1], COS_PITCH));
        // Panel pan (camera panel_shift_pixels): -360 at 1920 x 1080, +720 for state 2 at 2160 rows.
        assert!(close(ViewPan::State1.pixels(1080.).unwrap(), -360.));
        assert!(close(ViewPan::State2.pixels(2160.).unwrap(), 720.));
        assert_eq!(ViewPan::Unresolved.pixels(1080.), None);
        assert_eq!(GameplayView::new(None, [1920., 1080.], ViewPan::Closed), None);
    }

    #[test]
    fn perspective_projection_and_unproject_cover_off_on_regular_and_zoomed() {
        let focus = Position { x: 5000, y: 5000 };
        let base = GameplayView::new(Some(focus), [1920., 1080.], ViewPan::Closed).unwrap();
        let ortho_reg = base.with_perspective(false).with_zoom(1.0);
        let ortho_zoom = base.with_perspective(false).with_zoom(2.25);
        let persp_reg = base.with_perspective(true).with_zoom(1.0);
        let persp_zoom = base.with_perspective(true).with_zoom(2.25);

        // Round-trip ground project -> unproject across all 4 combinations and side-panel pan.
        for view in [ortho_reg, ortho_zoom, persp_reg, persp_zoom, GameplayView { pan: ViewPan::State1, ..persp_reg }] {
            for target in [[5000., 5000.], [4988., 4985.], [5012., 5009.], [4992., 5008.]] {
                let px = view.project(target, 0.).unwrap();
                let back = view.unproject_ground(px).unwrap();
                assert!((back[0] - target[0]).abs() < 1e-3 && (back[1] - target[1]).abs() < 1e-3, "view={view:?} target={target:?} back={back:?}");
            }
        }

        // Retail Perspective ON foreshortening vs Orthographic OFF (regular and zoomed):
        // Far ground (negative dx+dy, top-left of screen) moves inward (+x) and downward (+y).
        let far_left = [4982., 4988.];
        let fo = ortho_reg.project(far_left, 0.).unwrap();
        let fp = persp_reg.project(far_left, 0.).unwrap();
        assert!(fp[0] > fo[0] && fp[1] > fo[1], "regular far-left: ortho={fo:?} persp={fp:?}");

        // Near ground (positive dx+dy, bottom-left of screen) moves outward (-x) and downward (+y).
        let near_left = [5005., 5015.];
        let no = ortho_reg.project(near_left, 0.).unwrap();
        let np = persp_reg.project(near_left, 0.).unwrap();
        assert!(np[0] < no[0] && np[1] > no[1], "regular near-left: ortho={no:?} persp={np:?}");

        // Zoomed (2.25x) preserves the same perspective shift direction with scaled screen offset.
        let far_zoom = [4993., 4996.];
        let fzo = ortho_zoom.project(far_zoom, 0.).unwrap();
        let fzp = persp_zoom.project(far_zoom, 0.).unwrap();
        assert!(fzp[0] > fzo[0] && fzp[1] > fzo[1], "zoomed far-left: ortho={fzo:?} persp={fzp:?}");
    }

    /// An explicit `0x15` reassign followed in the same batch by a `0x68`
    /// (`Tolerate`, <15-subtile hop) or `0x69` (`Keep`) or during an active `HirelingJab` must always warp
    /// the merc immediately on every cast.
    #[test]
    fn merc_0x15_followed_by_same_batch_0x68_or_0x69_always_teleports() {
        use d2_gs::monsters::{MonsterPacket, UnitRef};
        let mut reg = registry();
        let mut sync = ActorSync::new();
        feed(&mut reg, &assign(1, 338, 4000, 5000, 128, mode::NEUTRAL));
        sync.sync(&reg, 100);
        let key = ActorKey { id: ServerUnitId(1), spawn: 1 };
        assert_eq!(sync.get(key).unwrap().drawn(100), [4000., 5000.]);

        // Cast 1: short 6-subtile Teleport (<15 arrival threshold) followed in the same batch by 0x69 Keep!
        reg.apply_position(ServerUnitId(1), Position { x: 4006, y: 5004 });
        reg.apply(&MonsterPacket::Action {
            id: ServerUnitId(1),
            action: 1,
            position: Position { x: 4006, y: 5004 },
            mode_data: 0,
            hit_class: 0,
        });
        sync.sync(&reg, 200);
        assert_eq!(sync.get(key).unwrap().drawn(200), [4006., 5004.], "same-batch 0x69 Keep must not suppress 0x15 teleport");

        // Cast 2: short 5-subtile Teleport followed in the same batch by 0x68 Tolerate!
        reg.apply_position(ServerUnitId(1), Position { x: 4011, y: 5006 });
        reg.apply(&MonsterPacket::MoveToTarget {
            id: ServerUnitId(1),
            action: 2,
            position: Position { x: 4011, y: 5006 },
            target: UnitRef { unit_type: 0, id: ServerUnitId(1) },
            path_type: 0,
            max_distance_or_life: 128,
            velocity_percent: 75,
            steps_or_distance: 2,
            hit_class: 0,
        });
        sync.sync(&reg, 300);
        assert_eq!(sync.get(key).unwrap().drawn(300), [4011., 5006.], "same-batch 0x68 Tolerate must not suppress 0x15 teleport");

        // Cast 3: Teleport while HirelingJab was active at old root!
        let jab = HirelingJab {
            owner: 7,
            revision: 7,
            target: ActorKey { id: ServerUnitId(99), spawn: 1 },
            target_position: Position { x: 4012, y: 5006 },
            root: [4011., 5006.],
        };
        let jabs = BTreeMap::from([(key, jab)]);
        sync.sync_with_jabs(&reg, 350, &jabs);
        reg.apply_position(ServerUnitId(1), Position { x: 4020, y: 5012 });
        sync.sync_with_jabs(&reg, 400, &jabs);
        assert_eq!(sync.get(key).unwrap().drawn(400), [4020., 5012.], "0x15 teleport must override stale HirelingJab root");
    }

    /// A hireling whose interpolated drawn position enters a blocked Harrogath wall cell must snap
    /// to a valid walkable server coordinate on `0x6D` Stop or when the town collision grid loads,
    /// while normal walkable interpolation inside `arrival_threshold` remains untouched.
    #[test]
    fn wall_stuck_hireling_snaps_to_walkable_confirmed_coordinate() {
        let hireling_registry = || {
            let monstats = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tVelocity\n\
                act2hire\t338\tact2hire\tHireling\tact2hire\tMH\t1\t6\n";
            let monstats2 = "Id\tSizeX\tisSel\talSel\tnoSel\tshiftSel\tcorpseSel\n\
                act2hire\t2\t1\t0\t0\t0\t0\n";
            let strings = br#"[{"Key":"Hireling","enUS":"Desert Mercenary"}]"#;
            let hd = br#"{"act2hire":"act2hire"}"#;
            let mut files = HashMap::new();
            files.insert(cat::MONSTATS, monstats.as_bytes().to_vec());
            files.insert(cat::MONSTATS2, monstats2.as_bytes().to_vec());
            files.insert(cat::STRING_FILES[0], strings.to_vec());
            files.insert(cat::HD_MONSTERS, hd.to_vec());
            let entities = HashSet::from([cat::entity_path(EntityFolder::Enemy, "act2hire")]);
            MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, entities), "enUS"))))
        };

        let (w, h) = (40u32, 40u32);
        let mut flags = vec![0u16; (w * h) as usize];
        // Vertical wall along x = 5104 (local x = 14) across y = 5000..5040.
        for y in 0..h {
            flags[(y * w + 14) as usize] = d2r_game::path::mask::WALL;
        }
        let grid = d2r_game::walkability::CollisionGrid {
            width: w,
            height: h,
            flags,
            known: vec![1; (w * h) as usize],
            sha256: String::new(),
        };
        let planner = d2r_game::click_path::WalkPlanner {
            grid: std::sync::Arc::new(grid),
            origin: [5090, 5000],
        };

        // Case 1: Walk started before the planner loaded drifts into the wall, and a confirmed
        // walkable 0x6D Stop (only 3 subtiles away, inside arrival_threshold=15) snaps out of the wall.
        let mut reg = hireling_registry();
        let mut sync = ActorSync::new();
        feed(&mut reg, &assign(7, 338, 5100, 5020, 128, mode::NEUTRAL));
        sync.sync(&reg, 0);
        reg.apply(&MonsterPacket::Move {
            id: ServerUnitId(7),
            action: 1,
            position: Position { x: 5104, y: 5020 },
            steps_or_distance: 0,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 100,
            max_distance_or_life: 128,
        });
        sync.sync(&reg, 0);
        let key = ActorKey { id: ServerUnitId(7), spawn: 1 };
        let at_wall = sync.get(key).unwrap().drawn(2000);
        assert!((at_wall[0] - 5104.).abs() < 0.01, "expected drawn inside wall, got {at_wall:?}");

        sync.set_planner(Some(planner.clone()));
        reg.apply(&MonsterPacket::Stop {
            id: ServerUnitId(7),
            position: Position { x: 5101, y: 5020 },
            life: Life128(128),
        });
        sync.sync(&reg, 2000);
        assert_eq!(
            sync.get(key).unwrap().drawn(2000),
            [5101., 5020.],
            "0x6D Stop at walkable floor must snap hireling out of blocked wall cell",
        );

        // Case 2: Drawn is already resting in the wall cell while server position is on walkable floor,
        // and no new packet arrives when the Harrogath planner finishes loading.
        let mut reg2 = hireling_registry();
        let mut sync2 = ActorSync::new();
        feed(&mut reg2, &assign(8, 338, 5100, 5020, 128, mode::NEUTRAL));
        sync2.sync(&reg2, 0);
        reg2.apply(&MonsterPacket::Move {
            id: ServerUnitId(8),
            action: 1,
            position: Position { x: 5104, y: 5020 },
            steps_or_distance: 0,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 100,
            max_distance_or_life: 128,
        });
        sync2.sync(&reg2, 0);
        let key2 = ActorKey { id: ServerUnitId(8), spawn: 1 };
        reg2.apply(&MonsterPacket::Stop {
            id: ServerUnitId(8),
            position: Position { x: 5101, y: 5020 },
            life: Life128(128),
        });
        sync2.sync(&reg2, 2000);
        assert!((sync2.get(key2).unwrap().drawn(2000)[0] - 5104.).abs() < 0.01);
        sync2.set_planner(Some(planner.clone()));
        let delta = sync2.sync(&reg2, 2050);
        assert!(delta.changed.contains(&key2), "wall recovery must emit an actor Update");
        assert_eq!(sync2.get(key2).unwrap().drawn(2050), [5101., 5020.]);

        // Case 3: Both drawn and server are walkable within arrival_threshold -> smoothing still keeps drawn.
        let mut reg3 = hireling_registry();
        let mut sync3 = ActorSync::new();
        sync3.set_planner(Some(planner));
        feed(&mut reg3, &assign(9, 338, 5098, 5020, 128, mode::NEUTRAL));
        sync3.sync(&reg3, 0);
        let key3 = ActorKey { id: ServerUnitId(9), spawn: 1 };
        reg3.apply(&MonsterPacket::Stop {
            id: ServerUnitId(9),
            position: Position { x: 5100, y: 5020 },
            life: Life128(128),
        });
        sync3.sync(&reg3, 100);
        assert_eq!(sync3.get(key3).unwrap().drawn(100), [5098., 5020.], "walkable smoothing stays unchanged");
    }
}

/// `D2R_MERC_TELEPORT_PLACE=0` disables the sticky `0x15` place guard.
pub(crate) fn merc_teleport_place_on() -> bool {
    std::env::var("D2R_MERC_TELEPORT_PLACE").as_deref() != Ok("0")
}
