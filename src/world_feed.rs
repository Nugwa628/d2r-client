//! world_feed: the live world handed to a world renderer: the map identity, the gameplay camera focus and the
//! monster instance commands, plus the host interface that draws them under the HUD.
//!
//! One [`WorldFeed`] tracks the session. The window hands commands to the optional [`WorldHost`].
//! The engine draws the units in the streamed map's Standard props pass, using terrain lighting
//! at their feet. Actor sets are shared by kind and skinned buffers are per unit.
//!
//! # Client responsibilities
//!
//! - [`WorldIdentity`]: act, area and map seed from the server's `0x03` load act (`WorldEvent::ActLoaded`).
//! - [`ground_hd`]: subtile → HD world ground (x, z) = subtile × `d2r_game::units::HD_UNITS_PER_SUBTILE`. The
//!   height (y) is the host terrain's.
//! - [`WorldFeed`] queues [`UnitCommand`]s from `monster_view::ActorSync` deltas.
//!   - Commands are drawable instances only: the class resolves to an installed HD entity in the verified
//!     catalog.
//!   - Commands are owned (`Arc` class), so they cross from the game-state thread to the window. They stay
//!     queued until the host takes them, so no delta is lost between frames.
//!   - Order: despawns, then spawns, then updates, per sync.
//!   - A new act resets the host world.
//! - [`CommandInbox`]: hands the queued commands from play to the window. The presentation snapshot is
//!   latest-wins and would lose commands.
//! - [`monmode_token`]: the monmode row as its classic token (public monmode.txt rows, as in
//!   `d2_gs::monsters::mode`). The engine maps tokens to `UnitMode` (`UnitMode::token`); S4 and
//!   SQ have no engine mode (UNRESOLVED there).
//! - [`WorldHost`]: the smallest window hook. One call per frame before the HUD, which returns the drawn screen
//!   bounds that `monster_view::hover` needs.
//!
//! # World display assumptions
//! - **Map parity.** Whether d2r-map generates the 1.14d server's layout for (area, seed) is HYPOTHESIS. The
//!   room reveal packets that would confirm it are not decoded.
//! - **Ground height** at the player and at each unit: the host's terrain.
//! - **Facing.** [`host_commands`] uses the direction sent for DEATH and DEAD (0x69 mode data).
//!   - For targeted modes, assume the unit faces the known target (0x6B point, registry monster
//!     or local player via [`WorldFeed::set_player`]).
//!   - A walking or running unit faces its walk destination (classic path direction, HYPOTHESIS for D2R;
//!     d2r-render `world_frame` "Unit feed").
//!   - 0xAC has no direction and the 0x6A direction byte is zero for targeted modes.
//!     Exact initial headings remain unverified.
//! - **Engine feed** (feature `world`): [`host_commands`] turns the drained commands into the engine's unit
//!   commands for `WorldFrameHost::feed_units`.
//! - **Repeated same-mode restarts**, and the side-panel pan state: see `monster_view`.

use std::collections::{BTreeSet, HashMap};

use d2r_game::units::HD_UNITS_PER_SUBTILE;
use d2r_ui::draw::Rect;
use d2_gs::d2gs::{Position, WorldEvent};

use crate::monster_view::{ActorInput, ActorKey, ActorSync, ViewPan};
use crate::monsters::MonsterRegistry;
use crate::world::ClientWorld;

/// Map identity of the live world: the server's `0x03` load act.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldIdentity {
    pub act: u8,
    pub area: u16,
    pub seed: u32,
}

impl WorldIdentity {
    pub fn from_event(event: &WorldEvent) -> Option<Self> {
        match *event {
            WorldEvent::ActLoaded { act, area, seed } => Some(Self { act, area, seed }),
            _ => None,
        }
    }
}

/// HD world ground position (x, z) of a subtile point; y (height) is the host terrain's.
pub fn ground_hd(subtile: [f32; 2]) -> [f32; 2] {
    [subtile[0] * HD_UNITS_PER_SUBTILE, subtile[1] * HD_UNITS_PER_SUBTILE]
}

/// Classic monmode tokens by row (public monmode.txt: DT=0 … RN=15, as `d2_gs::monsters::mode`).
const MONMODE_TOKENS: [&str; 16] = ["DT", "NU", "WL", "GH", "A1", "A2", "BL", "SC", "S1", "S2", "S3", "S4", "DD", "KB", "SQ", "RN"];

/// Classic token of a monmode row; `None` outside the table.
pub fn monmode_token(row: u8) -> Option<&'static str> {
    MONMODE_TOKENS.get(usize::from(row)).copied()
}

/// One instruction for the host's unit store, in queue order.
#[derive(Clone, Debug, PartialEq)]
pub enum UnitCommand {
    /// Drop every instance and the world (a new act, or leaving the game).
    Reset(Option<WorldIdentity>),
    /// Drop the instance's state.
    Despawn(ActorKey),
    /// Create the instance: load or reuse the class's shared actor resources (`class.entity_path`).
    Spawn(ActorInput),
    /// New server state for a live instance.
    Update(ActorInput),
    /// grassref / presentation-client: a server object (unit type 2) for the host's object input, the pair of
    /// `stash_pick::ObjectCommand::host_command` (supplier key, `Some((objects.txt record, HD definition path, HD
    /// ground x z))`, or `None` for a removal). It rides in this queue so the session has one ordered inbox; the window
    /// hands it to d2r-render `ServerObjectHost::object_command` (`presentation::world_view::ObjectSupply`), never
    /// to the unit store. A `Reset` before it also removes every object the host holds (the window does that).
    Object(crate::stash_pick::HostObjectCommand),
    /// A missile revealed by the server, or a request to clear those effects on unload.
    RevealedMissile(Option<MissileView>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissileView {
    pub missile: u16,
    pub owner: (u8, u32),
    pub subtile: [i32; 2],
    pub first_point: Option<[i32; 2]>,
    pub received: std::time::Instant,
    pub expires: std::time::Instant,
}

#[cfg(feature = "world")]
pub(crate) mod warlock;
#[cfg(all(test, feature = "world"))]
mod sigil_witness;

/// Startup is in the binary crate. Share the feed's live capability check
/// without exposing the internal event queue across the library boundary.
#[cfg(feature = "world")]
pub fn warlock_enabled() -> bool {
    warlock::enabled()
}

fn warlock_capable(caps: u32) -> bool {
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
    let required = REQUIRED_CAPABILITIES | CAP_WARLOCK;
    caps & required == required && caps & !ALL_CAPABILITIES == 0
}

impl MissileView {
    fn from_packet(m: &d2_gs::d2gs_messages::s2c::Missile, now: std::time::Instant) -> Option<Self> {
        Self::from_packet_with_caps(m, now, crate::ruleset::negotiated_caps())
    }

    fn from_packet_with_caps(m: &d2_gs::d2gs_messages::s2c::Missile, now: std::time::Instant, caps: u32) -> Option<Self> {
        let start = [m.x, m.y];
        let first = [m.first_x, m.first_y];
        if m.x <= 0 || m.y <= 0 || m.current_frame <= 0 {
            return None;
        }
        let first_point = match m.missile {
            // The Classic client accepts an explicit moving aim less than 100 subtiles away per axis.
            68 if m.first_x > 0 && m.first_y > 0 && first != start
                && m.x.abs_diff(m.first_x) < 100 && m.y.abs_diff(m.first_y) < 100 => Some(first),
            69 | 104 | 105 if first == [0, 0] => None,
            // A stationary Sigil is disclosed on room entry. The wire row selects
            // the tier, even when the owner is off screen. A cast cannot place it.
            686..=688 | 699..=704 if first == [0, 0] && warlock_capable(caps) => None,
            705 if first == [0, 0] && warlock_capable(caps) => None,
            #[cfg(d2r_world_host)]
            id if d2r_render::map_particles::castapi::warlock_fire::stationary_reveal(
                warlock_capable(caps), id, first, m.current_frame,
            ) => None,
            _ => return None,
        };
        let remaining = std::time::Duration::from_millis(m.current_frame as u64 * 40);
        Some(Self {
            missile: m.missile, owner: (m.unit_type, m.unit_id as u32), subtile: start,
            first_point, received: now, expires: now + remaining,
        })
    }
}

/// The game-state side of the world view: identity, actor sync and the command queue for the host.
#[derive(Debug, Default)]
pub struct WorldFeed {
    identity: Option<WorldIdentity>,
    accepting_revealed_missiles: bool,
    actors: ActorSync,
    /// Instances the host was told to spawn and not yet to despawn.
    emitted: BTreeSet<ActorKey>,
    queue: Vec<UnitCommand>,
    /// Instances not handed to the host because their class has no installed HD entity.
    undrawable: BTreeSet<ActorKey>,
    /// Active Act II hireling Jabs, keyed by caster and spawn.
    hireling_jab: HirelingJabFeed,
    /// The lane clock of the last [`WorldFeed::sync`]: the drawn path point a Jab holds is sampled at it.
    sync_ms: u64,
    /// Last known position of each live `dopplezon` monster for its `dopplezonexplode`
    /// death burst (missiles.txt row 328) when it enters DEATH/DEAD or is removed by `0x0A`.
    decoys: HashMap<ActorKey, [f32; 2]>,
    decoy_exploded: BTreeSet<ActorKey>,
    /// Last known position of each live `firegolem` monster + instances that
    /// already emitted their death `monstercorpseexplode` burst (missiles.txt row 117) on DEATH/DEAD or 0x0A removal.
    firegolems: HashMap<ActorKey, [f32; 2]>,
    firegolem_exploded: BTreeSet<ActorKey>,
}

mod hireling_jab;
use hireling_jab::HirelingJabFeed;

#[cfg(feature = "world")]
use d2r_render::world_frame::{monster_admission, server_key};

impl WorldFeed {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset the feed and target positions on an act load.
    pub fn on_event(&mut self, event: &WorldEvent) {
        if let Some(identity) = WorldIdentity::from_event(event) {
            #[cfg(feature = "world")]
            monster_admission::reset();
            self.identity = Some(identity);
            self.accepting_revealed_missiles = true;
            self.actors.reset_observations();
            self.emitted.clear();
            self.undrawable.clear();
            self.hireling_jab.clear();
            self.decoys.clear();
            self.decoy_exploded.clear();
            self.firegolems.clear();
            self.firegolem_exploded.clear();
            self.queue.clear(); // older commands belong to the previous world
            self.queue.push(UnitCommand::Reset(Some(identity)));
        }
    }

    /// The ordinary producer calls this immediately after applying each server event. Sample the aim
    /// before the next event can change the target. An act load invalidates the previous player's placement.
    pub(crate) fn on_applied_event(&mut self, event: &WorldEvent, world: &ClientWorld) {
        self.on_applied_event_at(event, world, self.sync_ms);
    }

    /// [`WorldFeed::on_applied_event`] at the lane clock `now_ms` (each Act II Jab holds its caster's drawn point).
    pub fn on_applied_event_at(&mut self, event: &WorldEvent, world: &ClientWorld, now_ms: u64) {
        self.on_applied_event_with_players(event, world, now_ms, None);
    }

    pub(crate) fn on_applied_event_with_players(&mut self, event: &WorldEvent, world: &ClientWorld,
        now_ms: u64, players: Option<(&crate::play::movement::others::OthersTracker, u64)>) {
        // Borrow the current movement view only for this event. Never retain a player id across spawns.
        let remote = |id: u32| -> Option<Position> {
            if world.player_id == Some(id) { return None; }
            let (players, receipt_ms) = players?;
            let unit = players.units.get(&id)?;
            if unit.corpse_of.is_some() || unit.life != crate::play::movement::others::OtherLife::Alive {
                return None;
            }
            let [x, y] = unit.at(receipt_ms as f64);
            Some(Position { x: x as u16, y: y as u16 })
        };
        self.on_event(event);
        self.hireling_jab.observe(event, world, &mut self.actors, now_ms);
        match event {
            WorldEvent::PlayerAssigned { id, position, .. }
            | WorldEvent::Position { unit_type: 0, id, position }
                if world.player_id == Some(*id) =>
            {
                self.set_player(Some(*id), Some(*position));
            }
            // Normal play has already applied the last matching local record in this position batch.
            WorldEvent::Motion(d2_gs::movement::ServerMotion::UnitUpdates(_))
                if crate::play::movement::local_position(event, world.player_id).is_some() =>
            {
                self.set_player(world.player_id, world.position);
            }
            WorldEvent::UnloadComplete => {
                self.set_player(world.player_id, world.position);
                self.accepting_revealed_missiles = false;
                self.queue.retain(|c| !matches!(c, UnitCommand::RevealedMissile(_)));
                self.queue.push(UnitCommand::RevealedMissile(None));
            }
            WorldEvent::WalkVerified { .. } | WorldEvent::Vitals { .. } => {
                self.set_player(world.player_id, world.position);
            }
            WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::Missile(m))
                if self.accepting_revealed_missiles =>
            {
                if let Some(wall) = MissileView::from_packet(m, std::time::Instant::now()) {
                    self.queue.push(UnitCommand::RevealedMissile(Some(wall)));
                }
            }
            _ if crate::world::placed_vitals18(event, world.player_id, world.position).is_some() => {
                self.set_player(world.player_id, world.position);
            }
            WorldEvent::Monster(packet) => {
                #[cfg(feature = "world")]
                if monster_admission::enabled()
                    && let d2_gs::monsters::MonsterPacket::Assign(a) = packet
                    && let Some(unit) = world.monsters.get(a.id)
                    && let Some(key) = server_key(unit.spawn, a.id.0)
                {
                    let player = world.position.map(|p| [p.x, p.y]);
                    let level = world.current_level();
                    let room_count = world.revealed_world_rooms().len();
                    monster_admission::registered(key, format_args!("class={} player={player:?} level={level:?} rooms={room_count}", a.class.0));
                }
                self.actors.observe_monster(packet, &world.monsters, remote);
            }
            WorldEvent::Cast(packet) => self.actors.observe_cast_aim(packet, &world.monsters, remote),
            _ => {}
        }
    }

    /// Leaving the game.
    pub fn clear(&mut self) {
        #[cfg(feature = "world")]
        {
            monster_admission::reset();
            crate::ui::automap_wasm_bridge::clear_live_monsters();
        }
        *self = Self { queue: vec![UnitCommand::Reset(None)], ..Self::default() };
    }

    /// Record the local player's last confirmed placement as a possible mode target.
    pub fn set_player(&mut self, id: Option<u32>, position: Option<Position>) {
        self.actors.set_player(id, position);
    }

    /// realm-live 1211: the plan collision `0x67` walks are routed on (`ActorSync::set_planner`).
    pub fn set_planner(&mut self, planner: Option<d2r_game::click_path::WalkPlanner>) {
        self.actors.set_planner(planner);
    }

    /// realm-live 1211: a routed walk's next segment is due (`ActorSync::corner_due`).
    pub fn corner_due(&self, now_ms: u64) -> bool {
        self.actors.corner_due(now_ms)
    }

    /// Brings the actors up to the registry and queues the host commands of the change.
    pub fn sync(&mut self, registry: &MonsterRegistry, now_ms: u64) {
        self.sync_ms = now_ms;
        let delta = self.actors.sync_with_jabs(registry, now_ms, &self.hireling_jab.active);
        let emit_decoy_explode = |queue: &mut Vec<UnitCommand>, exploded: &mut BTreeSet<ActorKey>, key: ActorKey, pos: [f32; 2]| {
            if exploded.insert(key) {
                let now = std::time::Instant::now();
                queue.push(UnitCommand::RevealedMissile(Some(MissileView {
                    missile: 328, // missiles.txt `dopplezonexplode` (Range = 25 frames = 1.0s)
                    owner: (1, key.id.0),
                    subtile: [pos[0].round() as i32, pos[1].round() as i32],
                    first_point: None,
                    received: now,
                    expires: now + std::time::Duration::from_secs(1),
                })));
            }
        };
        let emit_firegolem_explode = |queue: &mut Vec<UnitCommand>, exploded: &mut BTreeSet<ActorKey>, key: ActorKey, pos: [f32; 2]| {
            if exploded.insert(key) {
                let now = std::time::Instant::now();
                queue.push(UnitCommand::RevealedMissile(Some(MissileView {
                    missile: 117, // missiles.txt `monstercorpseexplode` (Range = 13 frames = 520 ms)
                    owner: (1, key.id.0),
                    subtile: [pos[0].round() as i32, pos[1].round() as i32],
                    first_point: None,
                    received: now,
                    expires: now + std::time::Duration::from_millis(520),
                })));
            }
        };
        for key in delta.despawned {
            #[cfg(feature = "world")]
            if monster_admission::enabled()
                && let Some(key) = server_key(key.spawn, key.id.0)
            {
                monster_admission::ended(key, "removed_from_feed");
            }
            if let Some(pos) = self.decoys.remove(&key) {
                emit_decoy_explode(&mut self.queue, &mut self.decoy_exploded, key, pos);
                self.decoy_exploded.remove(&key);
            }
            if let Some(pos) = self.firegolems.remove(&key) {
                emit_firegolem_explode(&mut self.queue, &mut self.firegolem_exploded, key, pos);
                self.firegolem_exploded.remove(&key);
            } else {
                self.firegolem_exploded.remove(&key);
            }
            self.undrawable.remove(&key);
            if self.emitted.remove(&key) {
                self.queue.push(UnitCommand::Despawn(key));
            }
        }
        for key in delta.spawned {
            let Some(actor) = self.actors.get(key) else { continue };
            if actor.class.class.0 == 356 || actor.class.id.as_deref() == Some("dopplezon") {
                self.decoys.insert(key, actor.subtile);
                if matches!(actor.mode, d2_gs::monsters::mode::DEATH | d2_gs::monsters::mode::DEAD) {
                    emit_decoy_explode(&mut self.queue, &mut self.decoy_exploded, key, actor.subtile);
                }
            } else if actor.class.class.0 == 292
                || actor.class.id.as_deref().is_some_and(|id| {
                    id.eq_ignore_ascii_case("firegolem") || id.to_ascii_lowercase().starts_with("bonefetish")
                })
            {
                self.firegolems.insert(key, actor.subtile);
                if matches!(actor.mode, d2_gs::monsters::mode::DEATH | d2_gs::monsters::mode::DEAD) {
                    emit_firegolem_explode(&mut self.queue, &mut self.firegolem_exploded, key, actor.subtile);
                }
            }
            if actor.class.entity_path.is_some() {
                self.emitted.insert(key);
                self.queue.push(UnitCommand::Spawn(actor.clone()));
            } else {
                #[cfg(feature = "world")]
                if monster_admission::enabled()
                    && let Some(key) = server_key(key.spawn, key.id.0)
                {
                    monster_admission::ended(key, "no_hd_entity");
                }
                self.undrawable.insert(key);
            }
        }
        for key in delta.changed {
            if let Some(actor) = self.actors.get(key) {
                if actor.class.class.0 == 356 || actor.class.id.as_deref() == Some("dopplezon") {
                    self.decoys.insert(key, actor.subtile);
                    if matches!(actor.mode, d2_gs::monsters::mode::DEATH | d2_gs::monsters::mode::DEAD) {
                        emit_decoy_explode(&mut self.queue, &mut self.decoy_exploded, key, actor.subtile);
                    }
                } else if actor.class.class.0 == 292
                    || actor.class.id.as_deref().is_some_and(|id| {
                        id.eq_ignore_ascii_case("firegolem") || id.to_ascii_lowercase().starts_with("bonefetish")
                    })
                {
                    self.firegolems.insert(key, actor.subtile);
                    if matches!(actor.mode, d2_gs::monsters::mode::DEATH | d2_gs::monsters::mode::DEAD) {
                        emit_firegolem_explode(&mut self.queue, &mut self.firegolem_exploded, key, actor.subtile);
                    }
                }
                if self.emitted.contains(&key) {
                    self.queue.push(UnitCommand::Update(actor.clone()));
                }
            }
        }
        #[cfg(feature = "world")]
        {
            crate::ui::automap_wasm_bridge::publish_live_monsters(&self.actors, now_ms);
            crate::ui::mod_hud_bridge::publish_live_units_raw_and_projected(|| hud_units_raw_and_projected(&self.actors));
        }
    }

    /// The queued commands, oldest first; the queue is empty afterwards.
    pub fn take_commands(&mut self) -> Vec<UnitCommand> {
        std::mem::take(&mut self.queue)
    }

    pub fn identity(&self) -> Option<WorldIdentity> {
        self.identity
    }
    /// The live actors (for `monster_view::snapshot` / `target_view`).
    pub fn actors(&self) -> &ActorSync {
        &self.actors
    }
    /// Live instances whose class has no installed HD entity (not handed to the host).
    pub fn undrawable(&self) -> usize {
        self.undrawable.len()
    }
}

/// Live monsters as raw unprojected snapshots plus HD-projected snapshots (empty projected list before an HD camera exists).
#[cfg(feature = "world")]
fn hud_units_raw_and_projected(actors: &ActorSync) -> (Vec<d2_mod::ui_abi::HudUnitSnapshot>, Vec<d2_mod::ui_abi::HudUnitSnapshot>) {
    use crate::monsters::MonsterRank;
    let rarity = |rank: Option<MonsterRank>| match rank {
        Some(MonsterRank::Normal) | None => 0,
        Some(MonsterRank::Champion) => 1,
        Some(MonsterRank::Unique) => 2,
        Some(MonsterRank::SuperUnique) => 3,
        Some(MonsterRank::Minion) => 4,
    };
    let raw: Vec<d2_mod::ui_abi::HudUnitSnapshot> = actors
        .actors()
        .filter(|a| {
            !(a.class.npc
                || a.class.interact
                || a.class.pet_presence
                || !a.class.killable
                || !a.class.selectable)
        })
        .map(|a| {
            let alive = !a.corpse() && !a.dying() && a.life > 0.0;
            let mut flags = 0;
            if alive {
                flags |= d2_mod::binary::WORLD_UNIT_FLAG_ALIVE;
            }
            if a.corpse() {
                flags |= d2_mod::binary::WORLD_UNIT_FLAG_CORPSE;
            }
            d2_mod::ui_abi::HudUnitSnapshot {
                unit_id: a.key.id.0,
                unit_type: 1,
                class_id: a.class.class.0,
                rarity: rarity(a.instance.rank()),
                flags,
                hp: if alive { (a.life * 128.0).round() as i32 } else { 0 },
                max_hp: 128,
                world_x: a.subtile[0].round() as i32,
                world_y: a.subtile[1].round() as i32,
                screen_x: 0.0,
                screen_y: 0.0,
                hovered: false,
                name: a.title().known().map_or_else(|| a.class.label.clone(), str::to_owned),
            }
        })
        .collect();
    let projected = if let Some(view) = crate::mods::hud_view() {
        let mut units = raw.clone();
        crate::ui::mod_hud_bridge::project_units(&view, &mut units);
        units
    } else {
        Vec::new()
    };
    (raw, projected)
}

#[cfg(feature = "world")]
mod unit_overlay;
#[cfg(feature = "world")]
use crate::wire::unit_overlay_visual::OverlayCommand;
#[cfg(feature = "world")]
pub use unit_overlay::{UnitOverlayWorld, QueuedOverlay};

#[cfg(feature = "world")]
use d2r_render::world_frame::presented_bodies::ReceiptRevision;

/// Supplied at synchronization by the single registry producer. The scene ordinal belongs to the window.
#[cfg(feature = "world")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ActorOverlayReceipt {
    pub(crate) session: u64,
    pub(crate) world: UnitOverlayWorld,
    pub(crate) revision: ReceiptRevision,
}

#[cfg(feature = "world")]
#[derive(Debug, Default)]
struct ActorOverlayEvidence {
    latest: Option<ActorOverlayReceipt>,
    // An incremental synchronization cannot establish the provenance of an unrelated actor mutation.
    needs_reset: bool,
}

#[cfg(feature = "world")]
impl ActorOverlayEvidence {
    fn invalidate_mutations(&mut self, commands: &[UnitCommand]) {
        self.needs_reset |= commands.iter().any(|command| !matches!(command, UnitCommand::Object(_)));
    }

    fn accepts(&self, stamp: ActorOverlayReceipt) -> bool {
        stamp.revision.act == Some(stamp.world.identity.act)
            && self.latest.is_none_or(|last| {
                last.session == stamp.session && last.revision.act_epoch == stamp.revision.act_epoch
                    && last.revision.reducer_tick <= stamp.revision.reducer_tick
            })
    }
}

/// Commands and diagnostic provenance from the same mutex acquisition.
#[cfg(feature = "world")]
pub(crate) struct ActorOverlayFrame {
    pub(crate) units: Vec<UnitCommand>,
    pub(crate) overlays: Vec<OverlayCommand>,
    pub(crate) receipt: Option<ActorOverlayReceipt>,
}

#[derive(Debug, Default)]
struct WorldCommands {
    object_input: crate::world_pointer::ObjectInput,
    units: Vec<UnitCommand>,
    /// Latest emitted actors for the current `WorldIdentity`, replayed as `Spawn`
    /// when a same-act dungeon warp reopens a fresh `WorldScene` (fixes hirelings & summons disappearing
    /// across same-act warps where no `0x03 ActLoaded` or `0x0A Remove` is sent).
    live_world: Option<WorldIdentity>,
    live_actors: std::collections::BTreeMap<ActorKey, ActorInput>,
    /// The latest server object supplies of this world,
    /// replayed with the actors. A same-act warp sends no new 0x51, so the fresh scene had no supply, left the Trap Door
    /// preset unbound and drew it in mode 0 with no pick box. `D2R_REPLAY_LIVE_OBJECTS=0` off.
    live_objects: std::collections::BTreeMap<u64, crate::stash_pick::HostObjectCommand>,
    #[cfg(feature = "world")]
    unit_overlay: unit_overlay::OrderedOverlays,
    #[cfg(feature = "world")]
    actor_evidence: ActorOverlayEvidence,
}

/// [`WorldCommands::live_objects`] replay (`D2R_REPLAY_LIVE_OBJECTS=0` off).
fn replay_live_objects_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_REPLAY_LIVE_OBJECTS").map_or(true, |v| v.trim() != "0"))
}

impl WorldCommands {
    fn take_untracked_units(&mut self) -> Vec<UnitCommand> {
        #[cfg(feature = "world")]
        self.actor_evidence.invalidate_mutations(&self.units);
        std::mem::take(&mut self.units)
    }
}

/// One open scene's lease on its session inbox. Drop invalidates only this exact scene.
#[cfg(feature = "world")]
pub struct UnitOverlayLease {
    inbox: std::sync::Weak<std::sync::Mutex<WorldCommands>>,
    seat: unit_overlay::OverlaySeat,
}

#[cfg(feature = "world")]
impl Drop for UnitOverlayLease {
    fn drop(&mut self) {
        if let Some(inbox) = self.inbox.upgrade() {
            let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
            if inbox.unit_overlay.seat == Some(self.seat) {
                inbox.unit_overlay.suspend();
            }
        }
    }
}

/// Hand-over of queued commands from the game-state thread to the window. The presentation snapshot is
/// latest-wins (`Shared::latest`), so commands must not ride in it: a replaced snapshot would lose a spawn or a
/// despawn. Play appends, the window drains once per frame. Clone the handle for each side.
#[derive(Clone, Debug, Default)]
pub struct CommandInbox(std::sync::Arc<std::sync::Mutex<WorldCommands>>);

#[cfg(feature = "world")]
mod sentries;

impl CommandInbox {
    #[cfg(feature = "world")]
    pub(crate) fn offer_sentry(
        &self, source: &crate::world_pointer::ObjectInput, action: &std::sync::Arc<crate::sentry_observer::ArmedShot>,
    ) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if source.identity() != 0 && source.live() && inbox.object_input == *source {
            if let Some(seat) = inbox.unit_overlay.seat {
                inbox.unit_overlay.sentries.offer(seat, action);
            }
        }
    }
}

impl CommandInbox {
    pub(crate) fn set_object_input(&self, source: &crate::world_pointer::ObjectInput) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if source.live() && inbox.object_input != *source {
            inbox.units.clear();
            inbox.live_world = None;
            inbox.live_actors.clear();
            inbox.live_objects.clear();
            #[cfg(feature = "world")]
            {
                inbox.unit_overlay.suspend();
                inbox.actor_evidence = ActorOverlayEvidence::default();
            }
            inbox.object_input = source.clone();
        }
    }

    /// When `adopt_host` opens a fresh `WorldScene` for the same act/seed
    /// (e.g. same-act dungeon warp like Cold Plains -> Cave Level 1), prepend `UnitCommand::Spawn` for every
    /// currently live actor (hireling, summons, nearby units) not already spawned in the pending queue so
    /// subsequent `Update` commands are never dropped as `"update without a spawn"`.
    #[cfg(feature = "world")]
    pub fn replay_live_world(&self, source: &crate::world_pointer::ObjectInput, identity: WorldIdentity) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let objects_on = replay_live_objects_on();
        if !source.live() || inbox.object_input != *source || inbox.live_world != Some(identity)
            || (inbox.live_actors.is_empty() && (!objects_on || inbox.live_objects.is_empty()))
        {
            return;
        }
        if matches!(inbox.units.first(), Some(UnitCommand::Reset(_))) {
            return;
        }
        let mut replay = Vec::with_capacity(inbox.live_actors.len() + inbox.units.len());
        let mut spawned = std::collections::BTreeSet::new();
        for actor in inbox.live_actors.values() {
            spawned.insert(actor.key);
            replay.push(UnitCommand::Spawn(actor.clone()));
        }
        if objects_on {
            // The server modes stay in the shared `Inputs` (rotated only on an act load); only the supply was missing.
            replay.extend(inbox.live_objects.values().cloned().map(UnitCommand::Object));
            eprintln!("replay: world {identity:?}: {} live actors, {} live object supplies replayed", spawned.len(), inbox.live_objects.len());
        }
        for cmd in std::mem::take(&mut inbox.units) {
            match cmd {
                UnitCommand::Spawn(actor) if spawned.contains(&actor.key) => {
                    replay.push(UnitCommand::Update(actor));
                }
                other => replay.push(other),
            }
        }
        inbox.units = replay;
    }

    #[cfg(not(feature = "world"))]
    pub(crate) fn append_scoped(&self, source: &crate::world_pointer::ObjectInput, commands: Vec<UnitCommand>) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if source.live() && inbox.object_input == *source {
            self.append_units(&mut inbox, commands);
        }
    }

    #[cfg(feature = "world")]
    pub fn drain_scoped(&self, source: &crate::world_pointer::ObjectInput, identity: WorldIdentity) -> Option<Vec<UnitCommand>> {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !source.live() || inbox.object_input != *source
            || matches!(inbox.units.first(), Some(UnitCommand::Reset(next)) if *next != Some(identity))
        {
            return None;
        }
        Some(inbox.take_untracked_units())
    }

    #[cfg(feature = "world")]
    pub(crate) fn set_unit_overlay_world(&self, identity: Option<WorldIdentity>) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inbox.unit_overlay.set_world(identity);
        let mut evidence = ActorOverlayEvidence::default();
        evidence.invalidate_mutations(&inbox.units);
        inbox.actor_evidence = evidence;
    }

    #[cfg(feature = "world")]
    pub(crate) fn unit_overlay_world(&self) -> Option<UnitOverlayWorld> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).unit_overlay.world
    }

    /// The current overlay seat's serial, `None` while no scene holds one.
    #[cfg(feature = "world")]
    pub(crate) fn overlay_seat(&self) -> Option<u64> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).unit_overlay.seat.map(|s| s.serial())
    }

    #[cfg(feature = "world")]
    pub(crate) fn stamp_unit_overlay(&self, command: OverlayCommand) -> Option<QueuedOverlay> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).unit_overlay.seat.map(|seat| QueuedOverlay(seat, command))
    }

    /// Append the actor and overlay subsequences together. An event stamped in an old seat is discarded.
    #[cfg(feature = "world")]
    pub(crate) fn append_scoped_overlays(&self, source: &crate::world_pointer::ObjectInput, commands: Vec<UnitCommand>, overlays: Vec<QueuedOverlay>) {
        self.append_actor_overlay_frame(source, commands, overlays, None);
    }

    /// Supply a stamp even for an empty synchronized batch. Other publishers leave it absent.
    #[cfg(feature = "world")]
    pub(crate) fn append_actor_overlay_frame(
        &self, source: &crate::world_pointer::ObjectInput, commands: Vec<UnitCommand>,
        overlays: Vec<QueuedOverlay>, receipt: Option<ActorOverlayReceipt>,
    ) {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !source.live() || inbox.object_input != *source { return; }
        if let Some(stamp) = receipt.filter(|_| source.identity() != 0) {
            if inbox.unit_overlay.world != Some(stamp.world) || !inbox.actor_evidence.accepts(stamp) {
                return;
            }
            if let Some(target) = commands.iter().rev().find_map(|command| match command {
                UnitCommand::Reset(target) => Some(*target),
                _ => None,
            }) {
                if target != Some(stamp.world.identity) { return; }
                inbox.actor_evidence.needs_reset = false;
            }
            inbox.actor_evidence.latest = Some(stamp);
        } else {
            inbox.actor_evidence.invalidate_mutations(&commands);
        }
        self.append_units(&mut inbox, commands);
        for cue in overlays {
            inbox.unit_overlay.offer(cue);
        }
    }

    /// Atomically take this frame's actor and one-shot subsequences. Return None while the snapshot is stale.
    #[cfg(feature = "world")]
    pub fn drain_scoped_overlay_frame(
        &self, source: &crate::world_pointer::ObjectInput, identity: WorldIdentity, world: Option<UnitOverlayWorld>, drawable: bool,
        lease: &mut Option<UnitOverlayLease>,
    ) -> Option<(Vec<UnitCommand>, Vec<OverlayCommand>)> {
        self.drain_actor_overlay_frame(source, identity, world, drawable, lease)
            .map(|frame| (frame.units, frame.overlays))
    }

    #[cfg(feature = "world")]
    pub(crate) fn drain_actor_overlay_frame(
        &self, source: &crate::world_pointer::ObjectInput, identity: WorldIdentity, world: Option<UnitOverlayWorld>, drawable: bool,
        lease: &mut Option<UnitOverlayLease>,
    ) -> Option<ActorOverlayFrame> {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !source.live() || inbox.object_input != *source
            || matches!(inbox.units.first(), Some(UnitCommand::Reset(next)) if *next != Some(identity))
            || inbox.unit_overlay.world != world || world.is_some_and(|stamp| stamp.identity != identity)
        {
            drop(inbox);
            *lease = None;
            return None;
        }
        let units = std::mem::take(&mut inbox.units);
        let receipt = inbox.actor_evidence.latest.filter(|_| !inbox.actor_evidence.needs_reset);
        if !drawable || world.is_none() {
            drop(inbox);
            *lease = None;
            return Some(ActorOverlayFrame { units, overlays: Vec::new(), receipt });
        }
        let own = std::sync::Arc::downgrade(&self.0);
        let previous = lease.as_ref().filter(|l| l.inbox.ptr_eq(&own)).map(|l| l.seat);
        let (seat, fresh) = inbox.unit_overlay.attach(previous);
        let cues = inbox.unit_overlay.drain(fresh);
        drop(inbox);
        if fresh {
            *lease = Some(UnitOverlayLease { inbox: own, seat });
        }
        Some(ActorOverlayFrame { units, overlays: cues, receipt })
    }

    /// Play side: after [`WorldFeed::sync`], `inbox.append(feed.take_commands())`. A `Reset` drops what the window
    /// has not taken yet (it belongs to the previous world).
    pub fn append(&self, commands: Vec<UnitCommand>) {
        if commands.is_empty() {
            return;
        }
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "world")]
        inbox.actor_evidence.invalidate_mutations(&commands);
        self.append_units(&mut inbox, commands);
    }

    fn append_units(&self, inbox: &mut WorldCommands, commands: Vec<UnitCommand>) {
        let reset = commands.iter().rposition(|c| matches!(c, UnitCommand::Reset(_)));
        if reset.is_some() {
            inbox.units.clear();
        }
        let start = reset.unwrap_or(0);
        for command in &commands[start..] {
            match command {
                UnitCommand::Reset(identity) => {
                    inbox.live_world = *identity;
                    inbox.live_actors.clear();
                    inbox.live_objects.clear();
                }
                UnitCommand::Object((key, Some(object))) => {
                    inbox.live_objects.insert(*key, (*key, Some(object.clone())));
                }
                UnitCommand::Object((key, None)) => {
                    inbox.live_objects.remove(key);
                }
                UnitCommand::Spawn(actor) | UnitCommand::Update(actor) => {
                    inbox.live_actors.insert(actor.key, actor.clone());
                }
                UnitCommand::Despawn(key) => {
                    inbox.live_actors.remove(key);
                }
                _ => {}
            }
        }
        #[cfg(feature = "world")]
        if monster_admission::enabled() {
            for command in &commands[start..] {
                if let UnitCommand::Spawn(actor) = command
                    && let Some(key) = server_key(actor.key.spawn, actor.key.id.0)
                {
                    monster_admission::note(key, monster_admission::Phase::Inbox, "queued", format_args!("point={:?} pending_before_batch={}", actor.subtile, inbox.units.len()));
                }
            }
        }
        inbox.units.extend(commands.into_iter().skip(start));
    }
    /// Takes the ordered commands for the open world. A leading Reset for another world (or leaving the game)
    /// keeps the whole batch queued. The producer can append that batch before the new snapshot reaches the window.
    #[cfg(any(feature = "world", test))]
    pub fn drain_for_world(&self, identity: WorldIdentity) -> Option<Vec<UnitCommand>> {
        let mut inbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(inbox.units.first(), Some(UnitCommand::Reset(next)) if *next != Some(identity)) {
            return None;
        }
        Some(inbox.take_untracked_units())
    }

    #[cfg(test)]
    pub fn drain(&self) -> Vec<UnitCommand> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take_untracked_units()
    }
}

/// The monster kinds (monstats `Id`, HD entity path) levels.txt lets the server spawn in `level_ids`: the
/// `mon1..` columns in Normal, `nmon1..` in Nightmare and Hell, and `umon1..` in every difficulty, each resolved through
/// the installed catalog the units use (so the engine's identity check accepts them). Unresolved names are skipped.
pub fn level_kinds(levels: &str, level_ids: &[i32], difficulty: usize, catalog: &d2r_assets::monster_catalog::MonsterCatalog) -> Vec<(String, String)> {
    let rows: Vec<Vec<&str>> = levels.lines().map(|l| l.trim_end_matches('\r').split('\t').collect()).collect();
    let Some((header, rows)) = rows.split_first() else { return Vec::new() };
    let Some(id_col) = header.iter().position(|c| *c == "Id") else { return Vec::new() };
    let columns = |prefix: &str| -> Vec<usize> {
        header.iter().enumerate()
            .filter(|(_, c)| c.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
            .map(|(i, _)| i).collect()
    };
    let mut wanted = columns(if difficulty == 0 { "mon" } else { "nmon" });
    wanted.extend(columns("umon"));
    let (mut out, mut seen) = (Vec::new(), BTreeSet::new());
    for &level in level_ids {
        let Some(row) = rows.iter().find(|r| r.get(id_col).and_then(|v| v.trim().parse::<i32>().ok()) == Some(level)) else { continue };
        for &i in &wanted {
            let Some(name) = row.get(i).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
            let Some(entry) = catalog.by_id(name) else { continue };
            let Ok(entity) = catalog.entity(entry.class) else { continue };
            if seen.insert(entry.id.clone()) {
                out.push((entry.id.clone(), entity.path));
            }
        }
    }
    out
}

/// [`level_kinds`] of each level of the world `open` names (its open-border plan group, in plan order), from the
/// installed tables.
#[cfg(feature = "world")]
pub fn plan_level_kinds(open: &d2r_render::world_frame::WorldOpenOptions) -> Vec<Vec<(String, String)>> {
    use d2r_map::generation::seed_world::{difficulty_ref, level_refs};
    let Some(files) = d2r_assets::gamefiles::active() else { return Vec::new() };
    let Ok(levels) = files.read("data/global/excel/levels.txt") else { return Vec::new() };
    let Some(catalog) = d2r_assets::monster_catalog::MonsterCatalog::from_active("enUS") else { return Vec::new() };
    let (levels, difficulty) = (String::from_utf8_lossy(&levels), difficulty_ref(&open.difficulty).unwrap_or(0));
    let ids = level_refs(&open.plan_level()).unwrap_or_default();
    ids.iter().map(|&id| level_kinds(&levels, &[id], difficulty, &catalog)).collect()
}

/// Hands the host the monster kinds of each plan level. Kinds load ahead of the hero (`preload`) and leave behind the hero;
/// with that off in the engine every kind of the plan is preloaded at once. Returns every kind of the plan.
#[cfg(feature = "world")]
pub fn supply_plan_kinds(host: &mut d2r_render::world_host::client::WorldScene, open: &d2r_render::world_frame::WorldOpenOptions, preload: bool) -> Vec<(String, String)> {
    let levels = plan_level_kinds(open);
    let mut seen = BTreeSet::new();
    let kinds: Vec<(String, String)> = levels.iter().flatten().filter(|(m, _)| seen.insert(m.clone())).cloned().collect();
    let names = kinds.iter().map(|k| k.0.as_str()).collect::<Vec<_>>();
    if host.set_level_kinds(levels, preload) {
        eprintln!("world move kind preload: plan {} -> {} kinds, loaded near the hero (preload {preload}): {names:?}", open.plan_level(), kinds.len());
    } else if preload {
        let queued = host.preload_kinds(&kinds);
        eprintln!("world move kind preload: plan {} -> {} kinds, {queued} queued or loaded: {names:?}", open.plan_level(), kinds.len());
    }
    kinds
}

#[cfg(all(test, feature = "world"))]
mod actor_receipt_tests {
    use super::*;
    use crate::world_pointer::ObjectInput;
    use d2_gs::monsters::ServerUnitId;

    fn source() -> ObjectInput {
        let mut source = ObjectInput::default();
        source.0 = Some(Default::default());
        source
    }

    fn actor(id: u32) -> UnitCommand {
        UnitCommand::Despawn(ActorKey { id: ServerUnitId(id), spawn: 1 })
    }

    struct Scene {
        inbox: CommandInbox,
        source: ObjectInput,
        world: UnitOverlayWorld,
        lease: Option<UnitOverlayLease>,
    }

    impl Scene {
        fn new() -> Self {
            let inbox = CommandInbox::default();
            let source = source();
            inbox.set_object_input(&source);
            inbox.set_unit_overlay_world(Some(WorldIdentity { act: 1, area: 40, seed: 1 }));
            let world = inbox.unit_overlay_world().unwrap();
            Self { inbox, source, world, lease: None }
        }

        fn stamp(&self, tick: u64) -> ActorOverlayReceipt {
            ActorOverlayReceipt { session: 8, world: self.world, revision: ReceiptRevision {
                act: Some(self.world.identity.act), act_epoch: 3, reducer_tick: tick,
            } }
        }

        fn append(&self, tick: u64, commands: Vec<UnitCommand>) {
            self.inbox.append_actor_overlay_frame(&self.source, commands, vec![], Some(self.stamp(tick)));
        }

        fn drain(&mut self) -> ActorOverlayFrame {
            self.inbox.drain_actor_overlay_frame(&self.source, self.world.identity, Some(self.world), true, &mut self.lease).unwrap()
        }
    }

    #[test]
    fn empty_current_and_coalesced_revisions_are_draw_local() {
        let mut s = Scene::new();
        assert!(s.drain().receipt.is_none());
        s.append(4, vec![]);
        let empty = s.drain();
        assert!(empty.units.is_empty());
        s.append(5, vec![actor(1)]);
        s.append(6, vec![actor(2)]);
        s.append(7, vec![]);
        let object = UnitCommand::Object((17, None));
        s.inbox.append(vec![object.clone()]);
        let cue = s.inbox.stamp_unit_overlay(OverlayCommand::Reset).unwrap();
        s.inbox.append_scoped_overlays(&s.source, vec![], vec![cue]);
        let frame = s.drain();
        assert_eq!(frame.units, vec![actor(1), actor(2), object]);
        assert_eq!(frame.overlays, vec![OverlayCommand::Reset]);
        let stamp = frame.receipt.unwrap();
        assert_eq!((stamp.session, stamp.world, stamp.revision.act, stamp.revision.act_epoch, stamp.revision.reducer_tick),
                   (8, s.world, Some(1), 3, 7));
        assert_eq!(s.drain().receipt.unwrap().revision.reducer_tick, 7);
        assert_eq!(empty.receipt.unwrap().revision.reducer_tick, 4);
    }

    #[test]
    fn stale_source_scope_identity_or_revision_preserves_the_pending_batch() {
        let mut s = Scene::new();
        let previous = s.world;
        s.inbox.set_unit_overlay_world(Some(previous.identity)); // same numeric act and map
        s.world = s.inbox.unit_overlay_world().unwrap();
        assert_ne!(s.world, previous);
        s.append(20, vec![UnitCommand::Reset(Some(s.world.identity)), actor(1)]);
        let other = source();
        let foreign = WorldIdentity { area: 41, ..s.world.identity };
        for (src, identity, world) in [(&other, s.world.identity, s.world), (&s.source, foreign, s.world),
                                       (&s.source, s.world.identity, previous)] {
            assert!(s.inbox.drain_actor_overlay_frame(src, identity, Some(world), true, &mut s.lease).is_none());
        }
        let current = s.stamp(21);
        s.inbox.append_actor_overlay_frame(&other, vec![actor(2)], vec![], Some(current));
        for stale in [ActorOverlayReceipt { world: previous, ..current }, s.stamp(19),
                      ActorOverlayReceipt { session: 9, ..current },
                      ActorOverlayReceipt { revision: ReceiptRevision { act_epoch: 4, ..current.revision }, ..current },
                      ActorOverlayReceipt { revision: ReceiptRevision { act: None, ..current.revision }, ..current }] {
            s.inbox.append_actor_overlay_frame(&s.source, vec![actor(2)], vec![], Some(stale));
        }
        s.append(21, vec![UnitCommand::Reset(Some(foreign)), actor(2)]);
        let frame = s.drain();
        assert_eq!(frame.units, vec![UnitCommand::Reset(Some(s.world.identity)), actor(1)]);
        assert_eq!(frame.receipt.unwrap().revision.reducer_tick, 20);
        s.append(22, vec![actor(3)]);
        s.source.0.as_ref().unwrap().end();
        assert!(s.inbox.drain_actor_overlay_frame(&s.source, s.world.identity, Some(s.world), true, &mut s.lease).is_none());
        s.source = other;
        s.inbox.set_object_input(&s.source);
        let rotated = s.drain();
        assert!(rotated.units.is_empty() && rotated.receipt.is_none());
    }

    #[test]
    fn unstamped_or_discarded_actor_mutations_need_a_new_stamped_baseline() {
        let mut s = Scene::new();
        s.append(1, vec![actor(1)]);
        s.inbox.append_scoped_overlays(&s.source, vec![actor(2)], vec![]);
        s.append(2, vec![]); // cannot certify the unrelated mutation retroactively
        let mixed = s.drain();
        assert_eq!(mixed.units, vec![actor(1), actor(2)]);
        assert!(mixed.receipt.is_none());
        let reset = UnitCommand::Reset(Some(s.world.identity));
        s.append(3, vec![actor(3), reset.clone(), actor(4)]);
        let rebuilt = s.drain();
        assert_eq!(rebuilt.units, vec![reset.clone(), actor(4)]);
        assert_eq!(rebuilt.receipt.unwrap().revision.reducer_tick, 3);
        s.inbox.append(vec![reset.clone()]);
        assert!(s.drain().receipt.is_none());
        for path in 0..3 {
            s.append(4 + path, vec![reset.clone(), actor(5)]);
            let discarded = match path {
                0 => s.inbox.drain_scoped(&s.source, s.world.identity).unwrap(),
                1 => s.inbox.drain_for_world(s.world.identity).unwrap(),
                _ => s.inbox.drain(),
            };
            assert_eq!(discarded, vec![reset.clone(), actor(5)]);
            assert!(s.drain().receipt.is_none());
        }
        s.append(7, vec![reset]);
        assert!(s.drain().receipt.is_some());
        s.inbox.set_unit_overlay_world(Some(s.world.identity));
        s.world = s.inbox.unit_overlay_world().unwrap();
        assert!(s.drain().receipt.is_none());
    }
}

/// The engine unit feed (feature `world`): the inbox's commands as d2r-render
/// `world_frame::WorldUnitCommand`s, for `WorldFrameHost::feed_units` (once per frame, before `frame`).
///
/// - Key: (server id, spawn). The spawn count is the generation, so a reused id is a new engine unit.
/// - Position and walk destination: subtiles through [`ground_hd`]. The engine takes the height from its terrain.
/// - Heading (engine notes "Unit feed"):
///   - **Sent direction.** While the unit is in DEATH or DEAD, the direction the server sent with that mode
///     ([`ActorInput::direction`]) goes out as the supplier facing: `direction_angle(d)` in subtile space (the
///     centre of the classic direction's sector; sector 0 starts on the +x+y diagonal). That is the same angle in
///     HD (x, z), because [`ground_hd`] scales both axes alike. D2R parity is unverified.
///   - **Mode target.** In any other mode except KNOCKBACK, a mode target with a known position
///     ([`ActorInput::aim_direction`]: `0x6B` point, `0x68` / `0x6A` / `0x6C` registry monster or local player) goes
///     out the same way. Compute the direction when the mode packet arrives. Assume an
///     immediate turn and hold that heading. The turn rate and later re-aiming remain unknown.
///   - **Walk.** In WALK or RUN the destination goes out, and the engine faces the unit toward it (classic TOWARD
///     path; HYPOTHESIS for D2R).
///   - **Knockback.** A KNOCKBACK `0x67` destination is the push target, not a heading: it is not sent. The facing
///     the unit had is kept; the classic knockback turn is UNRESOLVED.
///   - **Camp NPC spawn.** Use heading zero for known stationary neutral NPCs until motion or aim.
///   - **Unknown.** A unit with none of these is sent without a facing and keeps the facing it had, or stays held
///     by the engine when it never had one. UNRESOLVED: `0xAC` carries no direction.
///   - **Reuse.** A reused id is a new spawn, so a new engine unit: nothing carries over.
/// - Mode: the monmode row and a restart token. Hireling actions use their entry revision so two entries in the
///   same millisecond stay distinct. Other modes use `mode_started_ms`. The engine times the clip itself.
/// - Parts: `ModelParts::shared`, the registry's one `Arc` per spawn (the renderer's appearance cache keys on it).
/// - Kind: the monstats id and the catalog-resolved HD entity path. The engine loads that exact path on demand,
///   off its frame thread. A class without a resolved entity never produces an engine unit.
/// The `0xAC` umods of each spawned special unit (unique,
/// champion, superunique, minion with mods) go to the engine's enchant visuals (d2r-render `client::enchant`)
/// under the same key as the unit command. The unique flag is the sent one (MONTYPEFLAG_UNIQUE).
#[cfg(feature = "world")]
pub fn host_enchants(commands: &[UnitCommand]) {
    const UMOD_SCARAB: u8 = 20;
    for c in commands {
        let (UnitCommand::Spawn(a) | UnitCommand::Update(a)) = c else { continue };
        let is_scarab = a.class.id.as_deref().is_some_and(|id| id.to_ascii_lowercase().starts_with("scarab"));
        match &a.instance {
            crate::monsters::MonsterInstance::Special { info, .. } => {
                if is_scarab && !info.umods.contains(&UMOD_SCARAB) {
                    let mut umods = info.umods.clone();
                    umods.push(UMOD_SCARAB);
                    d2r_render::world_host::client::enchant::set_unit_enchant(a.key.id.0, a.key.spawn, &umods, info.unique);
                } else {
                    d2r_render::world_host::client::enchant::set_unit_enchant(a.key.id.0, a.key.spawn, &info.umods, info.unique);
                }
            }
            _ if is_scarab => {
                d2r_render::world_host::client::enchant::set_unit_enchant(a.key.id.0, a.key.spawn, &[UMOD_SCARAB], false);
            }
            _ => {}
        }
    }
}

#[cfg(feature = "world")]
fn initial_camp_npc_facing(class: u16, row: &str, entity_path: &str, npc: bool) -> Option<f32> {
    let expected = match class {
        147 => "gheed",
        148 => "akara",
        150 => "kashya",
        152 => "rogue1",
        154 => "charsi",
        _ => return None,
    };
    let entity = entity_path.strip_prefix("data/hd/character/npc/")?.strip_suffix(".json")?;
    if !npc || row != expected || entity != expected {
        return None;
    }

    // Stationary camp NPCs start at heading zero.
    // Use the HD path-heading basis, which differs from the legacy packet angle.
    let [x, _, z] = d2r_render::map_actor::heading_direction(0.);
    Some(z.atan2(x))
}

/// Estimate the initial heading (0..64) because 0xAC carries none. NPCs start at zero.
/// For walking classes (monstats2 `mWL`), seed a repeatable roll with the server id.
/// The original room-local sequence is unavailable, so exact headings are unverified.
/// BaseId 96 uses 7. Classes 351 and 353 use 24 and 40, and 352, 357 and 344 use zero.
/// The adjacent-unit rule for BaseId 301 is unresolved, so keep the initial estimate.
pub fn initial_heading(class: &crate::monsters::MonsterClassView, server_id: u32) -> u8 {
    if class.npc {
        return 0;
    }
    let mut heading = if class.walk_mode {
        // Use the low six bits for one of 64 headings.
        let rolled = u64::from(server_id) * 0x6AC6_90C5 + 666;
        (rolled as u32 & 0x3F) as u8
    } else {
        0
    };
    if class.base_class == Some(96) {
        heading = 7;
    }
    match class.class.0 {
        351 => 24,
        353 => 40,
        352 | 357 | 344 => 0,
        _ => heading,
    }
}

#[cfg(feature = "world")]
pub fn host_commands(commands: Vec<UnitCommand>) -> Vec<d2r_render::world_frame::WorldUnitCommand> {
    use d2r_render::world_frame::{WorldUnit, WorldUnitCommand as C};
    use d2_gs::monsters::{direction_angle, mode};
    // Every drawn Act II hireling Spawn / Update is followed by its Jab ownership (None ends a Jab).
    // Forward server-confirmed monster state flags (freeze/cold/poison) once observed.
    let with_jab = |a: &ActorInput, command: Option<C>| -> Vec<C> {
        let Some(command) = command else { return Vec::new() };
        let mut out = vec![command];
        if a.class.id.as_deref() == Some("act2hire") {
            out.push(C::HirelingJab { server_id: a.key.id.0, generation: a.key.spawn, revision: a.hireling_jab.map(|jab| jab.revision) });
        }
        if let Some(flags) = a.state_flags {
            out.push(C::StateFlags { server_id: a.key.id.0, generation: a.key.spawn, flags });
        }
        if a.rode {
            out.push(C::Mount { server_id: a.key.id.0, generation: a.key.spawn, mount: a.mount });
        }
        if a.had_hireling_anim_rates || a.hireling_anim_rates.is_some() {
            out.push(C::AnimRates {
                server_id: a.key.id.0,
                generation: a.key.spawn,
                attack_rate_pct: a.hireling_anim_rates.map(|r| r.attack_rate_pct),
                cast_rate_pct: a.hireling_anim_rates.map(|r| r.cast_rate_pct),
            });
        }
        // A `0x0C` refresh that is the unit's last change plays the hit overlay of its hit class (the mode stays).
        if let (Some(revision), Some(hit_class)) = (a.hit_refresh, a.hit_class) {
            if revision == a.changed_at {
                out.push(C::HitRefresh { server_id: a.key.id.0, generation: a.key.spawn, revision, hit_class });
            }
        }
        out
    };
    let unit = |a: ActorInput, spawn: bool| {
        let monstats = a.class.id.as_deref()?;
        // Player-clone summons are rendered via
        // `Others` with their owner's equipped gear (`OthersView::decoys`), so skip the monster duplicate here.
        if matches!(monstats, "dopplezon" | "shadowwarrior" | "shadowmaster") {
            return None;
        }
        let entity_path = a.class.entity_path.as_deref()?;
        let walking = matches!(a.mode, mode::WALK | mode::RUN);
        // Each confirmed Act II Jab faces its sampled target.
        let facing = if let Some(jab) = a.hireling_jab {
            jab.direction()
        } else {
            match a.mode {
                mode::DEATH | mode::DEAD => a.direction,
                mode::KNOCKBACK => None,
                // Any walking or running unit with an active travel path or destination
                // faces along its travel vector (`Tracked::facing_of` derives `dz.atan2(dx)` when facing is
                // `None`) instead of holding a stale prior attack/cast `aim_direction` (monster moonwalking).
                mode::WALK | mode::RUN if a.path.is_some() || a.destination.is_some() => None,
                _ => a.aim_direction,
            }
        };
        let facing = facing.map(direction_angle).or_else(|| {
            if spawn && a.mode == mode::NEUTRAL && a.life > 0. && a.path.is_none() && a.destination.is_none() {
                initial_camp_npc_facing(a.class.class.0, monstats, entity_path, a.class.npc)
            } else {
                None
            }
        }).or_else(|| {
            // Every other spawn starts with the classic initial heading (no NoFacing hold, the zip 6
            // "spawning out of nowhere"), in the path-heading basis of the camp NPC heading above.
            spawn.then(|| {
                let [x, _, z] = d2r_render::map_actor::heading_direction(f32::from(initial_heading(&a.class, a.key.id.0)));
                z.atan2(x)
            })
        });
        Some(WorldUnit {
            server_id: a.key.id.0,
            generation: a.key.spawn,
            monstats: monstats.to_owned(),
            entity_path: entity_path.to_owned(),
            // A travelling unit goes from its drawn point toward the path target at the path
            // speed (`monster_motion`; the engine starts it when the update arrives); else it stands at its start
            // point (move: the server point unless the classic client keeps its own, `stand`).
            ground_xz: ground_hd(a.path.map_or_else(|| a.hireling_jab.map_or(a.stand, |jab| jab.root), |p| p.from)),
            destination_xz: a.path.map(|p| p.to).or(a.destination.filter(|_| walking && a.hireling_jab.is_none())).map(ground_hd),
            speed_xz: a.path.map(|p| p.speed * HD_UNITS_PER_SUBTILE),
            facing,
            monmode: a.mode,
            // Summons that dissolve on death leave no corpse in `mode::DEAD`.
            corpse_hidden: a.corpse_presentation.hidden
                || (matches!(
                    monstats,
                    "valkyrie"
                        | "dopplezon"
                        | "necroskeleton"
                        | "necromage"
                        | "bonewall"
                        | "claygolem"
                        | "bloodgolem"
                        | "irongolem"
                        | "firegolem"
                        | "druidhawk"
                        | "spiritwolf"
                        | "fenris"
                        | "druidbear"
                        | "oaksage"
                        | "heartofwolverine"
                        | "spiritofbarbs"
                        | "plaguepoppy"
                        | "cycleoflife"
                        | "vinecreature"
                        | "shadowwarrior"
                        | "shadowmaster"
                        | "hydra1"
                        | "hydra2"
                        | "hydra3"
                ) && a.mode == mode::DEAD),
            mode_token: a.hireling_action_revision.unwrap_or(a.mode_started_ms),
            skill: a.cast.map(|(skill, _)| skill),
            life: a.life,
            hit_class: a.hit_class,
            ghostly_mode: d2r_render::equip::ethereal::unit_see_through_mode(
                a.instance.ghostly() && crate::wire::see_through::enabled(),
                if a.faded && crate::wire::see_through::enabled() { &[159] } else { &[] },
            ),
            parts: a.parts.shared(),
            color_shift: a.color_shift,
            frozen: a.frozen,
            shattered: a.shattered,
        })
    };
    commands
        .into_iter()
        .flat_map(|c| match c {
            UnitCommand::Reset(_) => vec![C::Reset],
            UnitCommand::Despawn(k) => vec![C::Remove { server_id: k.id.0, generation: k.spawn }],
            UnitCommand::Spawn(a) => with_jab(&a, unit(a.clone(), true).map(C::Spawn)),
            UnitCommand::Update(a) => with_jab(&a, unit(a.clone(), false).map(C::Update)),
            UnitCommand::Object(_) | UnitCommand::RevealedMissile(_) => Vec::new(), // other host inputs are split off by the window
        })
        .collect()
}

/// One frame's request to the host.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldFrame {
    pub identity: WorldIdentity,
    /// Camera focus on the ground, HD world (x, z): the player's server subtile through [`ground_hd`]. The host
    /// takes the height from its terrain and builds the original gameplay camera on it (d2r-render `camera`
    /// pose and orthographic volume).
    pub focus_hd: [f32; 2],
    /// Output size in pixels.
    pub size: [u32; 2],
    pub pan: ViewPan,
    /// Commands since the previous frame, oldest first.
    pub commands: Vec<UnitCommand>,
    /// Host time of the frame (ms, the same clock as `ActorInput::mode_started_ms`).
    pub now_ms: u64,
}

impl WorldFrame {
    /// `None` before the server sent the act and placed the player.
    pub fn new(identity: Option<WorldIdentity>, player: Option<Position>, size: [u32; 2], pan: ViewPan, commands: Vec<UnitCommand>, now_ms: u64) -> Option<Self> {
        let p = player?;
        Some(Self { identity: identity?, focus_hd: ground_hd([f32::from(p.x), f32::from(p.y)]), size, pan, commands, now_ms })
    }
}

/// Screen rectangles (output pixels) of the bodies the host drew this frame, by instance.
pub type DrawnBounds = HashMap<ActorKey, Rect>;

/// The world renderer the window calls once per frame, before the HUD, into the frame it presents.
pub trait WorldHost {
    /// Applies `frame.commands` to the host's instances, then draws the world and its instances at their
    /// confirmed positions into `target` (cleared by the host). Returns the drawn bounds of each instance that it
    /// actually drew.
    fn encode(&mut self, frame: &WorldFrame, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) -> DrawnBounds;
}

#[cfg(test)]
mod tests {
    //! Wire fixtures as in `monster_view::tests`, here with no installed catalog, so no class
    //! resolves an entity and nothing reaches the host, and with an installed-shape fake catalog for the drawable
    //! path. Class rows, ids and positions are test values; no command is presented, the tests only read the queue.

    use super::*;
    use d2_gs::monsters::{decode, mode, OP_REMOVE_UNIT, UNIT_MONSTER};

    #[cfg(feature = "world")]
    mod guard_a1;

    #[cfg(feature = "world")]
    mod hireling_actions;

    #[test]
    fn native_warlock_sigils_decode_only_stationary_negotiated_reveals() {
        use d2_gs::d2gs_messages::ServerMessage;
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_MONSTER_STATUS, CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let now = std::time::Instant::now();
        let admit = |m: &d2_gs::d2gs_messages::s2c::Missile, caps| MissileView::from_packet_with_caps(m, now, caps);
        for (ids, levels) in [
            ([699u16, 700, 701], [1u8, 9]),
            ([686, 687, 688], [10, 19]),
            ([702, 703, 704], [20, 255]),
        ] {
            for id in ids {
                for (level, frames) in levels.into_iter().zip([1i16, i16::MAX]) {
                    let mut wire = [0u8; 32];
                    wire[0] = 0x73;
                    wire[5..7].copy_from_slice(&id.to_le_bytes());
                    wire[7..11].copy_from_slice(&5301i32.to_le_bytes());
                    wire[11..15].copy_from_slice(&5443i32.to_le_bytes());
                    wire[23..25].copy_from_slice(&frames.to_le_bytes());
                    wire[26..30].copy_from_slice(&0x80000007u32.to_le_bytes());
                    wire[30] = level;
                    let ServerMessage::Missile(mut m) = ServerMessage::decode(&wire).unwrap()
                        else { panic!("expected 0x73 missile") };
                    for caps in [0, CAP_WARLOCK, ALL_CAPABILITIES & !CAP_WARLOCK, ALL_CAPABILITIES | 32] {
                        assert!(admit(&m, caps).is_none());
                    }
                    for caps in [REQUIRED_CAPABILITIES | CAP_WARLOCK, ALL_CAPABILITIES & !CAP_MONSTER_STATUS, ALL_CAPABILITIES] {
                        let view = admit(&m, caps).unwrap();
                        assert_eq!((view.missile, view.owner), (id, (0, 0x80000007)));
                        assert_eq!((view.subtile, view.first_point), ([5301, 5443], None));
                        assert_eq!(view.received, now);
                        assert_eq!(view.expires - now, std::time::Duration::from_millis(frames as u64 * 40));
                    }
                    // Changing rank cannot relabel a reveal or restart its countdown.
                    let original = admit(&m, ALL_CAPABILITIES);
                    m.level = 0;
                    assert_eq!(admit(&m, ALL_CAPABILITIES), original);
                }
            }
        }
    }

    #[test]
    fn native_warlock_sigils_reject_missing_clock_movement_and_unrelated_ids() {
        use d2_gs::d2gs_messages::s2c::Missile;
        use d2_gs::d2r::ALL_CAPABILITIES;
        let now = std::time::Instant::now();
        let m = Missile { missile: 699, x: 5301, y: 5443, current_frame: 6, ..Default::default() };
        for invalid in [
            Missile { first_x: 1, ..m.clone() }, Missile { first_y: -1, ..m.clone() },
            Missile { x: 0, ..m.clone() }, Missile { y: -1, ..m.clone() },
            Missile { current_frame: 0, ..m.clone() }, Missile { current_frame: -1, ..m.clone() },
        ] {
            assert!(MissileView::from_packet_with_caps(&invalid, now, ALL_CAPABILITIES).is_none());
        }
        for id in [393, 396, 400, 403, 685, 689, 698, 706, 736] {
            let other = Missile { missile: id, ..m.clone() };
            assert!(MissileView::from_packet_with_caps(&other, now, ALL_CAPABILITIES).is_none());
        }
    }

    #[test]
    fn native_warlock_stationary_missile_requires_negotiation_and_remaining_frames() {
        use d2_gs::d2gs_messages::s2c::Missile;
        use d2_gs::d2r::{CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let now = std::time::Instant::now();
        let m = Missile {
            zero_01: 0, missile: 705, x: 5100, y: 5200, first_x: 0, first_y: 0,
            current_frame: 11, unit_type: 0, unit_id: 23, level: 4, pierce: 0,
        };
        let caps = REQUIRED_CAPABILITIES | CAP_WARLOCK;
        let admit = |m: &Missile, bits| MissileView::from_packet_with_caps(m, now, bits);
        for bits in [0, CAP_WARLOCK, REQUIRED_CAPABILITIES, u32::MAX] {
            assert!(admit(&m, bits).is_none());
        }
        let view = admit(&m, caps).unwrap();
        assert_eq!((view.missile, view.owner, view.first_point), (705, (0, 23), None));
        assert_eq!(view.expires - now, std::time::Duration::from_millis(440));
        for invalid in [
            Missile { first_x: 1, ..m.clone() }, Missile { first_y: 1, ..m.clone() },
            Missile { current_frame: 0, ..m.clone() }, Missile { x: 0, ..m.clone() },
            Missile { missile: 736, ..m },
        ] {
            assert!(admit(&invalid, caps).is_none());
        }
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn native_warlock_flight_only_stationary_fire_reveals_reach_the_host() {
        use d2_gs::d2gs_messages::{ServerMessage, s2c::Missile};
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let now = std::time::Instant::now();
        let admit = |m: &Missile, caps| MissileView::from_packet_with_caps(m, now, caps);
        for (id, frames) in [(709u16, 1i16), (709, 50), (716, 1), (716, 11), (716, i16::MAX)] {
            let mut wire = [0u8; 32];
            wire[0] = 0x73;
            wire[5..7].copy_from_slice(&id.to_le_bytes());
            wire[7..11].copy_from_slice(&5100i32.to_le_bytes());
            wire[11..15].copy_from_slice(&5200i32.to_le_bytes());
            wire[23..25].copy_from_slice(&frames.to_le_bytes());
            wire[26..30].copy_from_slice(&0x80000007u32.to_le_bytes());
            let ServerMessage::Missile(m) = ServerMessage::decode(&wire).unwrap()
                else { panic!("expected 0x73 missile") };
            for caps in [0, CAP_WARLOCK, ALL_CAPABILITIES & !CAP_WARLOCK, u32::MAX] {
                assert!(admit(&m, caps).is_none());
            }
            let view = admit(&m, REQUIRED_CAPABILITIES | CAP_WARLOCK).unwrap();
            assert_eq!(view, admit(&m, ALL_CAPABILITIES).unwrap());
            assert_eq!((view.missile, view.owner), (id, (0, 0x80000007)));
            assert_eq!((view.subtile, view.first_point), ([5100, 5200], None));
            assert_eq!(view.received, now);
            assert_eq!(view.expires - now, std::time::Duration::from_millis(frames as u64 * 40));
            for invalid in [
                Missile { first_x: 1, ..m.clone() }, Missile { first_y: -1, ..m.clone() },
                Missile { x: 0, ..m.clone() }, Missile { y: -1, ..m.clone() },
                Missile { current_frame: 0, ..m.clone() }, Missile { current_frame: -1, ..m.clone() },
                Missile { missile: 709, current_frame: 51, ..m.clone() },
            ] {
                assert!(admit(&invalid, ALL_CAPABILITIES).is_none());
            }
        }
        for missile in [689, 690, 692, 695, 696, 697, 706, 707, 708, 711, 712, 713, 714, 715, 720, 722, 730, 736] {
            let m = Missile { missile, x: 100, y: 120, current_frame: 1, ..Default::default() };
            assert!(admit(&m, ALL_CAPABILITIES).is_none(), "{missile}");
        }
    }

    #[test]
    fn firewall_view_entry_keeps_the_wire_owner_and_expires_with_the_world() {
        use d2_gs::d2gs_messages::{ServerMessage, s2c::Missile};
        let m = Missile {
            zero_01: 0, missile: 69, x: 5100, y: 5200, first_x: 0, first_y: 0,
            current_frame: 11, unit_type: 0, unit_id: -1, level: 4, pierce: 0,
        };
        let now = std::time::Instant::now();
        let event = WorldEvent::Message(ServerMessage::Missile(m.clone()));
        let mut feed = WorldFeed::new();
        let world = ClientWorld::new("fixture");
        feed.on_applied_event(&event, &world);
        assert!(feed.take_commands().is_empty());
        feed.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        feed.on_applied_event(&event, &world);
        let commands = feed.take_commands();
        let [UnitCommand::Reset(_), UnitCommand::RevealedMissile(Some(wall))] = &commands[..]
            else { panic!("{commands:?}") };
        assert_eq!(wall.missile, 69);
        assert_eq!(wall.subtile, [5100, 5200]);
        assert_eq!(wall.owner, (0, u32::MAX));
        assert!(wall.expires >= now + std::time::Duration::from_millis(440));
        assert_eq!(MissileView::from_packet(&m, now).unwrap().expires - now, std::time::Duration::from_millis(440));
        assert!(MissileView::from_packet(&Missile { current_frame: 0, ..m.clone() }, now).is_none());
        assert!(MissileView::from_packet(&Missile { missile: 68, first_x: 5100, ..m.clone() }, now).is_none());
        let maker = Missile {
            missile: 68, x: 5267, y: 5713, first_x: 5267, first_y: 5707,
            current_frame: 77, level: 35, ..m.clone()
        };
        let known = MissileView::from_packet(&maker, now).unwrap();
        assert_eq!(known.first_point, Some([5267, 5707]));
        assert_eq!(known.expires - known.received, std::time::Duration::from_millis(3080));
        assert!(MissileView::from_packet(&Missile { first_y: 5613, ..maker.clone() }, now).is_none());
        let maker_event = WorldEvent::Message(ServerMessage::Missile(maker));
        feed.on_applied_event(&maker_event, &world);
        let commands = feed.take_commands();
        let [UnitCommand::RevealedMissile(Some(wall))] = &commands[..] else { panic!("{commands:?}") };
        assert_eq!(wall.missile, 68);
        assert_eq!(wall.first_point, known.first_point);
        for id in [104, 105] {
            let child = Missile { missile: id, current_frame: 17, ..m.clone() };
            let event = WorldEvent::Message(ServerMessage::Missile(child));
            feed.on_applied_event(&event, &world);
            let commands = feed.take_commands();
            let [UnitCommand::RevealedMissile(Some(wall))] = &commands[..]
                else { panic!("{commands:?}") };
            assert_eq!(wall.missile, id);
            assert_eq!(wall.owner, (0, u32::MAX));
            assert!(wall.expires >= now + std::time::Duration::from_millis(680));
        }
        feed.on_applied_event(&event, &world);
        feed.on_applied_event(&WorldEvent::UnloadComplete, &world);
        feed.on_applied_event(&maker_event, &world);
        assert_eq!(feed.take_commands(), [UnitCommand::RevealedMissile(None)]);
        feed.on_event(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 });
        feed.on_applied_event(&event, &world);
        assert_eq!(feed.take_commands().len(), 2);
    }

    const PLAIN: [u8; 14] = [0xAC, 0x44, 0x33, 0x22, 0x11, 0x13, 0x00, 0x88, 0x13, 0xEC, 0x13, 0x80, 0x0E, 0x01];

    fn feed_packet(r: &mut MonsterRegistry, bytes: &[u8]) {
        let (packet, _) = decode(bytes).unwrap().unwrap();
        r.apply(&packet);
    }

    // Replays the normal receive order through world, local movement, foreign tracker and sampled monster aim.
    struct BatchReplay {
        world: ClientWorld,
        lane: crate::play::movement::MovementLane,
        feed: WorldFeed,
        tick: u64,
    }

    impl BatchReplay {
        fn new() -> Self {
            Self { world: ClientWorld::new("Sage"), lane: crate::play::movement::MovementLane::new(None, false, false),
                feed: WorldFeed::new(), tick: 0 }
        }

        fn apply(&mut self, event: WorldEvent) {
            self.world.apply(&event);
            if let Some(p) = crate::play::movement::local_position(&event, self.world.player_id) {
                self.world.position = Some(p);
            }
            self.tick += 1;
            self.lane.observe(&event, self.world.position, self.world.player_id, self.tick);
            self.feed.on_applied_event_at(&event, &self.world, self.tick);
        }

        fn bytes(&mut self, f: &[u8]) {
            let (e, used) = d2_gs::d2gs::decode_world_typed(f).unwrap().unwrap();
            assert_eq!(used, f.len());
            self.apply(e);
        }

        fn assign(&mut self, id: u32, name: &[u8], x: u16, y: u16) {
            self.apply(WorldEvent::PlayerAssigned { id, name: name.to_vec(), class: 1, position: Position { x, y } });
        }

        fn batch(&mut self, rows: &[(u8, u32, u16, u16)]) {
            use d2_gs::movement::{ServerMotion, UnitUpdate};
            self.bytes(&ServerMotion::UnitUpdates(rows.iter().map(|&(unit_type, unit_id, x, y)| {
                UnitUpdate { unit_type, unit_id, position: Position { x, y } }
            }).collect()).encode());
        }

        fn target_local(&mut self) {
            self.bytes(&[d2_gs::monsters::OP_TARGET_ACTION,0x44,0x33,0x22,0x11,10,0,7,0,0,0,0]);
        }

        fn sampled_direction(&mut self) -> Option<u8> {
            self.feed.sync(&self.world.monsters, self.tick);
            self.feed.actors().get(ActorKey { id: d2_gs::monsters::ServerUnitId(0x11223344), spawn: 1 }).unwrap().aim_direction
        }
    }

    #[test]
    fn classic_owner_updates_aim_in_receive_order() {
        let mut r = BatchReplay::new();
        r.assign(7, b"Sage", 4996, 5096);
        r.bytes(&PLAIN); // (5000,5100)
        // Pinned classic selector/writer with fixture player 7 at (5004,5104).
        // Only the first 13 bytes are written. Poison fills the fixture's spare queue space.
        let mut classic = [0xa5; 22];
        classic[..13].copy_from_slice(&[0x16,22,0,1,0,7,0,0,0,0x8c,0x13,0xf0,0x13]);
        for cut in 0..classic.len() {
            assert!(d2_gs::d2gs::decode_world_typed(&classic[..cut]).unwrap().is_none());
        }
        r.bytes(&classic);
        assert_eq!(r.world.position, Some(Position { x: 5004, y: 5104 }));
        assert_eq!(r.lane.view(std::time::Instant::now()).confirmed, Some([5004.,5104.]));
        r.target_local();
        // A later position reaches the feed before publish, after the action already sampled the owner.
        r.batch(&[(0,7,4996,5096)]);
        assert_eq!(r.sampled_direction(), Some(0), "the monster sampled the confirmed local batch before its action");
        r.target_local();
        assert_eq!(r.sampled_direction(), Some(32));
    }

    #[test]
    fn foreign_only_retirement_and_reuse() {
        let mut r = BatchReplay::new();
        r.assign(7, b"Sage", 4996, 5096);
        r.assign(2, b"Other", 88,119);
        r.bytes(&PLAIN);
        // The observer receives all three positions for B in the synthetic Raw/Huffman pair.
        for x in [87,86,85] {
            r.batch(&[(0,2,x,119)]);
            assert_eq!(r.lane.players.units[&2].generation, 1);
            assert_eq!(r.lane.players.units[&2].path.to, [f32::from(x),119.]);
        }
        assert_eq!(r.world.position, Some(Position { x: 4996, y: 5096 }));
        r.target_local();
        assert_eq!(r.sampled_direction(), Some(32));
        r.bytes(&[0x0a,0,2,0,0,0]);
        r.batch(&[(0,2,1,1)]);
        assert!(!r.lane.players.units.contains_key(&2));
        r.assign(2,b"Next",88,119);
        assert_eq!(r.lane.players.units[&2].generation, 2);
        // Synthetic: same numeric GUID under another type, unknown foreign player, duplicate owner and valid peer.
        r.batch(&[(1,7,1,1), (0,99,2,2), (0,7,4996,5096), (0,2,87,119), (0,7,5004,5104)]);
        assert!(!r.lane.players.units.contains_key(&99));
        assert_eq!(r.lane.players.units[&2].generation, 2);
        assert_eq!(r.lane.players.units[&2].path.to,[87.,119.]);
        assert_eq!(r.world.position,Some(Position { x:5004,y:5104 }));
        r.target_local();
        assert_eq!(r.sampled_direction(),Some(0));
        r.apply(WorldEvent::UnloadComplete);
        r.batch(&[(0,2,86,119),(1,7,5004,5104)]);
        assert!(r.world.position.is_none());
        r.target_local();
        assert_eq!(r.sampled_direction(),None);
    }

    #[test]
    fn respects_the_existing_world_placement_boundary() {
        let mut r = BatchReplay::new();
        r.batch(&[(0,7,5004,5104)]);
        assert!(r.world.position.is_none());
        r.bytes(&PLAIN);
        r.target_local();
        assert_eq!(r.sampled_direction(),None);

        r.assign(7,b"Sage",4996,5096);
        r.apply(WorldEvent::UnloadComplete);
        r.target_local();
        assert_eq!(r.sampled_direction(),None);
        // Compatibility control only. A batch has no act/sequence tag. Normal int still knows
        // this session's local GUID, so an explicit new match can place it after an unload.
        r.batch(&[(0,7,5004,5104)]);
        assert_eq!(r.world.position,Some(Position { x:5004,y:5104 }));
        r.target_local();
        assert_eq!(r.sampled_direction(),Some(0));
    }

    #[test]
    fn identity_tokens_and_ground() {
        let e = WorldEvent::ActLoaded { act: 0, area: 2, seed: 0x1234_5678 };
        assert_eq!(WorldIdentity::from_event(&e), Some(WorldIdentity { act: 0, area: 2, seed: 0x1234_5678 }));
        assert_eq!((monmode_token(mode::DEATH), monmode_token(mode::NEUTRAL), monmode_token(mode::DEAD)), (Some("DT"), Some("NU"), Some("DD")));
        assert_eq!((monmode_token(15), monmode_token(16)), (Some("RN"), None));
        assert_eq!(ground_hd([5000., 5100.]), [10_000., 10_200.]);
        // No frame before the act and the player position.
        assert_eq!(WorldFrame::new(None, Some(Position { x: 1, y: 1 }), [1920, 1080], ViewPan::Closed, vec![], 0), None);
        assert_eq!(WorldFrame::new(WorldIdentity::from_event(&e), None, [1920, 1080], ViewPan::Closed, vec![], 0), None);
        let f = WorldFrame::new(WorldIdentity::from_event(&e), Some(Position { x: 5000, y: 5100 }), [1920, 1080], ViewPan::Closed, vec![], 0).unwrap();
        assert_eq!(f.focus_hd, [10_000., 10_200.]);
    }

    #[test]
    fn unresolved_classes_never_reach_the_host() {
        let mut r = MonsterRegistry::new(None);
        let mut w = WorldFeed::new();
        w.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        feed_packet(&mut r, &PLAIN);
        w.sync(&r, 0);
        assert_eq!(w.take_commands(), [UnitCommand::Reset(Some(WorldIdentity { act: 0, area: 2, seed: 7 }))]);
        assert_eq!((w.undrawable(), w.actors().len()), (1, 1));
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        feed_packet(&mut r, &remove);
        w.sync(&r, 10);
        assert!(w.take_commands().is_empty(), "never spawned, so no despawn");
        assert_eq!(w.undrawable(), 0);
    }

    /// Installed-shape catalog with one drawable class (fallen1 at class 19; test values).
    fn catalog_registry() -> MonsterRegistry {
        use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
        use std::collections::HashSet;
        use std::sync::Arc;
        struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
        impl MonsterFiles for Fake {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
            }
            fn contains(&self, rel: &str) -> bool {
                self.1.contains(rel)
            }
        }
        // Test rows for fallen2 and the Act II hireling Jab sequence.
        let monstats = concat!(
            "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tVelocity\n",
            "fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\n",
            "nomodel\t20\tnomodel\tFallen\tnomodel\tFA\t1\n",
            "fallen2\t28\tfallen2\tFallen\tfallen2\tFA\t1\t6\n",
            "act2hire\t338\tact2hire\tHireling\tact2hire\tMH\t1\t7\n",
        );
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, monstats.as_bytes().to_vec());
        files.insert(cat::MONSTATS2, b"Id\tSizeX\nfallen2\t2\nact2hire\t2\n".to_vec());
        files.insert(cat::HD_MONSTERS, br#"{"fallen1":"fallen1","fallen2":"fallen2","act2hire":"act2hire"}"#.to_vec());
        files.insert(cat::STRING_FILES[0], br#"[{"Key":"Fallen","enUS":"Fallen"}]"#.to_vec());
        let exists = ["fallen1", "fallen2", "act2hire"].into_iter()
            .map(|name| cat::entity_path(EntityFolder::Enemy, name)).collect();
        MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))))
    }

    /// The plan levels' kinds by difficulty column, resolved through the catalog, each once.
    #[test]
    fn move_level_kinds_follow_the_difficulty_columns() {
        let registry = catalog_registry();
        let catalog = registry.catalog().unwrap();
        let levels = "Name\tId\tmon1\tmon2\tnmon1\tumon1\tMonLvl\n\
            Rogue Encampment\t1\t\t\t\t\t1\n\
            Blood Moor\t2\tfallen1\tnomodel\tfallen2\tfallen1\t1\n\
            Cold Plains\t3\tfallen2\tunknown\t\tact2hire\t2\n";
        let normal = level_kinds(levels, &[1, 2, 3], 0, catalog);
        assert_eq!(normal.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["fallen1", "fallen2", "act2hire"]);
        assert!(normal.iter().all(|(m, path)| path.ends_with(&format!("/{m}.json"))));
        let hell = level_kinds(levels, &[2], 2, catalog);
        assert_eq!(hell.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["fallen2", "fallen1"]);
        assert!(level_kinds(levels, &[9], 0, catalog).is_empty());
    }

    // Server packet bodies for the hireling Jab sequence. The synthetic player assignment
    // shares the hireling's numeric GUID. The hireling leaves and returns before the cast.
    const LOCAL_JAB: &str = "4c01010000000a001901350000000000";
    const HIRELING_384: &str = "ac0100000052014c1621148019910220980000001800000000";
    // Monster 2 at (5624, 5169), with the owner omitted or explicitly set to player 7.
    const REMOTE_UNOWNED: &str = "ac020000005201f8153114800e01";
    const REMOTE_OWNED: &str = "ac020000005201f81531148016210000007800000000";
    const REMOTE_JAB: &str = "4c01020000000a001901350000000000";

    fn hireling_pet(added: bool, owner: u32, pet: u32) -> WorldEvent {
        use d2_gs::hirelings::{PetPacket, PET_TYPE_HIREABLE};
        WorldEvent::Pet(PetPacket::Update { added, pet_type: PET_TYPE_HIREABLE, monster_class: 338, owner, pet })
    }

    fn jab_packet(replay: &mut BatchReplay, hex: &str) {
        let body: Vec<_> = (0..hex.len()).step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap()).collect();
        replay.bytes(&body);
    }

    fn jab_replay() -> (BatchReplay, ActorKey) {
        use d2_gs::monsters::ServerUnitId;
        let mut replay = BatchReplay::new();
        replay.world.monsters = catalog_registry();
        replay.assign(1, b"Sage", 5625, 5170);
        for body in [
            "ac010000005201611564128019910220980000001800000000", // Hireling assignment
            "8107520101000000010000004137b2300c040000", // Pet ownership
            "0a0101000000", // Hireling removal
            HIRELING_384,
            "0a0201000000", // Object removal
            "ac350000001c00fc153b148013216800000000", // Target assignment
            "683500000000fc153b14000100000001000d4b0005", // Target movement
        ] {
            jab_packet(&mut replay, body);
        }
        replay.tick = 99;
        jab_packet(&mut replay, "680100000018fc153314013500000001000d4b0005"); // Hireling movement
        replay.feed.sync(&replay.world.monsters, replay.tick);
        replay.feed.take_commands();
        (replay, ActorKey { id: ServerUnitId(1), spawn: 2 })
    }

    #[test]
    fn hireling_jab_038_holds_same_generation_through_target_death_and_stops() {
        use d2_gs::monsters::{Life128, ServerUnitId};
        let (mut replay, key) = jab_replay();
        let cast_ms = replay.tick + 565;
        let walking = replay.feed.actors().get(key).unwrap().clone();
        let path = walking.path.expect("retained chase");
        let root = path.at(cast_ms);
        assert_ne!(root, walking.subtile);
        let caster = replay.world.monsters.get(key.id).unwrap();
        let confirmed = (caster.position, caster.mode, caster.life, caster.hit_class, caster.velocity_percent);
        let registry_revision = replay.world.monsters.revision();

        replay.tick = cast_ms - 1;
        jab_packet(&mut replay, LOCAL_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(registry_revision, replay.world.monsters.revision());
        let caster = replay.world.monsters.get(key.id).unwrap();
        assert_eq!((caster.position, caster.mode, caster.life, caster.hit_class, caster.velocity_percent), confirmed);
        let update: Vec<_> = replay.feed.take_commands().into_iter()
            .filter(|command| matches!(command, UnitCommand::Update(actor) if actor.key == key)).collect();
        let [UnitCommand::Update(actor)] = update.as_slice() else { panic!("expected one keyed Jab update: {update:?}") };
        let jab = actor.hireling_jab.expect("ordinary Jab");
        assert_eq!((actor.key, actor.mode, actor.path, actor.drawn(cast_ms)), (key, mode::RUN, None, root));
        assert_eq!((jab.revision, jab.target, jab.target_position),
            (1, ActorKey { id: ServerUnitId(53), spawn: 1 }, Position { x: 5628, y: 5179 }));
        #[cfg(feature = "world")]
        {
            use d2r_render::world_frame::WorldUnitCommand;
            let commands = host_commands(update);
            let [WorldUnitCommand::Update(unit), WorldUnitCommand::HirelingJab { server_id: 1, generation: 2, revision: Some(1) }] =
                commands.as_slice() else { panic!("expected one host update and its Jab: {commands:?}") };
            assert_eq!((unit.server_id, unit.generation), (1, 2));
            assert_eq!((unit.ground_xz, unit.destination_xz, unit.speed_xz), (ground_hd(root), None, None));
        }

        replay.tick = cast_ms + 201;
        jab_packet(&mut replay, "693500000008fd1536142823"); // Target death
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(replay.world.monsters.get(ServerUnitId(53)).unwrap().mode, mode::DEATH);
        assert_eq!(replay.feed.actors().get(key).unwrap().hireling_jab, Some(jab));
        assert_eq!(replay.feed.actors().get(key).unwrap().drawn(replay.tick), root);
        assert!(replay.feed.take_commands().iter().all(|c| !matches!(c, UnitCommand::Update(a) if a.key == key)));

        replay.tick = cast_ms + 525;
        jab_packet(&mut replay, "6d01000000fd15371480"); // Hireling stop
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let caster = replay.world.monsters.get(key.id).unwrap();
        assert_eq!((caster.mode, caster.position, caster.life), (mode::NEUTRAL, Position { x: 5629, y: 5175 }, Life128(128)));
        let actor = replay.feed.actors().get(key).unwrap();
        // The 0x6D lies within the classic arrival threshold of the drawn root (`monster_motion::keeps`).
        assert_eq!((actor.hireling_jab, actor.mode, actor.path, actor.drawn(replay.tick)), (None, mode::NEUTRAL, None, root));
    }

    #[test]
    fn hireling_jab_remote_and_local_publish_and_restart_independently() {
        use d2_gs::monsters::ServerUnitId;
        let (mut replay, local) = jab_replay();
        let remote = ActorKey { id: ServerUnitId(2), spawn: 1 };
        jab_packet(&mut replay, "6d35000000fc153b1480"); // Stop target travel before checking the update queue.
        jab_packet(&mut replay, REMOTE_UNOWNED);
        replay.apply(hireling_pet(true, 7, 2));
        replay.feed.sync(&replay.world.monsters, replay.tick);
        replay.feed.take_commands();
        let registry_revision = replay.world.monsters.revision();

        jab_packet(&mut replay, LOCAL_JAB);
        jab_packet(&mut replay, REMOTE_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(registry_revision, replay.world.monsters.revision());
        let jab = |r: &BatchReplay, key| r.feed.actors().get(key).unwrap().hireling_jab;
        let own = jab(&replay, local).unwrap();
        let other = jab(&replay, remote).unwrap();
        assert_eq!((own.owner, other.owner, other.root), (1, 7, [5624., 5169.]));
        assert_ne!(own.root, other.root);
        assert_eq!(own.target, other.target);
        let updates = replay.feed.take_commands();
        let [UnitCommand::Update(a), UnitCommand::Update(b)] = updates.as_slice() else { panic!("{updates:?}") };
        assert_eq!((a.key, b.key), (local, remote));
        #[cfg(feature = "world")]
        {
            use d2r_render::world_frame::WorldUnitCommand as C;
            let commands = host_commands(updates);
            let [C::Update(_), C::HirelingJab { server_id: 1, generation: 2, revision: Some(first) },
                C::Update(unit), C::HirelingJab { server_id: 2, generation: 1, revision: Some(second) }] = commands.as_slice()
                else { panic!("{commands:?}") };
            assert_eq!((*first, *second), (own.revision, other.revision));
            assert_eq!((unit.ground_xz, unit.destination_xz, unit.speed_xz), (ground_hd(other.root), None, None));
            assert_eq!(unit.facing, other.direction().map(d2_gs::monsters::direction_angle));
        }

        jab_packet(&mut replay, REMOTE_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let recast = jab(&replay, remote).unwrap();
        assert_eq!((recast.revision, recast.root), (other.revision + 1, other.root));
        assert_eq!(jab(&replay, local), Some(own));
        assert!(matches!(replay.feed.take_commands().as_slice(), [UnitCommand::Update(a)] if a.key == remote));
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(replay.feed.take_commands().is_empty());

        // A roster change alone ends the old owner's cast. The new owner needs a fresh cast.
        replay.apply(hireling_pet(true, 8, 2));
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(registry_revision, replay.world.monsters.revision());
        assert_eq!((jab(&replay, local), jab(&replay, remote)), (Some(own), None));
        assert!(matches!(replay.feed.take_commands().as_slice(), [UnitCommand::Update(a)] if a.key == remote && a.hireling_jab.is_none()));
        jab_packet(&mut replay, REMOTE_JAB);
        jab_packet(&mut replay, "6d01000000fd15371480");
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(jab(&replay, local).is_none());
        assert_eq!(jab(&replay, remote).unwrap().owner, 8);
        jab_packet(&mut replay, LOCAL_JAB);
        jab_packet(&mut replay, "6d02000000f815311480");
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(jab(&replay, local).is_some());
        assert!(jab(&replay, remote).is_none());

        jab_packet(&mut replay, REMOTE_JAB);
        let local_before_warp = jab(&replay, local);
        replay.apply(WorldEvent::Position { unit_type: UNIT_MONSTER, id: 2, position: Position { x: 5632, y: 5176 } });
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(jab(&replay, local), local_before_warp);
        assert_eq!(jab(&replay, remote).is_none(), crate::monster_view::merc_teleport_place_on());
        assert_eq!(replay.feed.actors().get(remote).unwrap().drawn(replay.tick), [5632., 5176.]);
    }

    #[test]
    fn hireling_jab_remote_reveal_requires_consistent_owner_and_current_spawn() {
        use d2_gs::monsters::ServerUnitId;
        let (mut replay, local) = jab_replay();
        jab_packet(&mut replay, LOCAL_JAB);
        let own = replay.feed.hireling_jab.active[&local];
        jab_packet(&mut replay, REMOTE_UNOWNED);
        jab_packet(&mut replay, REMOTE_JAB);
        assert_eq!(replay.feed.hireling_jab.active.len(), 1, "class alone is insufficient");

        let remote = ActorKey { id: ServerUnitId(2), spawn: 2 };
        jab_packet(&mut replay, REMOTE_OWNED);
        jab_packet(&mut replay, REMOTE_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let first = replay.feed.actors().get(remote).unwrap().hireling_jab.unwrap();
        assert_eq!(first.owner, 7);
        jab_packet(&mut replay, "ac030000005201f81531148016210000007800000000"); // Same owner in two reveals.
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(!replay.feed.hireling_jab.active.contains_key(&remote));
        jab_packet(&mut replay, "0a0103000000");
        jab_packet(&mut replay, REMOTE_JAB);
        let confirmed = replay.feed.hireling_jab.active[&remote];
        replay.apply(hireling_pet(true, 7, 2));
        assert_eq!(replay.feed.hireling_jab.active[&remote], confirmed);
        replay.apply(hireling_pet(true, 7, 3));
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(!replay.feed.hireling_jab.active.contains_key(&remote), "ambiguous owner");
        replay.apply(hireling_pet(false, 7, 3));
        replay.apply(hireling_pet(true, 8, 2));
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(!replay.feed.hireling_jab.active.contains_key(&remote), "conflicting owner");
        replay.apply(hireling_pet(false, 8, 2));
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(!replay.feed.hireling_jab.active.contains_key(&remote), "removal retires the reveal");

        replay.apply(hireling_pet(true, 7, 2));
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(replay.feed.hireling_jab.active.contains_key(&remote));
        jab_packet(&mut replay, "0a0102000000");
        jab_packet(&mut replay, REMOTE_JAB);
        jab_packet(&mut replay, REMOTE_OWNED);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let replacement = ActorKey { spawn: 3, ..remote };
        assert!(replay.feed.actors().get(remote).is_none());
        assert!(replay.feed.actors().get(replacement).unwrap().hireling_jab.is_none());
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(replay.feed.hireling_jab.active[&replacement].revision > confirmed.revision);
        jab_packet(&mut replay, "690200000008f81531142823");
        jab_packet(&mut replay, REMOTE_JAB);
        assert!(!replay.feed.hireling_jab.active.contains_key(&replacement), "dead caster");
        assert_eq!(replay.feed.hireling_jab.active[&local], own);
    }

    #[test]
    fn hireling_jab_rejects_invalid_targets_and_keeps_the_sample_until_recast() {
        use d2_gs::monsters::ServerUnitId;
        let (mut replay, _) = jab_replay();
        let remote = ActorKey { id: ServerUnitId(2), spawn: 1 };
        jab_packet(&mut replay, REMOTE_OWNED);
        for frame in [
            "4c01020000000a001901020000000000", // self
            "4c01020000000a001900350000000000", // player with the target's numeric id
            "4c01020000000a001901ff0000000000", // missing monster
        ] {
            jab_packet(&mut replay, frame);
            assert!(replay.feed.hireling_jab.active.is_empty());
        }
        jab_packet(&mut replay, REMOTE_JAB);
        let first = replay.feed.hireling_jab.active[&remote];
        jab_packet(&mut replay, "693500000008fd1536142823");
        jab_packet(&mut replay, REMOTE_JAB);
        assert_eq!(replay.feed.hireling_jab.active[&remote], first, "dead target cannot restart Jab");
        jab_packet(&mut replay, "0a0135000000");
        jab_packet(&mut replay, "ac350000001c00fd1536148013216800000000");
        assert_eq!(replay.feed.hireling_jab.active[&remote], first, "target reuse cannot redirect a held Jab");
        jab_packet(&mut replay, REMOTE_JAB);
        let second = replay.feed.hireling_jab.active[&remote];
        assert_eq!(second.target, ActorKey { spawn: 2, ..first.target });
        assert_eq!(second.target_position, Position { x: 5629, y: 5174 });
        assert_eq!(second.revision, first.revision + 1);
    }

    #[test]
    fn hireling_jab_packet_and_lifecycle_controls() {
        let (mut replay, key) = jab_replay();
        let pet = hireling_pet;
        for frame in [
            "9901010000000a001901350000000000", // queued 0x99
            "4d01010000000a00000019fc153b140000", // point 0x4D
            "4c00010000000a001901350000000000", // player type with the caster's GUID
            "4c01010000000a001902350000000000", // wrong target type
            "4c01010000000b001901350000000000", // wrong skill
            "4c01010000000a001901ff0000000000", // absent target
        ] {
            jab_packet(&mut replay, frame);
        }
        assert!(replay.feed.hireling_jab.active.is_empty());
        replay.apply(pet(true, 1, 99));
        jab_packet(&mut replay, LOCAL_JAB);
        assert!(replay.feed.hireling_jab.active.is_empty(), "ambiguous local pet");
        replay.apply(pet(false, 1, 99));
        replay.apply(pet(false, 1, 1));
        replay.apply(pet(true, 7, 1));
        jab_packet(&mut replay, LOCAL_JAB);
        assert!(replay.feed.hireling_jab.active.is_empty(), "roster owner conflicts with the spawn owner");
        replay.apply(pet(false, 7, 1));
        replay.apply(pet(true, 1, 1));

        let same_origin = Position { x: 5628, y: 5171 };
        assert_ne!(replay.feed.actors().get(key).unwrap().drawn(replay.tick), [5628., 5171.]);
        replay.apply(WorldEvent::Position { unit_type: UNIT_MONSTER, id: 1, position: same_origin });
        jab_packet(&mut replay, LOCAL_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let first = replay.feed.actors().get(key).unwrap().hireling_jab.unwrap();
        assert_eq!(first.root, [5628., 5171.], "same-coordinate placement fences out the old drawn path");
        replay.feed.take_commands();
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(replay.feed.take_commands().is_empty(), "a repeated publish cannot restart Jab");
        jab_packet(&mut replay, LOCAL_JAB);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let second = replay.feed.actors().get(key).unwrap().hireling_jab.unwrap();
        assert_eq!((second.revision, second.root), (first.revision + 1, first.root));
        replay.apply(WorldEvent::Position { unit_type: UNIT_MONSTER, id: 1, position: Position { x: 5631, y: 5175 } });
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let placed = replay.feed.actors().get(key).unwrap();
        // Under the merc rule (`D2R_MERC_TELEPORT_PLACE`, ZIP 44) a 0x15 placement during
        // the Jab ends it (stale root); with the rule off the Jab continues from the placed point.
        let held = (!crate::monster_view::merc_teleport_place_on()).then_some(second.revision);
        assert_eq!((placed.subtile, placed.drawn(replay.tick), placed.hireling_jab.map(|jab| jab.revision)),
            ([5631., 5175.], [5631., 5175.], held));
        let revision = replay.world.monsters.revision();
        replay.apply(pet(false, 1, 1));
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert_eq!(replay.world.monsters.revision(), revision);
        assert!(replay.feed.actors().get(key).unwrap().hireling_jab.is_none());

        replay.apply(pet(true, 1, 1));
        jab_packet(&mut replay, LOCAL_JAB);
        jab_packet(&mut replay, "6d01000000fd15371480");
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(replay.feed.actors().get(key).unwrap().hireling_jab.is_none(), "neutral in the same drain");

        jab_packet(&mut replay, LOCAL_JAB);
        jab_packet(&mut replay, "0a0201000000");
        assert!(replay.feed.hireling_jab.active.contains_key(&key), "unrelated typed removal");
        jab_packet(&mut replay, "0a0101000000");
        jab_packet(&mut replay, LOCAL_JAB); // before the replacement is visible
        jab_packet(&mut replay, HIRELING_384);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let replacement = ActorKey { spawn: 3, ..key };
        assert!(replay.feed.actors().get(key).is_none());
        assert!(replay.feed.actors().get(replacement).unwrap().hireling_jab.is_none());

        jab_packet(&mut replay, LOCAL_JAB);
        assert!(replay.feed.hireling_jab.active.contains_key(&replacement));
        jab_packet(&mut replay, "ac010000001c004c1621148013216800000000");
        jab_packet(&mut replay, LOCAL_JAB);
        assert!(replay.feed.hireling_jab.active.is_empty(), "same-ID actor has the wrong class");
        jab_packet(&mut replay, HIRELING_384);
        jab_packet(&mut replay, LOCAL_JAB);
        assert_eq!(replay.feed.hireling_jab.active.len(), 1);
        replay.apply(WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 });
        assert!(replay.feed.hireling_jab.active.is_empty());
        for frame in ["ac350000001c00fc153b148013216800000000", HIRELING_384, LOCAL_JAB] {
            jab_packet(&mut replay, frame);
        }
        assert_eq!(replay.feed.hireling_jab.active.len(), 1);
        replay.feed.clear();
        assert!(replay.feed.hireling_jab.active.is_empty());
        assert_eq!(replay.feed.take_commands(), [UnitCommand::Reset(None)]);
    }

    #[cfg(feature = "world")]
    #[test]
    fn hireling_chase_follows_reaim_while_ordinary_walk_keeps_its_speed() {
        use d2r_render::world_frame::WorldUnitCommand;
        let (mut replay, key) = jab_replay();
        let walker = replay.feed.actors().get(key).unwrap().clone();
        let before = walker.path.unwrap();
        let unit = |input| {
            let mut commands = host_commands(vec![UnitCommand::Update(input)]);
            assert_eq!(commands.len(), 2);
            assert!(matches!(commands.pop(), Some(WorldUnitCommand::HirelingJab { revision: None, .. })));
            let Some(WorldUnitCommand::Update(unit)) = commands.pop() else { panic!("expected an update") };
            unit
        };
        let point = crate::monster_motion::MonsterPath { chase: None, ..before };
        let walk = unit(ActorInput { path: Some(point), ..walker.clone() });
        assert_eq!((walk.ground_xz, walk.destination_xz, walk.speed_xz),
            (ground_hd(point.from), Some(ground_hd(point.to)), Some(point.speed * HD_UNITS_PER_SUBTILE)));

        replay.tick += 100;
        replay.apply(WorldEvent::Position { unit_type: UNIT_MONSTER, id: 53, position: Position { x: 5628, y: 5150 } });
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let reaimed = replay.feed.actors().get(key).unwrap().clone();
        let reversed = reaimed.path.unwrap();
        assert!(reversed.to[1] < reversed.from[1]);
        assert_eq!(reversed.speed, before.speed);
        let chase = unit(reaimed);
        assert_eq!((chase.facing, chase.destination_xz, chase.speed_xz),
            (None, Some(ground_hd(reversed.to)), walk.speed_xz));
    }

    #[cfg(feature = "world")]
    #[test]
    fn hireling_basic_attack_020_keeps_its_confirmed_owner_and_pose() {
        use d2r_render::map_external_units::ExternalUnits;
        use d2r_render::map_units::UnitMode;
        use d2r_render::world_frame::{KindReady, WorldUnitCommand, WorldUnits};
        use d2_gs::monsters::{Life128, ServerUnitId};

        let mut replay = BatchReplay::new();
        replay.world.monsters = catalog_registry();
        replay.assign(1, b"Sage", 5712, 5169);
        for body in [
            "ac010000005201611564128019110120980000001800000000", // Hireling assignment
            "810752010100000001000000e9f64c65ff030000",         // Pet ownership
            "0a0101000000",                                     // Hireling removal
            "ac0100000052014c1608148019110120980000001800000000", // Hireling return
            "ac100000002b000c1637148012d1c0100200",             // Target assignment
            "6c100000000a00010000000010163414",                 // Other monster targets the player
            "6d010000001016311480",                             // Hireling stop
        ] {
            jab_packet(&mut replay, body);
        }
        let key = ActorKey { id: ServerUnitId(1), spawn: 2 };
        assert_eq!(replay.world.player_id, Some(1));
        assert_eq!(replay.world.pets.local_hireling(1).unwrap().entry.pet, key.id.0);
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let mut host = WorldUnits::default();
        host.apply(host_commands(replay.feed.take_commands()), 0.);

        jab_packet(&mut replay, "6c010000000a01100000000010163114"); // The hireling targets the other monster
        replay.feed.sync(&replay.world.monsters, replay.tick);
        let caster = replay.world.monsters.get(key.id).unwrap();
        let other = replay.world.monsters.get(ServerUnitId(16)).unwrap();
        assert_eq!((caster.spawn, caster.mode, caster.position, caster.life, caster.hit_class),
            (key.spawn, mode::ATTACK1, Position { x: 5648, y: 5169 }, Life128(128), None));
        assert_eq!((other.spawn, other.mode, other.life), (1, mode::ATTACK1, Life128(128)));
        let commands = host_commands(replay.feed.take_commands());
        let [WorldUnitCommand::Update(unit), WorldUnitCommand::HirelingJab { revision: None, .. }] = commands.as_slice()
            else { panic!("{commands:?}") };
        assert_eq!((unit.server_id, unit.generation, unit.monmode), (key.id.0, key.spawn, mode::ATTACK1));
        assert!(unit.facing.is_some(), "attack has a sampled monster target");
        assert_eq!(unit.destination_xz, None);
        let host_key = unit.key().unwrap();
        assert!(host.apply(commands, 1.).hits.is_empty());
        let mut staged = ExternalUnits::default();
        let ready = |_: &str, _: &str| KindReady::Ready;
        let floor = |_: f32, _: f32| Some(5.);
        host.stage(1.125, &ready, &floor, &mut staged);
        let drawn = staged.get(host_key).unwrap();
        assert_eq!((drawn.mode, drawn.clip_t, drawn.pos), (UnitMode::Attack1, 0.125, [11296., 5., 10338.]));

        jab_packet(&mut replay, "691000000008000000002853"); // Target death
        replay.feed.sync(&replay.world.monsters, replay.tick);
        assert!(matches!(replay.world.monsters.get(ServerUnitId(16)).unwrap().mode, mode::DEATH));
        assert_eq!(replay.feed.actors().get(key).unwrap().mode, mode::ATTACK1);
        assert!(replay.feed.take_commands().iter().all(|c| !matches!(c, UnitCommand::Update(a) if a.key == key)));

        jab_packet(&mut replay, "6d010000001016311480"); // The hireling returns to neutral
        replay.feed.sync(&replay.world.monsters, replay.tick);
        host.apply(host_commands(replay.feed.take_commands()), 1.525);
        host.stage(1.625, &ready, &floor, &mut staged);
        assert_eq!(staged.get(host_key).unwrap().mode, UnitMode::Neutral);
    }


    #[test]
    fn drawable_instances_spawn_update_and_despawn_in_order() {
        use d2_gs::monsters::{ServerUnitId, OP_STOP};
        let mut r = catalog_registry();
        let mut w = WorldFeed::new();
        let world = WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 };
        w.on_event(&world);
        feed_packet(&mut r, &PLAIN); // class 19: drawable
        let mut nomodel = PLAIN;
        nomodel[1] = 0x45; // another server id
        nomodel[5] = 20; // class 20: no HD entity
        feed_packet(&mut r, &nomodel);
        w.sync(&r, 0);
        let a = ActorKey { id: ServerUnitId(0x1122_3344), spawn: 1 };
        let c = w.take_commands();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], UnitCommand::Reset(WorldIdentity::from_event(&world)));
        let UnitCommand::Spawn(s) = &c[1] else { panic!("spawn expected") };
        assert_eq!((s.key, s.class.entity_path.as_deref(), s.mode), (a, Some("data/hd/character/enemy/fallen1.json"), mode::NEUTRAL));
        assert_eq!(w.undrawable(), 1);

        // 0x6D stop at half life: one update; then the removal: one despawn. Commands queue until taken.
        let mut stop = vec![OP_STOP];
        stop.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        stop.extend_from_slice(&[0x89, 0x13, 0xEC, 0x13, 64]);
        feed_packet(&mut r, &stop);
        w.sync(&r, 40);
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        feed_packet(&mut r, &remove);
        w.sync(&r, 80);
        let c = w.take_commands();
        assert!(matches!(&c[..], [UnitCommand::Update(u), UnitCommand::Despawn(k)] if u.key == a && u.life == 0.5 && u.subtile == [5001., 5100.] && *k == a));
    }

    #[cfg(feature = "world")]
    #[test]
    fn native_summit_assignments_reach_the_host_and_retire() {
        use d2r_assets::monster_catalog::MonsterCatalog;
        use d2r_render::world_frame::WorldUnitCommand as C;
        d2r_assets::gamefiles::require();
        let catalog = std::sync::Arc::new(MonsterCatalog::from_active("enUS").unwrap());
        let kinds = ["colossal1", "colossal2", "colossal3", "colbarbwhirl", "colbarbthrow", "colbarbfrenzy"];
        // Each order is a replay of confirmed modes. Only a removal retires an actor.
        for order in [[0u32, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut registry = MonsterRegistry::new(Some(catalog.clone()));
            let mut feed = WorldFeed::new();
            feed.on_event(&WorldEvent::ActLoaded { act: 4, area: 137, seed: 7 });
            for (i, _) in kinds.iter().enumerate() {
                let mut frame = PLAIN;
                frame[1..5].copy_from_slice(&(100 + i as u32).to_le_bytes());
                frame[5..7].copy_from_slice(&(745 + i as u16).to_le_bytes());
                feed_packet(&mut registry, &frame);
            }
            feed.sync(&registry, 0);
            let spawns = host_commands(feed.take_commands());
            for (i, id) in kinds.into_iter().enumerate() {
                assert!(spawns.iter().any(|c| matches!(c, C::Spawn(u) if u.server_id == 100 + i as u32
                    && u.monstats == id && u.entity_path == format!("data/hd/character/enemy/{id}.json"))), "{id}");
            }
            for (i, index) in order.into_iter().enumerate() {
                let mut death = vec![d2_gs::monsters::OP_ACTION];
                death.extend((100 + index).to_le_bytes());
                death.extend([8, 0x88, 0x13, 0xEC, 0x13, 16, 0]);
                feed_packet(&mut registry, &death);
                feed.sync(&registry, (i as u64 + 1) * 40);
                let commands = host_commands(feed.take_commands());
                assert!(commands.iter().any(|c| matches!(c, C::Update(u) if u.server_id == 100 + index && u.monmode == mode::DEATH)));
                assert_eq!(feed.actors().len(), 6);
            }
            for guid in 100u32..106 {
                let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
                remove.extend(guid.to_le_bytes());
                feed_packet(&mut registry, &remove);
            }
            feed.sync(&registry, 160);
            let retired = host_commands(feed.take_commands());
            for guid in 100..106 {
                assert!(retired.contains(&C::Remove { server_id: guid, generation: 1 }));
            }
            assert!(feed.actors().is_empty());

            // Reuse the last defeated actor's id with a different confirmed class.
            // Neither the old death mode nor the old model may survive removal.
            let guid = 100 + order[2];
            let mut replacement = PLAIN;
            replacement[1..5].copy_from_slice(&guid.to_le_bytes());
            replacement[5..7].copy_from_slice(&748u16.to_le_bytes());
            feed_packet(&mut registry, &replacement);
            feed.sync(&registry, 200);
            let fresh = host_commands(feed.take_commands());
            let [C::Spawn(unit)] = fresh.as_slice() else { panic!("expected one new spawn: {fresh:?}") };
            assert_eq!((unit.server_id, unit.generation, unit.monmode), (guid, 2, mode::NEUTRAL));
            assert_eq!(unit.monstats, "colbarbwhirl");
            assert_eq!(unit.entity_path, "data/hd/character/enemy/colbarbwhirl.json");
            assert_eq!(feed.actors().len(), 1);
            feed.sync(&registry, 240);
            assert!(host_commands(feed.take_commands()).is_empty(), "unchanged assignment");
        }
    }

    /// Authored lifecycle inputs only. Death is not removal, and a fresh assignment is required for reuse.
    #[cfg(feature = "world")]
    #[test]
    fn native_summit_same_class_reassignment_after_death_can_die_again() {
        use d2r_assets::monster_catalog::MonsterCatalog;
        use d2r_render::world_frame::WorldUnitCommand as C;

        d2r_assets::gamefiles::require();
        let catalog = std::sync::Arc::new(MonsterCatalog::from_active("enUS").unwrap());
        for (class, name) in [
            (745u16, "colossal1"), (746, "colossal2"), (747, "colossal3"),
            (748, "colbarbwhirl"), (749, "colbarbthrow"), (750, "colbarbfrenzy"),
        ] {
            let mut registry = MonsterRegistry::new(Some(catalog.clone()));
            let mut feed = WorldFeed::new();
            feed.on_event(&WorldEvent::ActLoaded { act: 4, area: 137, seed: 7 });
            let id = 100u32;
            let mut assignment = PLAIN;
            assignment[1..5].copy_from_slice(&id.to_le_bytes());
            assignment[5..7].copy_from_slice(&class.to_le_bytes());
            let mut death = vec![d2_gs::monsters::OP_ACTION];
            death.extend(id.to_le_bytes());
            death.extend([8, 0x88, 0x13, 0xEC, 0x13, 16, 0]);
            let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
            remove.extend(id.to_le_bytes());

            feed_packet(&mut registry, &assignment);
            feed.sync(&registry, 0);
            let first = host_commands(feed.take_commands());
            assert!(matches!(first.as_slice(), [C::Reset, C::Spawn(u)]
                if u.server_id == id && u.generation == 1 && u.monstats == name && u.monmode == mode::NEUTRAL), "{first:?}");

            for generation in 1u32..=2 {
                let now = u64::from(generation) * 120;
                feed_packet(&mut registry, &death);
                feed.sync(&registry, now);
                let died = host_commands(feed.take_commands());
                assert!(matches!(died.as_slice(), [C::Update(u)]
                    if u.server_id == id && u.generation == generation && u.monmode == mode::DEATH), "{name}: {died:?}");
                feed.sync(&registry, now + 40);
                assert!(host_commands(feed.take_commands()).is_empty());
                assert_eq!(feed.actors().len(), 1, "{name}: death alone does not retire the actor");

                // No intervening sync between removal and the next assignment of the same class and id.
                feed_packet(&mut registry, &remove);
                if generation == 1 {
                    feed_packet(&mut registry, &assignment);
                }
                feed.sync(&registry, now + 80);
                let commands = host_commands(feed.take_commands());
                let (retired, rest) = commands.split_first().expect("explicit removal");
                assert_eq!(retired, &C::Remove { server_id: id, generation });
                if generation == 1 {
                    let [C::Spawn(u)] = rest else { panic!("{name}: {commands:?}") };
                    assert_eq!((u.server_id, u.generation, u.monmode, u.life), (id, 2, mode::NEUTRAL, 1.0));
                    assert_eq!(u.monstats, name);
                    assert_eq!(u.entity_path, format!("data/hd/character/enemy/{name}.json"));
                    assert_eq!(feed.actors().len(), 1);
                } else {
                    assert!(rest.is_empty() && feed.actors().is_empty());
                }
            }
        }
    }

    /// The engine half of the same fixture: generation = spawn, HD ground, monmode row and restart token, Remove.
    #[cfg(feature = "world")]
    #[test]
    fn host_commands_carry_the_generation_and_the_supplier_state() {
        use d2r_render::world_frame::WorldUnitCommand as C;
        use d2_gs::monsters::OP_STOP;
        let mut r = catalog_registry();
        let mut w = WorldFeed::new();
        w.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        feed_packet(&mut r, &PLAIN);
        w.sync(&r, 0);
        let mut stop = vec![OP_STOP];
        stop.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        stop.extend_from_slice(&[0x89, 0x13, 0xEC, 0x13, 64]);
        feed_packet(&mut r, &stop);
        w.sync(&r, 40);
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        feed_packet(&mut r, &remove);
        w.sync(&r, 80);
        let c = host_commands(w.take_commands());
        assert_eq!(c.len(), 4);
        assert_eq!(c[0], C::Reset);
        let C::Spawn(s) = &c[1] else { panic!("spawn expected") };
        assert_eq!(s.entity_path, "data/hd/character/enemy/fallen1.json");
        // The classic initial heading 0 (the fixture class has no walk mode).
        assert_eq!((s.server_id, s.generation, s.monstats.as_str(), s.ground_xz, s.monmode, s.facing), (0x1122_3344, 1, "fallen1", ground_hd([5000., 5100.]), mode::NEUTRAL, Some(std::f32::consts::FRAC_PI_4)));
        let C::Update(u) = &c[2] else { panic!("update expected") };
        // The 0x6D one subtile off a NEUTRAL unit keeps the drawn point (classic arrival threshold).
        assert_eq!((u.generation, u.ground_xz, u.life, u.destination_xz), (1, ground_hd([5000., 5100.]), 0.5, None));
        assert_eq!(c[3], C::Remove { server_id: 0x1122_3344, generation: 1 });
    }

    /// A monster cast's skill reaches the engine unit (`skill`); a second cast of the same skill restarts
    /// the mode (a new token); a plain mode message clears the skill.
    #[cfg(feature = "world")]
    #[test]
    fn sq_cast_skill_reaches_the_host_command_and_restarts_per_cast() {
        use d2r_render::world_frame::WorldUnitCommand as C;
        use d2_gs::monsters::{Aim, ServerUnitId, OP_STOP};
        let mut r = catalog_registry();
        let mut w = WorldFeed::new();
        w.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        feed_packet(&mut r, &PLAIN);
        w.sync(&r, 0);
        let id = ServerUnitId(0x1122_3344);
        let at = Aim::Point(d2_gs::d2gs::Position { x: 5003, y: 5100 });
        r.apply_cast(id, at, 181);
        w.sync(&r, 40);
        r.apply_cast(id, at, 181);
        w.sync(&r, 80);
        let mut stop = vec![OP_STOP];
        stop.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        stop.extend_from_slice(&[0x89, 0x13, 0xEC, 0x13, 64]);
        feed_packet(&mut r, &stop);
        w.sync(&r, 120);
        let c = host_commands(w.take_commands());
        let updates: Vec<_> = c.iter().filter_map(|c| match c { C::Update(u) => Some(u), _ => None }).collect();
        assert_eq!(updates.len(), 3, "{c:?}");
        let cast_mode = crate::monster_skill_modes::cast_mode(Some("fallen1"), 181);
        assert_eq!((updates[0].monmode, updates[0].skill, updates[0].mode_token), (cast_mode, Some(181), 40));
        assert_eq!((updates[1].monmode, updates[1].skill, updates[1].mode_token), (cast_mode, Some(181), 80), "a new cast restarts");
        assert_eq!((updates[2].monmode, updates[2].skill), (mode::NEUTRAL, None), "a plain mode message clears the skill");
    }

    #[cfg(feature = "world")]
    #[test]
    fn stock_ghostly_assignment_reaches_the_external_draw_input_per_spawn() {
        use d2r_render::equip::ethereal::mode_visibility;
        use d2r_render::world_frame::{
            external_units::{ExternalUnits, external_key}, server_key, KindReady, WorldUnits,
        };
        use d2_gs::monsters::{decode_assign_bits, encode_assign_bits, MonsterClassId, UniqueInfo, OP_MOVE};

        let assignment = |id: u32, ghostly: bool, umods: Vec<u8>| {
            let class = MonsterClassId(19);
            let mut bits = decode_assign_bits(class, &PLAIN[13..], None);
            bits.unique = Some(UniqueInfo { champion: true, ghostly, umods, ..Default::default() });
            let mut frame = PLAIN[..13].to_vec();
            frame[1..5].copy_from_slice(&id.to_le_bytes());
            frame.extend(encode_assign_bits(class, &bits, None).unwrap());
            frame[12] = frame.len() as u8;
            frame
        };
        let walk = |id: u32| {
            let mut frame = vec![OP_MOVE];
            frame.extend(id.to_le_bytes());
            frame.extend([1, 0x92, 0x13, 0xEC, 0x13, 4, 0, 0, 0, 0, 14]);
            frame
        };
        let mut registry = catalog_registry();
        let mut feed = WorldFeed::new();
        feed.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        let mut units = WorldUnits::default();
        let mut drawn = ExternalUnits::default();
        let inbox = CommandInbox::default();
        let mut publish = |registry: &MonsterRegistry, feed: &mut WorldFeed, tick| {
            feed.sync(registry, tick);
            inbox.append(feed.take_commands());
            let time = tick as f64 / 1000.;
            units.apply(host_commands(inbox.drain()), time);
            units.stage(time, &|_, _| KindReady::Ready, &|_, _| Some(0.), &mut drawn);
            drawn.render_units(|u, id, _| (external_key(id).unwrap(), u.ghostly_mode))
        };
        let ghost = 7;
        let ordinary = 8;
        // Monumod.txt 36 is `ghostly` (installed table), so a champion with umod 36 and no 0xAC ghostly bit is
        // a Ghostly champion too (`MonsterInstance::ghostly`). The ordinary champion carries 37 (`fanatic`).
        let umod_ghost = 9;
        let key = |generation, id| server_key(generation, id).unwrap();
        let requested = (std::env::var("D2R_CLIENT_SEE_THROUGH").as_deref() != Ok("0")).then_some(1);
        assert_eq!(mode_visibility(1), Some(0.5));

        feed_packet(&mut registry, &assignment(ghost, true, vec![]));
        feed_packet(&mut registry, &assignment(ordinary, false, vec![37]));
        feed_packet(&mut registry, &assignment(umod_ghost, false, vec![36]));
        // Drawn from the assignment, with the classic initial heading.
        assert_eq!(publish(&registry, &mut feed, 0), [(key(1, ghost), requested), (key(1, ordinary), None), (key(1, umod_ghost), requested)]);
        for id in [ghost, ordinary, umod_ghost] {
            feed_packet(&mut registry, &walk(id));
        }
        assert_eq!(publish(&registry, &mut feed, 10), [(key(1, ghost), requested), (key(1, ordinary), None), (key(1, umod_ghost), requested)]);

        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend(ghost.to_le_bytes());
        feed_packet(&mut registry, &remove);
        assert_eq!(publish(&registry, &mut feed, 20), [(key(1, ordinary), None), (key(1, umod_ghost), requested)]);
        feed_packet(&mut registry, &assignment(ghost, false, vec![37]));
        feed_packet(&mut registry, &walk(ghost));
        assert_eq!(publish(&registry, &mut feed, 30), [(key(1, ordinary), None), (key(1, umod_ghost), requested), (key(2, ghost), None)]);
        feed.on_event(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 });
        assert!(publish(&catalog_registry(), &mut feed, 40).is_empty());
    }

    /// Authored packets from the writer layouts (no capture): the heading the engine receives through one spawn's
    /// life and a reuse of its id.
    #[cfg(feature = "world")]
    #[test]
    fn host_headings_come_only_from_a_sent_direction_or_a_walk() {
        use d2r_render::world_frame::WorldUnitCommand as C;
        use d2_gs::monsters::{direction_angle, OP_ACTION, OP_ACTION_AT, OP_MOVE, OP_TARGET_ACTION};
        let id = 0x1122_3344u32.to_le_bytes();
        let packet = |op: u8, action: u8, x: u16, y: u16, tail: &[u8]| {
            let mut p = vec![op];
            p.extend_from_slice(&id);
            p.push(action);
            p.extend_from_slice(&x.to_le_bytes());
            p.extend_from_slice(&y.to_le_bytes());
            p.extend_from_slice(tail);
            p
        };
        let mut r = catalog_registry();
        let mut w = WorldFeed::new();
        w.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        let mut out = vec![];
        let mut step = |r: &mut MonsterRegistry, w: &mut WorldFeed, bytes: Vec<Vec<u8>>, now: u64| {
            for b in &bytes {
                feed_packet(r, b);
            }
            w.sync(r, now);
            out.extend(host_commands(w.take_commands()));
        };
        // 0xAC: no direction on the wire.
        step(&mut r, &mut w, vec![PLAIN.to_vec()], 0);
        // Knockback 0x67 (action 20): the push target is not a heading.
        step(&mut r, &mut w, vec![packet(OP_MOVE, 20, 4998, 5100, &[3, 0, 0, 0, 0, 100])], 10);
        // Walk 0x67 (action 1): the destination goes out.
        step(&mut r, &mut w, vec![packet(OP_MOVE, 1, 5010, 5100, &[4, 0, 0, 0, 0, 14])], 20);
        // 0x6B A1 (action 11) at point (5013, 5103) from (5010, 5100): +x+y, classic direction 0.
        step(&mut r, &mut w, vec![packet(OP_ACTION_AT, 11, 5013, 5103, &[0, 0, 0x92, 0x13, 0xEC, 0x13])], 22);
        // 0x6A BL (action 18) on the local player at (5006, 5096): -x-y, classic direction 32.
        w.set_player(Some(77), Some(Position { x: 5006, y: 5096 }));
        let mut block = vec![OP_TARGET_ACTION];
        block.extend_from_slice(&id);
        block.extend_from_slice(&[18, 0, 77, 0, 0, 0, 0]);
        step(&mut r, &mut w, vec![block], 24);
        // DEATH 0x69 (action 8) with direction 16.
        step(&mut r, &mut w, vec![packet(OP_ACTION, 8, 5005, 5100, &[16, 0])], 30);
        // The server removes the unit and reuses its id: a new spawn without the old heading.
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&id);
        step(&mut r, &mut w, vec![remove, PLAIN.to_vec()], 40);

        let units: Vec<_> = out
            .iter()
            .filter_map(|c| match c {
                C::Spawn(u) | C::Update(u) => Some((u.generation, u.monmode, u.destination_xz, u.facing)),
                _ => None,
            })
            .collect();
        assert_eq!(units.len(), 7, "{out:?}");
        let initial = Some(std::f32::consts::FRAC_PI_4); // Classic initial heading 0 (no walk mode)
        assert_eq!(units[0], (1, mode::NEUTRAL, None, initial), "assigned: the classic initial heading");
        assert_eq!(units[1], (1, mode::KNOCKBACK, None, None), "knockback: no heading from the push target");
        assert_eq!(units[2], (1, mode::WALK, Some(ground_hd([5010., 5100.])), None), "walk: destination");
        assert_eq!(units[3], (1, mode::ATTACK1, None, Some(direction_angle(0))), "at-point attack: toward the point");
        assert_eq!(units[4], (1, mode::BLOCK, None, Some(direction_angle(32))), "targeted block: toward the player");
        assert_eq!(units[5], (1, mode::DEATH, None, Some(direction_angle(16))), "death: the sent direction 16");
        assert_eq!(units[6], (2, mode::NEUTRAL, None, initial), "reused id: nothing inherited");
        assert!(out.contains(&C::Remove { server_id: 0x1122_3344, generation: 1 }));
    }

    /// A confirmed targeted action gives a stationary spawn its first usable heading through the ordinary
    /// event producer and engine stage. The fixture uses writer-layout packets and a synthetic ready kind.
    #[cfg(feature = "world")]
    #[test]
    fn stationary_spawn_stages_on_its_confirmed_targeted_action() {
        use crate::npc_pick::TownNpcList;
        use crate::stash_pick::StashBinding;
        use crate::world_pointer::PointerProducer;
        use d2r_render::world_frame::{
            KindReady, UnitHeld, WorldUnits, external_units::ExternalUnits, server_key,
        };
        use d2_gs::monsters::{OP_TARGET_ACTION, OP_UNIT_LIFE, direction_angle};
        use std::sync::Arc;

        let facing_actor = 0x1122_3344_u32;
        let actor_position = ground_hd([5000., 5100.]);
        let player = 77;
        let mut world = ClientWorld::new("Sage");
        world.monsters = catalog_registry();
        let inbox = CommandInbox::default();
        let mut pointer = PointerProducer::new(HashMap::new(), StashBinding::new(None), Some(inbox.clone()));
        let town = Arc::new(TownNpcList::default());
        let mut units = WorldUnits::default();
        let mut drawn = ExternalUnits::default();
        let stage = |units: &WorldUnits, drawn: &mut ExternalUnits| {
            units.stage(1., &|_, _| KindReady::Ready, &|_, _| Some(0.), drawn)
        };
        let event = |bytes: &[u8]| WorldEvent::Monster(decode(bytes).unwrap().unwrap().0);
        let submit = |world: &mut ClientWorld, pointer: &mut PointerProducer, event: WorldEvent| {
            world.apply(&event);
            pointer.on_event(&event, world);
        };
        let actor_key = server_key(1, facing_actor).unwrap();

        submit(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        submit(&mut world, &mut pointer, WorldEvent::PlayerAssigned {
            id: player, class: 1, name: b"Sage".to_vec(), position: Position { x: 4996, y: 5096 },
        });
        submit(&mut world, &mut pointer, event(&PLAIN));
        pointer.publish(&world, &town, 0);
        assert_eq!(units.apply(host_commands(inbox.drain()), 0.).spawned, 1);
        // Drawn from its assignment with the classic initial heading (no NoFacing hold).
        assert_eq!(stage(&units, &mut drawn).drawn, 1);
        assert_eq!(drawn.get(actor_key).unwrap().facing, Some(std::f32::consts::FRAC_PI_4));

        // A1 on the local player, with zero mode data. A later player correction in the same
        // publish batch lies on the opposite diagonal and must not replace the sampled heading.
        let attack = [OP_TARGET_ACTION, 0x44, 0x33, 0x22, 0x11, 10, 0, 77, 0, 0, 0, 0];
        submit(&mut world, &mut pointer, event(&attack));
        submit(&mut world, &mut pointer, WorldEvent::Position {
            unit_type: 0, id: player, position: Position { x: 5004, y: 5104 },
        });
        pointer.publish(&world, &town, 10);
        assert_eq!(units.apply(host_commands(inbox.drain()), 0.01).updated, 1);
        assert_eq!(stage(&units, &mut drawn).drawn, 1);
        let actor = drawn.get(actor_key).unwrap();
        assert_eq!(actor.pos, [actor_position[0], 0., actor_position[1]]);
        assert_eq!(actor.facing, Some(direction_angle(32)));

        let life = [OP_UNIT_LIFE, UNIT_MONSTER, 0x44, 0x33, 0x22, 0x11, 90];
        submit(&mut world, &mut pointer, event(&life));
        pointer.publish(&world, &town, 20);
        units.apply(host_commands(inbox.drain()), 0.02);
        assert_eq!(stage(&units, &mut drawn).drawn, 1);
        assert_eq!(drawn.get(actor_key).unwrap().facing, Some(direction_angle(32)));

        submit(&mut world, &mut pointer, event(&attack));
        pointer.publish(&world, &town, 30);
        units.apply(host_commands(inbox.drain()), 0.03);
        assert_eq!(stage(&units, &mut drawn).drawn, 1);
        assert_eq!(drawn.get(actor_key).unwrap().facing, Some(direction_angle(0)));

        // The next act reuses the id. An attack on the player before a fresh placement has no
        // target position for this act, and the previous instance's displayed heading must retire.
        submit(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 });
        submit(&mut world, &mut pointer, event(&PLAIN));
        submit(&mut world, &mut pointer, event(&attack));
        pointer.publish(&world, &town, 40);
        units.apply(host_commands(inbox.drain()), 0.04);
        // The new instance is drawn with its own initial heading; the previous displayed heading retired.
        assert_eq!(stage(&units, &mut drawn).drawn, 1);
        assert_eq!(drawn.iter().map(|(_, u)| u.facing).collect::<Vec<_>>(), [Some(std::f32::consts::FRAC_PI_4)]);
    }

    #[test]
    fn act_change_resets_and_drops_stale_commands() {
        let mut w = WorldFeed::new();
        w.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
        w.queue.push(UnitCommand::Despawn(ActorKey { id: d2_gs::monsters::ServerUnitId(1), spawn: 1 }));
        w.on_event(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 9 });
        assert_eq!(w.take_commands(), [UnitCommand::Reset(Some(WorldIdentity { act: 1, area: 40, seed: 9 }))]);
        w.clear();
        assert_eq!(w.take_commands(), [UnitCommand::Reset(None)]);
        assert_eq!(w.identity(), None);
    }

    #[test]
    fn inbox_keeps_commands_until_drained_and_resets_drop_stale_ones() {
        let k = |n| ActorKey { id: d2_gs::monsters::ServerUnitId(n), spawn: 1 };
        let window = CommandInbox::default();
        let play = window.clone();
        play.append(vec![UnitCommand::Despawn(k(1))]);
        play.append(vec![UnitCommand::Despawn(k(2))]); // a second publish before the window drew: both kept
        assert_eq!(window.drain(), [UnitCommand::Despawn(k(1)), UnitCommand::Despawn(k(2))]);
        assert!(window.drain().is_empty());
        play.append(vec![UnitCommand::Despawn(k(3))]);
        play.append(vec![UnitCommand::Despawn(k(4)), UnitCommand::Reset(None), UnitCommand::Despawn(k(5))]);
        assert_eq!(window.drain(), [UnitCommand::Reset(None), UnitCommand::Despawn(k(5))]);
    }

    #[cfg(feature = "world")]
    #[test]
    fn hud_units_include_combat_monsters_and_exclude_dummy_classes() {
        use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
        use std::collections::HashSet;
        use std::sync::Arc;

        struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
        impl MonsterFiles for Fake {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
            }
            fn contains(&self, rel: &str) -> bool {
                self.1.contains(rel)
            }
        }

        let monstats = concat!(
            "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tkillable\n",
            "combat_mob\t19\tcombat_mob\tCombatKey\tcombat_mob\tFA\t1\t1\n",
            "dummy_light\t20\tdummy_light\tDummyKey\tdummy_light\tFA\t1\t0\n",
            "immortal_mob\t21\timmortal_mob\tImmortalKey\timmortal_mob\tFA\t1\t0\n",
            "unselectable_mob\t22\tunselectable_mob\tUnselectableKey\tunselectable_mob\tFA\t1\t1\n",
        );
        let monstats2 = concat!(
            "Id\tisSel\tnoSel\n",
            "combat_mob\t1\t\n",
            "dummy_light\t\t\n",
            "immortal_mob\t1\t0\n",
            "unselectable_mob\t1\t1\n",
        );
        let files = HashMap::from([
            (cat::MONSTATS, monstats.as_bytes().to_vec()),
            (cat::MONSTATS2, monstats2.as_bytes().to_vec()),
            (cat::STRING_FILES[0], br#"[{"Key":"CombatKey","enUS":"Combat Mob"},{"Key":"DummyKey","enUS":"Dummy Light"},{"Key":"ImmortalKey","enUS":"Immortal Mob"},{"Key":"UnselectableKey","enUS":"Unselectable Mob"}]"#.to_vec()),
        ]);
        let exists = ["combat_mob", "dummy_light", "immortal_mob", "unselectable_mob"]
            .into_iter()
            .map(|name| cat::entity_path(EntityFolder::Enemy, name))
            .collect();
        let catalog = Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE));
        let mut registry = MonsterRegistry::new(Some(catalog));

        let assign = |id: u32, class: u16| {
            let mut pkt = vec![0xAC];
            pkt.extend_from_slice(&id.to_le_bytes());
            pkt.extend_from_slice(&class.to_le_bytes());
            pkt.extend_from_slice(&5000u16.to_le_bytes());
            pkt.extend_from_slice(&5100u16.to_le_bytes());
            pkt.extend_from_slice(&[128, 14, 1]);
            pkt
        };
        for (id, class) in [(1, 19), (2, 20), (3, 21), (4, 22)] {
            feed_packet(&mut registry, &assign(id, class));
        }

        let combat_class = registry.class(d2_gs::monsters::MonsterClassId(19));
        let dummy_class = registry.class(d2_gs::monsters::MonsterClassId(20));
        assert!((combat_class.killable, combat_class.selectable) == (true, true));
        assert!((dummy_class.killable, dummy_class.selectable) == (false, false));

        let mut actors = ActorSync::new();
        actors.sync(&registry, 0);
        let (raw, _) = hud_units_raw_and_projected(&actors);
        assert_eq!(raw.iter().map(|u| (u.unit_id, u.class_id, u.name.as_str())).collect::<Vec<_>>(), [(1, 19, "Combat Mob")]);
    }
}
