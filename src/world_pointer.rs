//! world_pointer: the host side of the ordinary world pointer for server units. It turns the
//! bounds the world frame host drew this frame into the window's pick candidates
//! ([`crate::presentation::WorldPicks`]), and it gives the stash object click the same single pick and the same
//! live re-check that the town NPC click already has.
//!
//! # One pointer path (joined 2026-11-27)
//!
//! The window's applied world click path is presentation-client's: `WorldPicks` -> `npc_menu::talk_target` (the
//! shared `stash_pick::pick_world`) -> `Action::InteractNpc { npc: ActorKey }`. In play, collide's
//! `npc_pick::interact_target` re-checks the exact identity before `NpcMenuSession::interact` writes client 0x13.
//! This module adds no second NPC click. It only:
//! 1. **builds the candidates** ([`world_picks`]) from [`PointerSnapshot`] (game state: live actors with monstats2
//!    selection, the stash binding's eligible object) and the drawn bounds of one host frame ([`DrawnWorld`]), with
//!    the existing gameplay camera (`monster_view::GameplayView`);
//! 2. gives the stash click from the same candidates ([`operate_target`]). The window asks the stash owner with the
//!    exact `stash_pick::ObjectKey`, and play re-checks it ([`object_target`]) before `StashGuard::open` writes client
//!    0x13 (unit type 2);
//! 3. gives the held-interaction check ([`HeldInteraction`]). Play applies it to both clicks, after the identity
//!    check.
//!
//! # Verified identity, matching frame
//!
//! - **Identity.**
//!   - A monster candidate is keyed by the renderer's instance key (`monster_view::ActorKey`: id plus registry
//!     spawn). Only a key that collide's `Snapshot::town_npcs` lists can ask for a menu, and play re-checks it
//!     against the registry as it is now.
//!   - The stash candidate is keyed by `stash_pick::ObjectKey` (GUID plus binding generation), and play re-checks it
//!     through `StashBinding::open_request`.
//!   - A removed, respawned or next-act unit therefore never matches.
//! - **Frame.**
//!   - Monsters require real draws. A hidden door needs both an eligible live assignment and the host's
//!     deliberate-hide projection from this frame. Nothing is offered on an unresolved pan.
//!   - The window must build `WorldPicks` right after that frame's encode and use it only for presses of that frame
//!     (window hook). A `WorldPicks` of an earlier frame, or of a snapshot published without a frame, is not a
//!     drawn frame.
//!
//! # Producer (bestiaryreuse, 2026-11-27)
//!
//! - [`PointerProducer`] is play's one game-state pointer object: it owns the session's single
//!   `world_feed::WorldFeed` (so one `ActorSync` gives the snapshot, the hover titles and the world host's unit
//!   commands), the monstats2 selection table read once, the stash binding and the [`PointerViews`] cache.
//! - Play calls [`PointerProducer::on_event`] after `ClientWorld::apply` for every event, and
//!   [`PointerProducer::publish`] once per loop with the town list it publishes (`npc_pick::TownNpcViews`), so the
//!   snapshot follows the world events of that loop; its `Arc` goes into the change key and `Snapshot::world_pointer`.
//! - Generations: an act load resets the feed (`UnitCommand::Reset`) and the stash act epoch; the registry keeps its
//!   spawn counters, so an id the next act assigns again is a new `ActorKey` (and a new `ObjectKey` for the stash).
//! - Reuse: no event and the same town list `Arc` returns the last snapshot without a rebuild; an equal rebuild keeps
//!   the cached `Arc`. The unit commands go to the host's `CommandInbox`, or are dropped when there is none.
//! - The snapshot carries door eligibility, never screen coordinates from an earlier frame.
//!
//! # Hover title (bestiaryreuse, 2026-11-27)
//!
//! - Play publishes the pointer snapshot ([`PointerViews`]) as `Snapshot::pointer`; the window, inside its frame
//!   after the panel and lower HUD hit tests, draws [`frame_target`] of that snapshot, the frame's `WorldPicks`, the
//!   [`window_cursor`] and the frame's covering rectangles, instead of `Snapshot::target`.
//! - Identity: titles are looked up by `ActorKey` in the same snapshot, so a despawned or reused id never shows a
//!   stale title or descriptor ([`frame_target`]). Cursor leave, the output edge and UI cover give no title.
//! - Without a published pointer (offline preview, no world host yet) `Snapshot::target` is drawn unchanged.
//! - HOST POLICY: the character panel and the skill picker are not in the window's cover list (as for the click
//!   path); the title of a unit under them follows that list.
//!
//! # Interaction rules
//!
//! - A 0x13 interaction walks the player up to the unit when needed. NPCs must be alive with
//!   monstats `interact` set. Both NPCs and objects require no other active interaction.
//! - **Installed table checks**
//!   - the 47 classes of the client NPC menu table (`npc_menu::NPC_MENUS`, 48 entries, 257 twice) are exactly the 47
//!     monstats rows with `interact` 1;
//!   - so collide's menu-class gate equals the server's `interact` rule on installed data;
//!   - their monstats2 rows have `isSel` 1;
//!   - objects.txt 267 `bank`: `Selectable0` 1 (`stash_pick`).
//!
//! # Client policy (HOST POLICY, CPU tests)
//!
//! - No NPC or stash click is written while the client holds an interaction (open stash, store, NPC menu or trade).
//!   This mirrors the server's "no other interaction" condition; the server stays authoritative.
//! - A written 0x13 without its 0x27 does not hold: the server may never answer (an interrupted walk), and a new
//!   click replaces the asked NPC.
//!
//! # UNRESOLVED
//!
//! - The object hover title for the stash (localized objects.txt `Name` key `bank`) remains unconfirmed.
//! - Object versus monster priority beyond the shared depth rule (HOST POLICY, `stash_pick`).
//! - Held-button repeat; a bounds helper for the lower HUD bar (window owner).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2r_ui::draw::Rect;
use d2r_ui::monster_target::{iso_depth, PickCandidate, SelectionFlags};
use d2_gs::d2gs::Position;
use d2_gs::stash_commands::StashObject;
use d2_gs::npc_menu::{NpcCommand, NpcInfo, NpcMenuSession, UNIT_MONSTER};
use d2_gs::ui_commands::CONFIRM_TIMEOUT_MS;

use d2_gs::d2gs::WorldEvent;

use crate::monster_view::{target_view, ActorKey, ActorSync, GameplayView, ViewPan};
use crate::npc_pick::TownNpcList;
use crate::presentation::{TargetView, WorldPicks};
use crate::stash_pick::{object_candidates, pick_world, ObjectCommand, ObjectDrawnBounds, ObjectKey, PickableObject, StashBinding, WorldFacts, WorldPick};
use crate::world::ClientWorld;
use crate::world_feed::{CommandInbox, DrawnBounds, WorldFeed, WorldIdentity};

// ---------------------------------------------------------------------------------------------------------------
// Game state -> window
// ---------------------------------------------------------------------------------------------------------------

/// One live actor as the pointer sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerUnit {
    pub key: ActorKey,
    /// Classic draw order of its server position (`iso_depth`): larger is in front.
    pub depth: f32,
    /// monstats2 eligibility in its current state (`isSel` alive, `corpseSel` corpse). Dying units are left out.
    pub hoverable: bool,
    pub corpse: bool,
    pub allied_pet: bool,
    pub owned_pet_assignment: Option<u64>,
    /// A pet of a player (roster owner): hovered, it shows only a name label
    /// above it, never the monster bar ([`pet_hover`]). Also an interactable NPC class outside the town NPC list
    /// ([`name_only_npc`]: the Arreat Summit Ancient statues).
    pub pet: bool,
    /// An identified town NPC of collide's list (`npc_pick::TownNpcList`, the same world state): the only units a
    /// press may ask a menu of. `npc_pick::gate_pointer` keeps it so; the window's click reads `Snapshot::town_npcs`.
    pub interact: bool,
    /// Its hover title (`monster_view::target_view`); `None` when the name is not known.
    pub title: Option<TargetView>,
}

/// The game-state inputs of the pointer, published by play (latest-wins). They give candidates only together with
/// one host frame's drawn bounds ([`world_picks`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointerSnapshot {
    /// The local player's server position (`ClientWorld::position`): the focus of the gameplay camera.
    pub player: Option<Position>,
    pub units: Vec<PointerUnit>,
    /// monstats row of each living killable non-NPC monster (`presentation::sheet_tips`).
    pub monster_classes: HashMap<ActorKey, u16>,
    /// Confirmed death lifetimes for corpse rows, included in snapshot equality.
    pub corpse_revisions: HashMap<ActorKey, u64>,
    pub warlock_minions: HashMap<ActorKey, crate::world::SkillOwner>,
    pub objects: Vec<PickableObject>,
    /// Offered assignments allowed to use a verified hidden doorway this frame (record, shown mode).
    pub hidden_doors: std::collections::BTreeMap<ObjectKey, (u16, u8)>,
    pub harrogath_press_bindings: Vec<(ObjectKey, u8)>,
    pub object_labels: std::collections::BTreeMap<ObjectKey, crate::object_labels::ObjectLabelMeta>,
    /// Classic selection boxes of the offered waypoints (`crate::classic_select`).
    pub classic_select: Vec<crate::stash_pick::ClassicSelect>,
    /// The automap's NPC crosses and stash label (`crate::automap_marks`).
    pub automap_marks: Vec<crate::automap_marks::Mark>,
    /// Live sub-tiles of town NPCs (`interact == true`).
    pub town_npc_subtiles: Vec<(ActorKey, [u16; 2])>,
}

pub fn physical_press_trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_MOVE_TRACE").is_some_and(|v| v == "1"))
}

/// Ancients hover: a living unit whose monstats row has `npc` and `interact` but that is not an
/// identified town NPC (the Ancient statues 537..=539 on the Arreat Summit) shows its name label above it when
/// hovered, like a town NPC or a pet. Use monstats `NameStr` (`Ancient Statue 1..3` in
/// `item-names.json`), e.g. "Talic the Defender" or "Madawc the Guardian".
/// `D2R_NPC_NAME_ONLY=0`: the monster bar as before.
pub fn name_only_npc(npc: bool, interact: bool, town_npc: bool, corpse: bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("D2R_NPC_NAME_ONLY").is_none_or(|v| v != "0"));
    on && npc && interact && !town_npc && !corpse
}

impl PointerSnapshot {
    /// From the live actors and the stash binding. A class without a monstats2 row is not offered (as
    /// `monster_view::snapshot`); a dying unit is not offered.
    pub fn build(player: Option<Position>, actors: &ActorSync, selection: &HashMap<String, SelectionFlags>, npcs: &TownNpcList, stash: &StashBinding, facts: WorldFacts, now_ms: u64) -> Self {
        let units = actors
            .actors()
            .filter(|a| !a.dying() && a.corpse_presentation.allows_selection())
            .filter_map(|a| {
                let hoverable = selection.get(a.class.id.as_deref()?)?.hoverable(a.corpse()) && (a.corpse() || a.life > 0.);
                let interact = npcs.get(a.key).is_some();
                let pet = name_only_npc(a.class.npc, a.class.interact, interact, a.corpse());
                Some(PointerUnit { key: a.key, depth: iso_depth(a.subtile), hoverable, interact,
                    corpse: a.corpse(), allied_pet: false, owned_pet_assignment: None, pet, title: target_view(actors, Some(a.key)) })
            })
            .collect();
        let stash_point = facts.tracker.stash().map(|s| [f32::from(s.position.x), f32::from(s.position.y)]);
        let automap_marks = crate::automap_marks::marks(actors, stash_point, now_ms);
        let mut town_npc_subtiles = Vec::new();
        for a in actors.actors() {
            if !a.dying() && npcs.get(a.key).is_some() {
                town_npc_subtiles.push((
                    a.key,
                    [a.subtile[0].round().clamp(0., 65_535.) as u16, a.subtile[1].round().clamp(0., 65_535.) as u16],
                ));
            }
        }
        let monster_classes = actors
            .actors()
            .filter(|a| !a.dying() && !a.corpse() && !a.class.npc && !a.class.interact)
            .map(|a| (a.key, a.class.class.0))
            .collect();
        Self { player, units, monster_classes, objects: stash.pickables(facts), classic_select: stash.classic_select_boxes(), automap_marks, town_npc_subtiles, ..Default::default() }
    }

    fn capture_corpse_revisions(&mut self, world: &ClientWorld) {
        self.corpse_revisions = self.units.iter().filter(|row| row.corpse).filter_map(|row| {
            let unit = world.monsters.get(row.key.id)?;
            if unit.spawn != row.key.spawn {
                return None;
            }
            Some((row.key, unit.death_revision()?))
        }).collect();
    }

    /// The existing gameplay camera for this snapshot: `monster_view::GameplayView` at the player, for an output of
    /// `size` pixels and the window's side-panel `pan` (the same `ViewPan` the window gives the world frame). `None`
    /// before the player is placed.
    pub fn view(&self, size: [f32; 2], pan: ViewPan) -> Option<GameplayView> {
        GameplayView::new(self.player, size, pan)
            .map(|v| v.with_zoom(crate::ui::live::camera_zoom_scale()).with_perspective(crate::ui::live::camera_perspective_on()))
    }
}

/// The game state owner's published pointer snapshot: one `Arc` per change (as `npc_pick::TownNpcViews`), so
/// `Arc::as_ptr` goes into play's change key and an unchanged world publishes nothing new.
#[derive(Default)]
pub struct PointerViews {
    cache: Option<Arc<PointerSnapshot>>,
}

impl PointerViews {
    /// `now`, or the cached `Arc` while it is equal.
    pub fn publish(&mut self, now: PointerSnapshot) -> Arc<PointerSnapshot> {
        if let Some(cached) = &self.cache
            && **cached == now
        {
            return cached.clone();
        }
        let snapshot = Arc::new(now);
        self.cache = Some(snapshot.clone());
        snapshot
    }
}

/// Shared by the game-state producer and the snapshots it actually published.
#[derive(Clone, Debug, Default)]
pub struct ObjectInput(
    #[cfg(feature = "world")] pub Option<std::sync::Arc<d2r_render::world_host::object_state::Inputs>>,
    #[cfg(feature = "world")] Option<std::sync::Arc<std::sync::Mutex<ObjectPointerRows>>>,
);
#[cfg(feature = "world")]
#[derive(Debug, Default)]
struct ObjectPointerRows {
    npc_field_ordinal: Option<u64>,
    frame: std::sync::Arc<crate::portal_pick::PortalFrame>,
    script: Option<crate::stash_pick::ObjectKey>,
    stash_label: Option<(ObjectKey, crate::stash_pick::hover::StashLabel)>,
}
impl ObjectInput {
    pub fn identity(&self) -> usize {
        #[cfg(feature = "world")]
        { self.0.as_ref().map_or(0, |source| std::sync::Arc::as_ptr(source) as usize) }
        #[cfg(not(feature = "world"))]
        { 0 }
    }
    /// Process-local evidence key shared by clones of this particular live source.
    #[cfg(feature = "world")]
    pub(crate) fn npc_field_source_ordinal(&self) -> Option<u64> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut rows = self.1.as_ref()?.lock().ok()?;
        if !self.live() { return None; }
        if rows.npc_field_ordinal.is_none() {
            rows.npc_field_ordinal = NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok();
        }
        rows.npc_field_ordinal
    }
    fn present(&self) -> bool { self.identity() != 0 }
    pub fn live(&self) -> bool {
        #[cfg(feature = "world")]
        { self.0.as_ref().is_none_or(|source| source.live()) }
        #[cfg(not(feature = "world"))]
        { true }
    }
    fn rotate(&mut self) {
        self.end();
        #[cfg(feature = "world")]
        { self.0 = Some(Default::default()); self.1 = Some(Default::default()); }
    }
    fn end(&self) {
        #[cfg(feature = "world")]
        if let Some(source) = &self.0 { source.end(); }
    }
    #[cfg(feature = "world")]
    fn publish_stash_label(&self, label: Option<(ObjectKey, crate::stash_pick::hover::StashLabel)>) {
        if let Some(slot) = &self.1 {
            slot.lock().unwrap_or_else(|e| e.into_inner()).stash_label = label;
        }
    }

    pub fn stash_label(&self) -> Option<(ObjectKey, crate::stash_pick::hover::StashLabel)> {
        #[cfg(feature = "world")]
        if let Some(slot) = &self.1 {
            return slot.lock().unwrap_or_else(|e| e.into_inner()).stash_label.clone();
        }
        None
    }

    pub fn set_script(&self, key: Option<crate::stash_pick::ObjectKey>) {
        #[cfg(feature = "world")]
        if let Some(slot) = &self.1 { slot.lock().unwrap_or_else(|e| e.into_inner()).script = key; return; }
        crate::portal_pick::set_script_hover(key);
    }
    pub fn script(&self) -> Option<crate::stash_pick::ObjectKey> {
        #[cfg(feature = "world")]
        if let Some(slot) = &self.1 { return slot.lock().unwrap_or_else(|e| e.into_inner()).script; }
        crate::portal_pick::script_hover()
    }
    pub(crate) fn publish_frame(&self, frame: crate::portal_pick::PortalFrame) {
        #[cfg(feature = "world")]
        if let Some(slot) = &self.1 {
            slot.lock().unwrap_or_else(|e| e.into_inner()).frame = std::sync::Arc::new(frame);
            return;
        }
        crate::portal_pick::publish_frame(frame);
    }
    pub fn frame(&self) -> std::sync::Arc<crate::portal_pick::PortalFrame> {
        #[cfg(feature = "world")]
        if let Some(slot) = &self.1 { return slot.lock().unwrap_or_else(|e| e.into_inner()).frame.clone(); }
        crate::portal_pick::frame()
    }
}
impl PartialEq for ObjectInput {
    fn eq(&self, other: &Self) -> bool { self.identity() == other.identity() }
}

/// The game state side of the pointer, one per session (play's `Network`, module note "Producer").
pub struct PointerProducer {
    pub object_input: ObjectInput,
    /// The session's single world feed. Its `ActorSync` is the one authoritative actor set: the pointer snapshot, the
    /// hover titles and the world host's unit commands come from the same sync and the same `ActorKey`s.
    feed: WorldFeed,
    /// The first matching actor spawn seen with each current local pet assignment.
    owned_pet_spawns: HashMap<u32, (u64, Option<ActorKey>)>,
    warlock_minions: HashMap<ActorKey, crate::world::SkillOwner>,
    warlock_roster_owner: Option<crate::world::SkillOwner>,
    /// monstats2 eligibility by monstats `Id`, read once per session.
    selection: HashMap<String, SelectionFlags>,
    /// The stash object's pick binding (act epoch and generation keys, `stash_pick`).
    stash: StashBinding,
    object_label_catalog: crate::object_labels::ObjectLabelCatalog,
    #[cfg(feature = "world")]
    stash_label: Option<crate::stash_pick::hover::StashLabel>,
    views: PointerViews,
    /// The world host's session inbox (unit commands, then the stash object's host commands of the same publish);
    /// `None` (no host): the commands are dropped at each publish, never kept.
    inbox: Option<CommandInbox>,
    #[cfg(feature = "world")]
    queued_overlays: Vec<crate::world_feed::QueuedOverlay>,
    /// Holds in force and the inbox seat they were last queued on.
    #[cfg(feature = "world")]
    holds: crate::wire::unit_overlay_visual::HeldSet,
    #[cfg(feature = "world")]
    hold_seat: Option<u64>,
    /// Skills.txt `TargetAlly` / `TargetPet` by skill id, and the (ally, pet) flags of the
    /// selected hands at the last build.
    friendly: crate::casts::FriendlyTargets,
    hands: Option<((bool, bool), bool)>,
    /// An event arrived since the last build.
    dirty: bool,
    /// The town NPC list of the last build (compared by `Arc::ptr_eq`: one `Arc` per change, `TownNpcViews`).
    town: Option<Arc<TownNpcList>>,
    last: Option<Arc<PointerSnapshot>>,
    /// The server's door objects (`crate::door_pick`, client 0x3D).
    doors: crate::door_pick::DoorBinding,
    /// Single confirmed room-set level, also checked when a queued door action reaches play.
    door_level: Option<u16>,
    portals: crate::portal_pick::PortalBinding,
}

#[cfg(feature = "world")]
impl Drop for PointerProducer {
    fn drop(&mut self) {
        self.object_input.end();
        if let Some(inbox) = &self.inbox {
            inbox.set_unit_overlay_world(None);
        }
    }
}

impl PointerProducer {
    #[cfg(feature = "world")]
    pub fn unit_overlay_world(&self) -> Option<crate::world_feed::UnitOverlayWorld> {
        self.inbox.as_ref()?.unit_overlay_world()
    }

    #[cfg(feature = "world")]
    pub fn offer_sentry(&self, action: &Arc<crate::sentry_observer::ArmedShot>) {
        if let Some(inbox) = &self.inbox {
            inbox.offer_sentry(&self.object_input, action);
        }
    }

    /// Stamp each command while applying its receive frame. Publish with this loop's actor updates.
    #[cfg(feature = "world")]
    pub fn queue_unit_overlay(&mut self, command: crate::wire::unit_overlay_visual::OverlayCommand) {
        self.refresh_holds();
        self.holds.apply(&command);
        if let Some(cue) = self.inbox.as_ref().and_then(|inbox| inbox.stamp_unit_overlay(command)) {
            self.queued_overlays.push(cue);
            self.dirty = true;
        }
    }

    /// On each new inbox seat (a world opened
    /// after the load), queue the holds still in force again; call once per frame. A command stamped while no seat
    /// existed was dropped. `D2R_SHRINE_HOLD_RESEAT=0` off.
    #[cfg(feature = "world")]
    pub fn refresh_holds(&mut self) {
        let Some(inbox) = self.inbox.as_ref() else { return };
        let seat = inbox.overlay_seat();
        if seat.is_some() && seat != self.hold_seat && crate::wire::unit_overlay_visual::HeldSet::on() {
            let commands = self.holds.commands();
            if !commands.is_empty() {
                eprintln!("clientwire: {} held overlay(s) queued again on a new world seat", commands.len());
            }
            for command in commands {
                if let Some(cue) = inbox.stamp_unit_overlay(command) {
                    self.queued_overlays.push(cue);
                    self.dirty = true;
                }
            }
        }
        self.hold_seat = seat;
    }

    pub fn new(selection: HashMap<String, SelectionFlags>, stash: StashBinding, inbox: Option<CommandInbox>) -> Self {
        Self { object_input: Default::default(), feed: WorldFeed::new(), owned_pet_spawns: HashMap::new(), warlock_minions: HashMap::new(), warlock_roster_owner: None, selection, stash, object_label_catalog: Default::default(), #[cfg(feature = "world")] stash_label: None, views: PointerViews::default(), inbox, #[cfg(feature = "world")] queued_overlays: Vec::new(), #[cfg(feature = "world")] holds: Default::default(), #[cfg(feature = "world")] hold_seat: None, friendly: Default::default(), hands: None, dirty: true, town: None, last: None, doors: Default::default(), door_level: None, portals: Default::default() }
    }

    /// With the active installed tables: monstats / monstats2 selection and the stash object. A failed read is
    /// reported once and leaves nothing hoverable or pickable (no fallback).
    pub fn from_active(inbox: Option<CommandInbox>) -> Self {
        let selection = active_selection().unwrap_or_else(|e| {
            eprintln!("world pointer: no selection table ({e}); no unit is hoverable");
            HashMap::new()
        });
        let mut out = Self::new(selection, StashBinding::from_active(), inbox);
        out.friendly = active_friendly();
        #[cfg(feature = "world")]
        if out.inbox.is_some() {
            out.object_label_catalog = crate::object_labels::ObjectLabelCatalog::from_active();
            out.stash_label = out.stash.label_row().and_then(crate::stash_pick::hover::StashLabel::from_active);
        }
        out.doors = crate::door_pick::DoorBinding::from_active();
        out.doors.defer_doors(crate::door_state::enabled()); // Door 0x0E has one owner
        out.portals = crate::portal_pick::PortalBinding::from_active();
        if out.inbox.is_some() { out.rotate_object_inputs(); }
        out
    }

    fn rotate_object_inputs(&mut self) {
        self.object_input.rotate();
        if let Some(inbox) = &self.inbox { inbox.set_object_input(&self.object_input); }
        self.doors.object_input = self.object_input.clone();
        self.portals.object_input = self.object_input.clone();
    }

    /// Call after `ClientWorld::apply(event)` for every event. An act load (0x03) resets the feed (a `Reset` command,
    /// the registry already dropped its units and keeps its spawn counters) and raises the stash act epoch.
    pub fn on_event(&mut self, event: &WorldEvent, world: &ClientWorld) {
        self.on_event_with_clock(event, world, None, None);
    }

    /// [`PointerProducer::on_event`] at the lane clock `now_ms` (town_b: the local Act II Jab samples the drawn
    /// point at it; without a clock the feed uses its last sync time).
    pub fn on_event_at(&mut self, event: &WorldEvent, world: &ClientWorld, now_ms: u64) {
        self.on_event_with_clock(event, world, Some(now_ms), None);
    }

    /// Sample other players at movement observation time. Dispatch can happen later in the same event.
    pub fn on_event_with_players(&mut self, event: &WorldEvent, world: &ClientWorld,
        now_ms: u64, receipt_ms: u64, players: &crate::play::movement::others::OthersTracker) {
        self.on_event_with_clock(event, world, Some(now_ms), Some((players, receipt_ms)));
    }

    fn on_event_with_clock(&mut self, event: &WorldEvent, world: &ClientWorld, now_ms: Option<u64>,
        players: Option<(&crate::play::movement::others::OthersTracker, u64)>) {
        if self.object_input.present() && matches!(event, WorldEvent::ActLoaded { .. }) {
            self.rotate_object_inputs();
        }
        match now_ms {
            Some(now_ms) => self.feed.on_applied_event_with_players(event, world, now_ms, players),
            None => self.feed.on_applied_event(event, world),
        }
        use d2_gs::{hirelings::PetPacket, monsters::MonsterPacket};
        if matches!(event, WorldEvent::Pet(PetPacket::Update { .. } | PetPacket::Hireling(_))
            | WorldEvent::Monster(MonsterPacket::Assign(_)) | WorldEvent::PlayerAssigned { .. })
        {
            self.bind_owned_pet_spawns(world);
        }
        #[cfg(feature = "world")]
        if let Some(identity) = WorldIdentity::from_event(event) {
            self.queued_overlays.clear();
            if let Some(inbox) = &self.inbox {
                inbox.set_unit_overlay_world(Some(identity));
            }
        }
        self.stash.on_event(event, world);
        self.feed_waypoint_modes();
        if matches!(event, WorldEvent::Room(_) | WorldEvent::Object(_) | WorldEvent::UnloadComplete | WorldEvent::ActLoaded { .. }) {
            self.door_level = world.current_level();
        }
        self.doors.on_event_in_level(event, Instant::now(), self.door_level);
        self.portals.on_event(event, crate::portal_pick::player_level(world));
        self.dirty = true;
    }

    /// realm-live 1211: the plan collision (server objects stamped) `0x67` monster walks are routed on.
    pub fn set_planner(&mut self, planner: Option<d2r_game::click_path::WalkPlanner>) {
        self.feed.set_planner(planner);
    }

    /// The snapshot for `Snapshot::world_pointer` after this loop's events, with the town list the same snapshot
    /// publishes. Syncs the single `ActorSync` to the registry, hands its unit commands to the inbox, and builds;
    /// without a new event or town list it returns the last `Arc` (no rebuild), and an equal build keeps it too.
    pub fn publish(&mut self, world: &ClientWorld, town: &Arc<TownNpcList>, now_ms: u64) -> Arc<PointerSnapshot> {
        let hands = self.friendly.hands([world.hud.left_skill, world.hud.right_skill]);
        let consume = is_warlock_consume(world.hud.right_skill);
        let hover_hands = (hands, consume);
        if self.hands != Some(hover_hands) {
            self.hands = Some(hover_hands);
            self.dirty = true;
        }
        // realm-live 1211: a routed monster walk that reached a corner hands its next segment to the host.
        if self.feed.corner_due(now_ms) {
            self.dirty = true;
        }
        if let Some(last) = &self.last
            && !self.dirty
            && self.town.as_ref().is_some_and(|t| Arc::ptr_eq(t, town))
        {
            return last.clone();
        }
        self.feed.sync(&world.monsters, now_ms);
        #[cfg(feature = "world")]
        d2r_render::shapeshift::set_multi_hit_exempt(multi_hit_exempt(&world.monsters, world.pets.entries()));
        let mut commands = self.feed.take_commands();
        // presentation-client: the stash object's host commands ride in the same session inbox
        // (`world_feed::UnitCommand::Object`), after this loop's unit commands and in one append, so the window takes
        // the batch whole and an act load's `Reset` (first in the batch) comes before that act's object removals and
        // spawns. Taken at every publish, so nothing piles up without a host.
        commands.extend(self.stash.take_commands().iter().filter_map(ObjectCommand::host_command).map(crate::world_feed::UnitCommand::Object));
        // The door objects' host commands, after the stash's.
        let doors = self.doors.take_commands();
        self.portals.note_door_commands(&doors); // Door keys for the mode feed
        commands.extend(doors.iter().filter_map(ObjectCommand::host_command).map(crate::world_feed::UnitCommand::Object));
        // The portal and shrine objects' host commands, after the doors'.
        commands.extend(self.portals.take_commands().iter().filter_map(ObjectCommand::host_command).map(crate::world_feed::UnitCommand::Object));
        if let Some(inbox) = &self.inbox {
            #[cfg(feature = "world")]
            inbox.append_scoped_overlays(&self.object_input, commands, std::mem::take(&mut self.queued_overlays));
            #[cfg(not(feature = "world"))]
            inbox.append_scoped(&self.object_input, commands);
        }
        let mut now = PointerSnapshot::build(world.position, self.feed.actors(), &self.selection, town, &self.stash, WorldFacts::of(world), now_ms);
        let hireling_id = world.player_id.and_then(|p| {
            world.pets.local_hireling(p).map(|h| h.entry.pet).or_else(|| {
                let owner = Some(d2_gs::monsters::ServerUnitId(p));
                world.monsters.units()
                    .find(|u| u.alive() && u.unique_info().and_then(|i| i.hireling_owner) == owner)
                    .map(|u| u.id.0)
            })
        });
        if let Some(merc) = crate::automap_marks::merc_mark(self.feed.actors(), hireling_id, now_ms) {
            now.automap_marks.push(merc);
        }
        // Live server portals (339), shrines (310/311), wells (309/308),
        // waypoints (307), sparkling/quest chests (318), trapdoors (223), and quest objects on the automap.
        now.automap_marks.extend(self.portals.automap_marks());
        now.automap_marks.extend(self.stash.automap_waypoint_marks());
        now.automap_marks.extend(self.doors.automap_marks());
        if physical_press_trace_enabled() {
            now.harrogath_press_bindings = self.stash.harrogath_press_bindings();
        }
        now.capture_corpse_revisions(world);
        now.warlock_minions.clone_from(&self.warlock_minions);
        for unit in &mut now.units {
            let summoned = self.warlock_minions.contains_key(&unit.key);
            unit.allied_pet = summoned || friendly_pet(world, unit.key.id.0);
            unit.owned_pet_assignment = self.owned_pet_spawns.get(&unit.key.id.0)
                .filter(|(_, key)| *key == Some(unit.key))
                .map(|(assignment, _)| *assignment);
            if let Some(owner) = pet_owner(world, unit.key.id.0) {
                unit.pet = true;
                unit.hoverable &= pet_hover(hands, Some(owner) == world.player_id, same_party(world, owner));
            } else if summoned {
                unit.pet = true;
                unit.hoverable &= hands.1 && consume;
            }
        }
        let doors = self.portals.doors();
        for object in self.doors.pickables_with(Instant::now(), |g| doors.door(g).map(|d| (d.mode, d.targetable))) {
            if let Some((record, mode, level)) = self.doors.hidden_door(object.key, doors)
                && Some(level) == self.door_level
            {
                now.hidden_doors.insert(object.key, (record, mode));
            }
            now.objects.push(object);
        }
        let level = crate::portal_pick::player_level(world);
        now.object_labels = now.objects.iter().filter_map(|object| {
            let key = object.key;
            if let Some(row) = self.stash.waypoint_label_row(key) {
                // "<level name> Waypoint" (the waypoint stands in the hero's level)
                let meta = self.object_label_catalog.resolve(row)?;
                return Some((key, crate::object_labels::ObjectLabelCatalog::titled(meta, self.portals.level_name(level))));
            }
            let (row, locked_chest) = self.doors.chest_label_row(key)?;
            Some((key, self.object_label_catalog.container_title(row, locked_chest)?))
        }).collect();
        now.objects.extend(self.portals.pickables()); // Warps, portals, shrines
        self.portals.publish(); // Their click areas and labels for the window
        #[cfg(feature = "world")]
        self.object_input.publish_stash_label(
            self.stash_label.as_ref().and_then(|label| {
                Some((self.stash.label_key(WorldFacts::of(world))?, label.clone()))
            }),
        );
        let snapshot = self.views.publish(now);
        (self.dirty, self.town, self.last) = (false, Some(town.clone()), Some(snapshot.clone()));
        snapshot
    }

    /// The single authoritative actor set (`monster_view::target_view`, the renderer's keys).
    pub fn actors(&self) -> &ActorSync {
        self.feed.actors()
    }
    /// The world of the last act load (`world_feed::WorldIdentity`), for `Snapshot::world_identity`.
    pub fn identity(&self) -> Option<WorldIdentity> {
        self.feed.identity()
    }
    /// The door/container/well binding.
    pub fn doors(&self) -> &crate::door_pick::DoorBinding {
        &self.doors
    }
    /// The door binding, for play's 0x3D (`door_pick::DoorBinding::hover`).
    pub fn doors_mut(&mut self) -> &mut crate::door_pick::DoorBinding {
        &mut self.doors
    }
    /// A door press with door_state's shown mode and target flag.
    pub fn door_press(&self, key: crate::stash_pick::ObjectKey) -> Option<u32> {
        let doors = self.portals.doors();
        if let Some((_, _, level)) = self.doors.hidden_door(key, doors) {
            if Some(level) != self.door_level {
                return None;
            }
        } else if self.last.as_ref().is_some_and(|p| p.hidden_doors.contains_key(&key)) {
            // A queued click on the opening must not operate a now-closed door.
            return None;
        }
        self.doors.press_with(key, |g| doors.door(g).map(|d| (d.mode, d.targetable)))
    }
    /// A door hover (0x3D) with door_state's view.
    pub fn door_hover(&mut self, key: crate::stash_pick::ObjectKey, now_ms: u64) -> Option<u32> {
        // A queued relay can arrive after selection was withdrawn. Do not spend its resend timer.
        self.door_press(key)?;
        let doors = self.portals.doors();
        self.doors.hover_with(key, now_ms, |g| doors.door(g).map(|d| (d.mode, d.targetable)))
    }
    /// drharro test driver: the portal binding, read only.
    pub fn portals(&self) -> &crate::portal_pick::PortalBinding {
        &self.portals
    }
    /// The warp / portal / shrine binding (play's raw frames, press and sounds).
    /// Retail waypoint travel arrival marker + audio accessors.
    pub fn note_waypoint_travel(&mut self) {
        self.stash.note_waypoint_travel();
    }

    pub fn stash_binding_mut(&mut self) -> &mut crate::stash_pick::StashBinding {
        &mut self.stash
    }

    pub fn portals_mut(&mut self) -> &mut crate::portal_pick::PortalBinding {
        &mut self.portals
    }
    /// The raw frame of the last event (`portal_pick::PortalBinding::on_frame`).
    /// The client's own mode 1 -> 2 step of operated objects (town portals), once per loop tick.
    pub fn advance(&mut self) {
        if self.portals.advance() {
            self.dirty = true;
        }
        if self.doors.advance() {
            self.dirty = true;
        }
        // bug 1: an operating waypoint opens at the end of its animation (client step).
        if self.stash.advance(std::time::Instant::now()) {
            self.dirty = true;
        }
        self.feed_waypoint_modes();
    }

    /// waypoint flames: each live waypoint's mode change goes to the object effect input, as the
    /// portal binding's do (`stash_pick::MODE_FEED_ENV`).
    fn feed_waypoint_modes(&mut self) {
        for (key, mode) in self.stash.take_mode_feed() {
            crate::portal_pick::feed_mode(&self.object_input, key, mode);
        }
    }
    pub fn on_frame(&mut self, raw: &[u8]) {
        if self.portals.on_frame(raw) {
            self.dirty = true;
        }
        // bug 1: a live waypoint follows the server's 0x0E object mode.
        if self.stash.on_frame(raw) {
            self.dirty = true;
        }
        self.feed_waypoint_modes();
    }
    /// After the first full roster for this assignment, its removal also overrides ordinary pet rows.
    pub fn uses_warlock_roster(&mut self, owner: crate::world::SkillOwner, available: bool) -> bool {
        if available {
            self.warlock_roster_owner = Some(owner);
        }
        self.warlock_roster_owner == Some(owner)
    }

    /// A native roster can change independently of the visible monster registry.
    pub fn set_warlock_minions(&mut self, minions: HashMap<ActorKey, crate::world::SkillOwner>) {
        if self.warlock_minions != minions {
            self.warlock_minions = minions;
            self.dirty = true;
        }
    }

    pub fn warlock_minion_position(&self, world: &ClientWorld, key: ActorKey, owner: crate::world::SkillOwner) -> Option<Position> {
        let unit = world.monsters.get(key.id)?;
        (world.hud.skill_owner == Some(owner) && self.warlock_minions.get(&key) == Some(&owner)
            && unit.spawn == key.spawn && unit.alive() && unit.life.0 > 0
            && self.selection.get(unit.class.id.as_deref()?)?.hoverable(false)
            && crate::npc_pick::interact_target(world, key).is_none())
            .then_some(unit.position)
    }

    /// Latest server-backed identity and eligibility for a normal pointer cast.
    pub fn cast_position(&self, world: &ClientWorld, key: ActorKey, corpse: bool) -> Option<Position> {
        let unit = world.monsters.get(key.id)?;
        let selectable = self.selection.get(unit.class.id.as_deref()?)?.hoverable(corpse);
        (unit.spawn == key.spawn && selectable && !friendly_pet(world, key.id.0)
            && !self.warlock_minions.contains_key(&key)
            && crate::npc_pick::interact_target(world, key).is_none()
            && if corpse {
                unit.mode == d2_gs::monsters::mode::DEAD && unit.corpse_presentation.allows_selection()
            } else {
                unit.alive() && unit.life.0 > 0
            })
            .then_some(unit.position)
    }

    fn bind_owned_pet_spawns(&mut self, world: &ClientWorld) {
        self.owned_pet_spawns.retain(|&id, _| friendly_pet(world, id));
        for pet in world.pets.entries().iter().filter(|pet| Some(pet.owner) == world.player_id) {
            let Some(assignment) = world.pets.assignment(pet.pet) else { continue };
            let bound = self.owned_pet_spawns.entry(pet.pet).or_insert((assignment, None));
            if bound.0 != assignment {
                *bound = (assignment, None);
            }
            // Pet assignments follow the owner's 0x5B at join. A hireling can re-enter view
            // with a new 0xAC and no new pet assignment. Follow the current spawn so a cast
            // such as Enchant still targets the owned pet.
            let id = d2_gs::monsters::ServerUnitId(pet.pet);
            if let Some(unit) = world.monsters.get(id).filter(|unit| unit.class.class.0 == pet.monster_class) {
                bound.1 = Some(ActorKey { id, spawn: unit.spawn });
            }
        }
    }

    pub fn owned_pet_cast_position(&self, world: &ClientWorld, key: ActorKey, assignment: u64) -> Option<Position> {
        let unit = world.monsters.get(key.id)?;
        let selectable = self.selection.get(unit.class.id.as_deref()?)?.hoverable(false);
        (unit.spawn == key.spawn && selectable && unit.alive() && unit.life.0 > 0
            && self.owned_pet_spawns.get(&key.id.0) == Some(&(assignment, Some(key)))
            && world.pets.assignment(key.id.0) == Some(assignment)
            && friendly_pet(world, key.id.0)
            && crate::npc_pick::interact_target(world, key).is_none())
            .then_some(unit.position)
    }

    /// The stash binding, for the stash click's live re-check ([`object_target`]).
    pub fn stash(&self) -> &StashBinding {
        &self.stash
    }
    /// Only expand item-targeting presses to confirmed chests. Menu replies require separate ownership.
    pub(crate) fn telekinesis_chest(&self, key: ObjectKey) -> bool {
        self.doors.is_chest(key) && self.door_press(key).is_some()
    }

    /// True when `key` identifies a live selectable
    /// world object (shrine/portal/stairs, door, waypoint, or stash) that Telekinesis (`unit_type = 2`) may target.
    pub fn object_telekinesis_live(&self, key: ObjectKey, world: &ClientWorld) -> bool {
        self.portals.press(key).is_some_and(|(unit_type, _)| unit_type == crate::casts::UNIT_OBJECT)
            || self.door_press(key).is_some()
            || self.stash.waypoint_request(key).is_some()
            || self.stash.open_request(key, crate::stash_pick::WorldFacts::of(world)).is_some()
    }
    /// Mutable stash/waypoint binding for draining queued waypoint sounds.
    pub fn stash_mut(&mut self) -> &mut StashBinding {
        &mut self.stash
    }

    /// Confirmed subtile of a live selectable world object by GUID
    /// from the object bindings if `approach` does not hold it.
    pub fn object_position(&self, guid: u32) -> Option<Position> {
        let subtile = self.portals.pickables().into_iter().find(|o| o.key.guid == guid).map(|o| o.subtile)
            .or_else(|| self.doors.pickables().find(|o| o.key.guid == guid).map(|o| o.subtile))?;
        let x = u16::try_from(subtile[0].round() as i64).ok()?;
        let y = u16::try_from(subtile[1].round() as i64).ok()?;
        Some(Position { x, y })
    }
    /// The stash object's host commands not handed over yet. [`Self::publish`] moves them into the session inbox
    /// (`world_feed::UnitCommand::Object`) or drops them without one, so in play this is empty after each publish.
    pub fn take_object_commands(&mut self) -> Vec<ObjectCommand> {
        self.stash.take_commands()
    }
}

/// The player owning pet `id` (`ClientWorld::pets`), if it is a pet.
fn pet_owner(world: &ClientWorld, id: u32) -> Option<u32> {
    world.pets.entries().iter().find(|pet| pet.pet == id).map(|pet| pet.owner)
}

/// Whether `owner` and the local player share a party (`RosterMember::party`).
fn same_party(world: &ClientWorld, owner: u32) -> bool {
    let party = |id: u32| world.party.member(id).and_then(|m| m.party());
    world.player_id.and_then(party).is_some_and(|mine| party(owner) == Some(mine))
}

/// Pet hover and pick rules (D2R parity unverified). Either selected skill can allow targeting.
/// `hands` records (any `TargetAlly`, any `TargetPet`) from skills.txt. Require `TargetPet` for
/// owned pets and `TargetAlly` for party pets. Reject other pets. The monstats2 `isSel` flag still applies.
pub fn pet_hover(hands: (bool, bool), own: bool, party: bool) -> bool {
    if own { hands.1 } else { party && hands.0 }
}

/// Whether the selected skill is Warlock Consume; a reassigned id 381 is not.
fn is_warlock_consume(skill: Option<u16>) -> bool {
    is_warlock_consume_with(skill, d2r_assets::skill_identity::retail(381))
}

fn is_warlock_consume_with(skill: Option<u16>, is_retail: bool) -> bool {
    skill == Some(381) && is_retail
}

/// skills.txt `TargetAlly` / `TargetPet` from the active installed tables (empty on a failed read: no pet is hovered).
fn active_friendly() -> crate::casts::FriendlyTargets {
    let read = || -> Result<String, String> {
        let files = d2r_assets::gamefiles::active().ok_or("no active game files")?;
        files.read("data/global/excel/skills.txt").map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| e.to_string())
    };
    match read() {
        Ok(text) => crate::casts::FriendlyTargets::parse(&text),
        Err(e) => {
            eprintln!("world pointer: skills.txt friendly targets not read ({e}); no pet is hoverable");
            Default::default()
        }
    }
}

fn friendly_pet(world: &ClientWorld, id: u32) -> bool {
    world.pets.entries().iter().any(|pet| pet.pet == id && Some(pet.owner) == world.player_id)
}

/// monstats2 eligibility from the active installed storage.
fn active_selection() -> Result<HashMap<String, SelectionFlags>, String> {
    use d2r_ui::monster_target::{selection_table, MONSTATS, MONSTATS2};
    let files = d2r_assets::gamefiles::active().ok_or("no active game files")?;
    let text = |p: &str| files.read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{p}: {e}"));
    Ok(selection_table(&text(MONSTATS)?, &text(MONSTATS2)?))
}

// ---------------------------------------------------------------------------------------------------------------
// Window: candidates of one drawn frame
// ---------------------------------------------------------------------------------------------------------------

/// What the world frame host drew in one frame (output pixels, y down), by instance.
#[derive(Clone, Copy, Debug)]
pub struct DrawnWorld<'a> {
    /// `world_feed::WorldHost::encode`'s return (the host's `external_bounds`, by `ActorKey`).
    pub units: &'a DrawnBounds,
    /// `stash_pick::drawn_from_supplier(&host.object_bounds())` (engine `ServerObjects::drawn_bounds`).
    pub objects: &'a ObjectDrawnBounds,
}

/// The window's pick candidates for the frame whose bounds are `drawn` (module note). `None` on an unresolved pan.
/// Only drawn units are candidates; a drawn unit the snapshot does not offer (no selection row, dying, not the
/// eligible stash) is left out.
pub fn world_picks(snapshot: &PointerSnapshot, view: &GameplayView, drawn: DrawnWorld<'_>) -> Option<WorldPicks> {
    world_picks_with_roots(snapshot, view, drawn, &[])
}

/// [`world_picks`] with the world host's projected 3D object roots (`FrameBounds::object_roots`) so
/// waypoint classic selection boxes anchor directly to the rendered mesh root on uneven terrain.
pub fn world_picks_with_roots(
    snapshot: &PointerSnapshot,
    view: &GameplayView,
    drawn: DrawnWorld<'_>,
    object_roots: &[(u64, [f32; 2])],
) -> Option<WorldPicks> {
    view.origin()?;
    let monsters = snapshot.units.iter().filter_map(|u| Some(PickCandidate { key: u.key, rect: *drawn.units.get(&u.key)?, depth: u.depth, selectable: u.hoverable })).collect();
    let objects = crate::stash_pick::object_candidates_with_roots(
        &snapshot.objects,
        drawn.objects,
        object_roots,
        view,
        &snapshot.classic_select,
        crate::stash_pick::waypoint_join_on(),
    ).collect();
    Some(WorldPicks { monsters, objects })
}

/// The unit under `cursor` (hover). `covered`: the UI rectangles drawn over the world this frame; the UI takes the
/// pointer first.
pub fn hover(picks: &WorldPicks, cursor: [f32; 2], covered: &[Rect]) -> Option<WorldPick> {
    if covered.iter().any(|r| r.contains(cursor)) {
        return None;
    }
    pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), cursor)
}

/// Restrict this frame's monster candidates to the posed hits at its cursor. A precise hit can
/// include equipment outside the broad body bounds. The resulting picks are local to this cursor.
pub fn cursor_picks(picks: &mut WorldPicks, cursor: [f32; 2], hits: &[ActorKey]) {
    picks.monsters.retain(|c| hits.contains(&c.key));
    for c in &mut picks.monsters {
        c.rect = Rect::new(cursor[0], cursor[1], 1., 1.);
    }
}

/// Select the foremost eligible body under the current cursor, using the same hits as the title.
/// A corpse does not mask a living target for an ordinary skill.
pub fn cast_target(snapshot: &PointerSnapshot, picks: &WorldPicks, cursor: [f32; 2], corpse: bool) -> Option<ActorKey> {
    let monsters = picks.monsters.iter().copied().filter(|c| {
        (!corpse || snapshot.corpse_revisions.contains_key(&c.key))
            && snapshot.units.iter().any(|u| u.key == c.key && u.hoverable && !u.interact && !u.allied_pet && !u.pet && u.corpse == corpse)
    });
    match pick_world(monsters, picks.objects.iter().copied(), cursor)? {
        WorldPick::Monster(key) => Some(key),
        WorldPick::Object(_) => None,
    }
}

/// A visible owned pet must win the same body/object pick as the ordinary pointer.
pub fn owned_pet_cast_target(snapshot: &PointerSnapshot, winner: WorldPick) -> Option<crate::casts::FriendlyAim> {
    let WorldPick::Monster(actor) = winner else { return None };
    let unit = snapshot.units.iter().find(|unit| unit.key == actor)?;
    if !unit.hoverable || unit.corpse || unit.interact {
        return None;
    }
    if let Some(assignment) = unit.owned_pet_assignment {
        return Some(crate::casts::FriendlyAim::OwnedPet { actor, assignment });
    }
    let owner = *snapshot.warlock_minions.get(&actor)?;
    Some(crate::casts::FriendlyAim::WarlockMinion { actor, owner })
}

/// The target bar title of the hovered unit; `None` for an object (UNRESOLVED) or an unknown name.
pub fn hover_title(snapshot: &PointerSnapshot, hovered: Option<WorldPick>) -> Option<TargetView> {
    match hovered? {
        WorldPick::Monster(k) => snapshot.units.iter().find(|u| u.key == k)?.title.clone(),
        WorldPick::Object(_) => None,
    }
}

/// The title bar target of one window frame (window hook, module note "Hover title").
/// - With play's live `pointer` snapshot (`Snapshot::pointer`) only the live hover counts: the unit under `cursor`
///   among this frame's drawn `picks`, after the UI rectangles `covered`; no picks (nothing drawn), no cursor (left
///   the window, over the UI) or an object / unknown name gives `None`. A candidate whose key is not live in
///   `pointer` (despawned, or an id reused by a later spawn) is dropped, and the eligibility is the snapshot's, so
///   picks drawn before a change never title the new unit with the old text or the reverse.
/// Only show corpse hover titles when a `TargetCorpse` skill is
/// active on Left or Right hand, and never show `"Minion"` / rank / mod descriptors on corpses.
/// `D2R_CORPSE_HOVER_GATE=0` restores previous always-hover corpse titles.
pub fn corpse_hover_gate_on() -> bool {
    std::env::var("D2R_CORPSE_HOVER_GATE").as_deref() != Ok("0")
}

/// - Without it (the offline preview, or a loop that publishes no pointer) the `published` target is drawn as is.
pub fn frame_target(pointer: Option<&PointerSnapshot>, picks: Option<&WorldPicks>, cursor: Option<[f32; 2]>, covered: &[Rect], published: Option<&TargetView>) -> Option<TargetView> {
    frame_target_with_corpse(pointer, picks, cursor, covered, published, true)
}

/// [`frame_target`] with corpse hover gated by `allow_corpse` (true when a `TargetCorpse` skill is on Left/Right).
pub fn frame_target_with_corpse(
    pointer: Option<&PointerSnapshot>,
    picks: Option<&WorldPicks>,
    cursor: Option<[f32; 2]>,
    covered: &[Rect],
    published: Option<&TargetView>,
    allow_corpse: bool,
) -> Option<TargetView> {
    let Some(pointer) = pointer else { return published.cloned() };
    hover_title(pointer, frame_hover(pointer, picks?, cursor?, covered, allow_corpse))
}

/// The unit or object under the cursor for the title bar, with the snapshot's eligibility and the corpse gate.
fn frame_hover(pointer: &PointerSnapshot, picks: &WorldPicks, cursor: [f32; 2], covered: &[Rect], allow_corpse: bool) -> Option<WorldPick> {
    let hide_corpses = corpse_hover_gate_on() && !allow_corpse;
    let monsters = picks
        .monsters
        .iter()
        .filter_map(|c| {
            let u = pointer.units.iter().find(|u| u.key == c.key)?;
            if hide_corpses && u.corpse {
                return None;
            }
            Some(PickCandidate { selectable: u.hoverable, ..*c })
        })
        .collect();
    let live = WorldPicks { monsters, objects: picks.objects.clone() };
    hover(&live, cursor, covered)
}

/// The corpse whose name bar the frame shows ([`frame_target_with_corpse`] with the same inputs), for the
/// renderer's corpse highlight. A living unit, an object or no hover gives `None`.
pub fn hovered_corpse(pointer: Option<&PointerSnapshot>, picks: Option<&WorldPicks>, cursor: Option<[f32; 2]>, covered: &[Rect], allow_corpse: bool) -> Option<ActorKey> {
    let pointer = pointer?;
    match frame_hover(pointer, picks?, cursor?, covered, allow_corpse)? {
        WorldPick::Monster(key) => pointer.units.iter().any(|u| u.key == key && u.corpse && u.hoverable).then_some(key),
        WorldPick::Object(_) => None,
    }
}

/// The monster unit under the cursor that the renderer lights up: the pick of the title bar, living or corpse, town
/// NPC or pet (every selectable type-1 unit takes the characters' highlight). An object or no hover gives `None`.
/// `D2R_UNIT_HOVER=0`: only the corpse ([`hovered_corpse`]).
pub fn hovered_unit(pointer: Option<&PointerSnapshot>, picks: Option<&WorldPicks>, cursor: Option<[f32; 2]>, covered: &[Rect], allow_corpse: bool) -> Option<ActorKey> {
    if !unit_hover_on() {
        return hovered_corpse(pointer, picks, cursor, covered, allow_corpse);
    }
    let pointer = pointer?;
    match frame_hover(pointer, picks?, cursor?, covered, allow_corpse)? {
        WorldPick::Monster(key) => pointer.units.iter().any(|u| u.key == key && u.hoverable).then_some(key),
        WorldPick::Object(_) => None,
    }
}

/// Test driver ([`crate::move_script::SCRIPT_UNIT_HOVER`]): the frontmost drawn living selectable unit that is
/// not an allied pet.
pub fn scripted_unit(pointer: Option<&PointerSnapshot>, picks: Option<&WorldPicks>) -> Option<ActorKey> {
    let (pointer, picks) = (pointer?, picks?);
    picks
        .monsters
        .iter()
        .filter_map(|c| pointer.units.iter().find(|u| u.key == c.key && u.hoverable && !u.corpse && !u.allied_pet))
        .max_by(|a, b| a.depth.total_cmp(&b.depth))
        .map(|u| u.key)
}

pub fn unit_hover_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UNIT_HOVER").map_or(true, |v| v.trim() != "0"))
}

/// The pointer the window passes to [`frame_target`]: `None` after the cursor left the window (`CursorLeft` sets
/// `[-1, -1]`), outside the `size` output, or while the UI takes it (`over_ui`: a panel, the NPC menu, the lower HUD
/// art or the popped belt under it).
pub fn window_cursor(cursor: [f32; 2], size: [f32; 2], over_ui: bool) -> Option<[f32; 2]> {
    let inside = cursor[0] >= 0. && cursor[1] >= 0. && cursor[0] < size[0] && cursor[1] < size[1];
    (inside && !over_ui).then_some(cursor)
}

/// Dead monster corpses and allied pets/mercs must never
/// block hovering or clicking an interactive world object (Waypoint/Stash/Portal/Door/Shrine) or Town NPC.
/// `D2R_OBJECT_PICK_FIX=0` disables.
pub fn object_pick_fix_on() -> bool {
    std::env::var("D2R_OBJECT_PICK_FIX").as_deref() != Ok("0")
}

/// The press winner among the current frame's drawn candidates, using the cursor that the UI left to the world.
/// An ineligible frontmost unit still covers the object or NPC behind it.
pub fn ordinary_target(picks: &WorldPicks, town: &TownNpcList, cursor: Option<[f32; 2]>) -> Option<WorldPick> {
    ordinary_target_with_snapshot(None, picks, town, cursor)
}

/// `ordinary_target` with snapshot awareness so dead corpses and allied pets/mercs never
/// swallow clicks intended for a Waypoint / Portal / Stash / Door / Shrine or Town NPC beneath them.
pub fn ordinary_target_with_snapshot(
    snapshot: Option<&PointerSnapshot>,
    picks: &WorldPicks,
    town: &TownNpcList,
    cursor: Option<[f32; 2]>,
) -> Option<WorldPick> {
    let cursor = cursor?;
    let hit = if object_pick_fix_on() && let Some(snap) = snapshot {
        let monsters = picks.monsters.iter().copied().filter(|c| {
            snap.units
                .iter()
                .find(|u| u.key == c.key)
                .is_none_or(|u| !u.corpse && (!u.allied_pet || u.interact))
        });
        pick_world(monsters, picks.objects.iter().copied(), cursor)?
    } else {
        pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), cursor)?
    };
    match hit {
        WorldPick::Monster(key) if town.get(key).is_none() => None,
        _ => Some(hit),
    }
}

/// Live world-object hover winner where dead corpses and allied pets/mercs do not hide
/// an interactive object's hover label ("Waypoint", "Stash", portal, door, shrine).
pub fn object_hover_with_snapshot(
    snapshot: Option<&PointerSnapshot>,
    picks: &WorldPicks,
    cursor: [f32; 2],
    covered: &[Rect],
) -> Option<ObjectKey> {
    if covered.iter().any(|r| r.contains(cursor)) {
        return None;
    }
    let hit = if object_pick_fix_on() && let Some(snap) = snapshot {
        let monsters = picks.monsters.iter().copied().filter(|c| {
            snap.units
                .iter()
                .find(|u| u.key == c.key)
                .is_none_or(|u| !u.corpse && (!u.allied_pet || u.interact))
        });
        pick_world(monsters, picks.objects.iter().copied(), cursor)?
    } else {
        pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), cursor)?
    };
    match hit {
        WorldPick::Object(key) => Some(key),
        WorldPick::Monster(_) => None,
    }
}

/// The stash object under `cursor` among the frame's candidates: the same single pick as `npc_menu::talk_target`,
/// so one press is either an NPC or the stash, never both. `None`: nothing, or a monster (its owners' paths).
pub fn operate_target(picks: &WorldPicks, cursor: [f32; 2]) -> Option<ObjectKey> {
    match pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), cursor)? {
        WorldPick::Object(key) => Some(key),
        WorldPick::Monster(_) => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Game state: re-check before a guard writes
// ---------------------------------------------------------------------------------------------------------------

/// Interactions the client holds now (module policy).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldInteraction {
    pub stash_open: bool,
    pub store_open: bool,
    /// The NPC menu is open (`NpcMenuSession::open`); an asked 0x13 without its 0x27 does not count (module note).
    pub menu: bool,
    pub trading: bool,
}

impl HeldInteraction {
    /// The client holds an interaction: no NPC or stash click is written.
    pub fn busy(self) -> bool {
        self.stash_open || self.store_open || self.menu || self.trading
    }
}

/// The local 0x13 whose 0x27 can open the ordinary NPC menu. The wire only echoes a unit type and GUID.
#[derive(Default)]
pub struct NpcPress {
    pending: Option<PendingNpcPress>,
}

struct PendingNpcPress {
    key: ActorKey,
    level: Option<u16>,
    sent_at: Instant,
}

impl PendingNpcPress {
    fn awaiting(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.sent_at) < Duration::from_millis(CONFIRM_TIMEOUT_MS)
    }
}

impl NpcPress {
    pub fn send(
        &mut self,
        world: &ClientWorld,
        key: ActorKey,
        held: HeldInteraction,
        now: Instant,
        write: impl FnOnce(NpcCommand) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        // Every refusal is said, so a user log shows
        // which gate held the press (they were silent).
        if held.busy() {
            eprintln!("npc menu: press on {key:?} not written: an interaction is held ({held:?})");
            return Ok(());
        }
        if let Some(press) = self.pending.as_ref().filter(|press| press.awaiting(now)) {
            eprintln!("npc menu: press on {key:?} not written: the press on {:?} {} ms ago still awaits its 0x27",
                press.key, now.saturating_duration_since(press.sent_at).as_millis());
            return Ok(());
        }
        let Some(level) = crate::npc_pick::interaction_level(world) else {
            eprintln!("npc menu: press on {key:?} not written: the area level is not identified yet");
            return Ok(());
        };
        let Some(npc) = crate::npc_pick::interact_target(world, key) else {
            eprintln!("npc menu: press on {key:?} not written: not a confirmed NPC in level {level}");
            return Ok(());
        };
        write(NpcCommand::Interact { npc })?;
        eprintln!("npc menu: wrote 0x13 to NPC {npc} ({key:?}) in level {level}");
        self.pending = Some(PendingNpcPress { key, level: Some(level), sent_at: now });
        Ok(())
    }

    /// npc-first-click (`play::npc_approach`): the NPC approach writes one more 0x13 to the same NPC after its
    /// first one went unanswered: that press's wait for its 0x27 ends so the guard takes the new one. A press on
    /// another NPC stays. Returns whether a press was released.
    pub fn release_for_resend(&mut self, key: ActorKey) -> bool {
        if self.pending.as_ref().is_some_and(|press| press.key == key) {
            self.pending = None;
            return true;
        }
        false
    }

    /// An allocation from a prior level still owns its reply until a new send or a matching reply.
    pub fn observe_level(&mut self, level: Option<u16>) {
        if let Some(press) = self.pending.as_mut() {
            press.level = press.level.filter(|previous| Some(*previous) == level);
        }
    }

    pub fn on_info(
        &mut self,
        world: &ClientWorld,
        menu: &mut NpcMenuSession,
        info: &NpcInfo,
        held: HeldInteraction,
    ) -> Option<NpcCommand> {
        let Some(pending) = self.pending.as_ref().filter(|press| info.unit_type == UNIT_MONSTER && press.key.id.0 == info.guid) else {
            eprintln!("npc menu: 0x27 for unit type {} id {} ignored: no press on it is pending (pending {:?})",
                info.unit_type, info.guid, self.pending.as_ref().map(|p| p.key));
            return None;
        };
        let _ = pending;
        let press = self.pending.take()?;
        // The server may walk to a continuously live NPC before it sends 0x27.
        if held.busy() {
            eprintln!("npc menu: 0x27 for {:?} ignored: an interaction is held ({held:?})", press.key);
            return None;
        }
        let level = crate::npc_pick::interaction_level(world);
        if press.level.is_none() || press.level != level {
            eprintln!("npc menu: 0x27 for {:?} ignored: pressed in level {:?}, now {level:?}", press.key, press.level);
            return None;
        }
        let Some(npc) = crate::npc_pick::town_npc(world, press.key) else {
            eprintln!("npc menu: 0x27 for {:?} ignored: no longer a confirmed NPC", press.key);
            return None;
        };
        let opened = menu.on_npc_info(info, |_| Some(npc.class));
        match &opened {
            Err(why) => eprintln!("npc menu: 0x27 for {:?} refused by the menu session: {why:?}", press.key),
            // The recorder's NPC scenes count this line as the menu that opened.
            Ok(_) => eprintln!("npc menu: opened for {:?} class {}", press.key, npc.class),
        }
        opened.ok()
    }
}

/// Why a stash click wrote nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerRefusal {
    /// The stash binding no longer offers this key (another generation, out of town, not selectable).
    NotEligible,
    /// The client already holds an interaction.
    Busy,
}

/// The stash object for `StashGuard::open`, after the live re-check through the binding (the guard then checks
/// open, trade and town again).
pub fn object_target(key: ObjectKey, stash: &StashBinding, facts: WorldFacts, held: HeldInteraction) -> Result<StashObject, PointerRefusal> {
    let object = stash.open_request(key, facts).ok_or(PointerRefusal::NotEligible)?;
    if held.busy() {
        return Err(PointerRefusal::Busy);
    }
    Ok(object)
}

/// The monsters a multi-hit melee strike (Fury) never takes as its next target: NPCs, pets and hirelings. The draw
/// stops the strikes early when no other server monster is in reach (`shapeshift::multi_hit_target`).
#[cfg_attr(not(feature = "world"), allow(dead_code))]
fn multi_hit_exempt(monsters: &crate::monsters::MonsterRegistry, pets: &[d2_gs::hirelings::PetEntry]) -> std::collections::BTreeSet<u32> {
    monsters
        .units()
        .filter(|u| {
            u.class.npc || pets.iter().any(|p| p.pet == u.id.0) || u.unique_info().is_some_and(|i| i.hireling_owner.is_some())
        })
        .map(|u| u.id.0)
        .collect()
}

#[cfg(test)]
mod pet_hover_tests {
    use super::{is_warlock_consume_with, pet_hover};
    use crate::casts::FriendlyTargets;

    #[test]
    fn consume_needs_the_retail_id() {
        assert!(is_warlock_consume_with(Some(381), true));
        assert!(!is_warlock_consume_with(Some(381), false));
        assert!(!is_warlock_consume_with(Some(380), true));
        assert!(!is_warlock_consume_with(None, true));
    }

    /// Authored skills.txt in the installed shape (row = `*Id`): 0 Attack (no flag),
    /// 1 an ally skill, 2 a pet skill.
    #[test]
    fn pets_hover_only_with_the_matching_hand() {
        let t = FriendlyTargets::parse("skill	*Id	TargetAlly	TargetPet
Attack	0		
Ally	1	1	
Pet	2		1
");
        assert_eq!(t.hands([Some(0), Some(0)]), (false, false));
        assert_eq!(t.hands([Some(1), None]), (true, false));
        assert_eq!(t.hands([Some(0), Some(2)]), (false, true));
        // own hireling: only a TargetPet hand
        assert!(!pet_hover((false, false), true, false));
        assert!(!pet_hover((true, false), true, true));
        assert!(pet_hover((false, true), true, false));
        // a party member's pet: only a TargetAlly hand
        assert!(pet_hover((true, false), false, true));
        assert!(!pet_hover((false, true), false, true));
        // another player's pet outside the party: never
        assert!(!pet_hover((true, true), false, false));
    }
}

#[cfg(test)]
mod tests {
    //! Authored fixtures: monstats / monstats2 rows in the installed shape (akara class 148 with `isSel` 1 as
    //! installed, fallen1 class 19 as in `monster_view::tests`), 0xAC packets, and screen rectangles that
    //! stand in for one host frame's drawn bounds (test fixture, not a fallback).
    use super::*;

    #[cfg(feature = "world")]
    #[test]
    #[ignore = "installed game files and a fresh process for the shared warp light state"]
    fn den_cursor_reports_the_assigned_warp_to_the_light_host() {
        use crate::portal_pick::{PortalBinding, Tables, hover_label_from};
        use crate::presentation::world_view::{FrameBounds, frame_picks_from};
        use d2r_render::{object_pick::actors::door_anim, world_host::warp_light};

        d2r_assets::gamefiles::require();
        let mut binding = PortalBinding::new(Tables::from_active().unwrap());
        binding.on_event(&WorldEvent::UnloadComplete, Some(2));
        assert!(binding.on_frame(&[0x09, 5, 77, 0, 0, 0, 3, 0xf6, 1, 0x57, 2]));
        let mut input = ObjectInput::default();
        input.rotate();
        let mut frame = binding.frame();
        let key = frame.regions[0].key;
        assert_eq!(frame.regions[0].roomtile.as_deref(), Some("Act 1 Wilderness to Cave Floor R"));
        frame.regions[0].lit = None; // A named room tile can light independently of mesh highlighting.
        input.publish_frame(frame);
        let snap = PointerSnapshot {
            player: Some(Position { x: 500, y: 600 }),
            objects: binding.pickables(),
            ..Default::default()
        };
        let size = [1920., 1080.];
        let picks = frame_picks_from(&input, Some(&snap), Some(&FrameBounds::default()), size, None).unwrap();
        let r = picks.objects[0].rect;
        let cursor = [r.x + r.w * 0.5, r.y + r.h * 0.5];
        assert_eq!(object_hover_with_snapshot(Some(&snap), &picks, cursor, &[r]), None);
        let winner = object_hover_with_snapshot(Some(&snap), &picks, cursor, &[]).unwrap();
        assert_eq!(winner, key);

        let at = std::cell::Cell::new(None);
        let floor = |x: f32, z: f32| {
            at.set(Some([x, z]));
            Some(1.0)
        };
        let mut sources = Default::default();
        let focus = [840., 1., 590.];
        let stale = ObjectKey { generation: key.generation + 1, ..key };
        assert!(hover_label_from(&input, Some(&snap), size, None, stale).is_none());
        warp_light::lights(&mut sources, focus, &floor, door_anim::now());
        assert_eq!(at.get(), None);

        // Sample at frame start so scheduling delays cannot consume the hover hold.
        let now = door_anim::now();
        let label = hover_label_from(&input, Some(&snap), size, None, winner).unwrap();
        assert_eq!(label.0, "To The Den of Evil");
        warp_light::lights(&mut sources, focus, &floor, now);
        assert_eq!(at.get(), Some([844., 588.]), "focus plus twice the signed subtile delta");

        // Live hover with a moving predicted hero subtile keeps the warp anchored at the exact same plan HD point
        // even while the confirmed server integer position lags behind `move_focus`, and `clear_warp_hover` drops it.
        let predicted = [501.5_f32, 599.25_f32];
        let moved_focus = [focus[0] + (predicted[0] - 500.0) * 2.0, focus[1], focus[2] + (predicted[1] - 600.0) * 2.0];
        let label = crate::portal_pick::hover_label_with_hero(&input, Some(&snap), size, Some(predicted), Some(predicted), true, winner).unwrap();
        assert_eq!(label.0, "To The Den of Evil");
        at.set(None);
        let lit = warp_light::lights(&mut sources, moved_focus, &floor, now + 1.0 / 60.0);
        assert_eq!(lit, 1, "moving predicted hero keeps the warp light active without jitter");
        crate::portal_pick::clear_warp_hover();
    }

    #[test]
    fn interactable_npc_outside_the_town_list_shows_only_its_name() {
        assert!(name_only_npc(true, true, false, false), "Ancient statue: npc + interact, not a town NPC");
        assert!(!name_only_npc(true, true, true, false), "a town NPC keeps the town hover");
        assert!(!name_only_npc(true, false, false, false), "npc without interact: unchanged");
        assert!(!name_only_npc(false, false, false, false), "a monster keeps the monster bar");
        assert!(!name_only_npc(true, true, false, true), "a corpse keeps the corpse hover");
    }
    use std::collections::HashSet;

    use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
    use d2_gs::monsters::{decode, mode, MonsterPacket, ServerUnitId, OP_ASSIGN};

    struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
    impl MonsterFiles for Fake {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.1.contains(rel)
        }
    }

    const MONSTATS: &str = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tnpc\tinteract\tinTown\n\
        fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\t\t\t\n\
        akara\t148\takara\tAkara\takara\tPS\t1\t1\t1\t1\n";
    const MONSTATS2: &str = "Id\tisSel\talSel\tnoSel\tshiftSel\tcorpseSel\n\
        fallen1\t1\t0\t0\t0\t1\n\
        akara\t1\t0\t0\t0\t0\n";

    fn registry() -> crate::monsters::MonsterRegistry {
        let strings = br#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"Akara","enUS":"Akara"}]"#;
        let hd = br#"{"fallen1":"fallen1","akara":"akara"}"#;
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, MONSTATS.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        let exists = [cat::entity_path(EntityFolder::Enemy, "fallen1"), cat::entity_path(EntityFolder::Npc, "akara")].into_iter().collect();
        crate::monsters::MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))))
    }

    fn feed(r: &mut crate::monsters::MonsterRegistry, bytes: &[u8]) {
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
        p.push(monmode);
        p
    }

    fn key(id: u32, spawn: u32) -> ActorKey {
        ActorKey { id: ServerUnitId(id), spawn }
    }

    #[cfg(feature = "world")]
    #[test]
    fn installed_wolf_fury_strike_counts() {
        use d2r_render::shapeshift::Tables;

        let files = d2r_assets::gamefiles::require();
        let tables = Tables::read(&|path| files.read_io(path).map_err(|e| e.to_string())).unwrap();
        let wolf = tables.forms.iter().find(|f| f.state == 139 && f.monstats == "wolf").unwrap();
        let fury = tables.rewinds.get(&248).expect("Fury must have a rewind rule");
        let (frames, action) = wolf.a1_action.expect("Werewolf Attack1 must have an action marker");
        assert_eq!((frames, action, fury.keep_frame(action)), (13, 7, 2));

        // Use an independent expected count. A duration computed from the same
        // failed calculation would accept a single Attack1 at every rank.
        let ranks = [1u8, 2, 3, 4, 5, 20];
        let counts = ranks.map(|level| fury.strikes(level));
        let evaluated = ranks.map(|level| {
            d2r_game::missile_unit_hit::eval_skill_calc(&fury.calc, &fury.params, i32::from(level), &|_| None).ok()
        });
        assert_eq!(
            counts, [2, 3, 4, 5, 5, 5],
            "Fury ranks {ranks:?}, evaluated {evaluated:?}, params 5 and 6 {:?}, quoted {}",
            &fury.params[4..6],
            fury.calc.starts_with('"') && fury.calc.ends_with('"'),
        );
    }

    #[test]
    fn multi_hit_exempts_npcs_and_pets() {
        let mut r = registry();
        feed(&mut r, &assign(1, 19, 5000, 5000, 128, mode::NEUTRAL));
        feed(&mut r, &assign(2, 148, 5002, 5000, 128, mode::NEUTRAL));
        feed(&mut r, &assign(3, 19, 5004, 5000, 128, mode::NEUTRAL));
        let pet = d2_gs::hirelings::PetEntry { pet: 3, owner: 9, pet_type: 1, monster_class: 19, name: None };
        let ex = multi_hit_exempt(&r, &[pet]);
        assert_eq!(ex.into_iter().collect::<Vec<_>>(), vec![2, 3], "Akara (npc) and the pet; the Fallen is a target");
        assert!(multi_hit_exempt(&r, &[]).contains(&2) && !multi_hit_exempt(&r, &[]).contains(&3));
    }

    #[test]
    fn ally_aim_owned_pet_requires_both_the_rendered_spawn_and_the_current_roster_assignment() {
        use crate::casts::FriendlyAim;
        use d2_gs::hirelings::PetPacket;

        let mut world = ClientWorld::new("Sage");
        world.player_id = Some(2);
        world.monsters = registry();
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut pointer = PointerProducer::new(selection, StashBinding::new(None), None);
        let town = Arc::new(TownNpcList::default());
        let target = key(27, 1);
        // An own pet hovers only with a TargetPet skill in a hand (authored skills.txt rows).
        pointer.friendly = crate::casts::FriendlyTargets::parse("skill	*Id	TargetAlly	TargetPet
Attack	0		
Pet	1		1
");
        world.hud.right_skill = Some(1);
        let point = Position { x: 5004, y: 5102 };
        let pet_update = |added, owner| WorldEvent::Pet(PetPacket::Update { added, pet_type: 1, monster_class: 19, owner, pet: 27 });
        let spawn = || monster(&assign(27, 19, point.x, point.y, 128, mode::NEUTRAL));
        let remove = || monster(&[0x0a, 1, 27, 0, 0, 0]);
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 1, seed: 3101 });
        step(&mut world, &mut pointer, WorldEvent::WalkVerified {
            position: Position { x: 5000, y: 5100 }, stamina: 1, target_offset: [0, 0],
        });
        step(&mut world, &mut pointer, pet_update(true, 2));
        let first = world.pets.assignment(27).unwrap();
        assert_eq!(pointer.owned_pet_cast_position(&world, target, first), None);
        step(&mut world, &mut pointer, spawn());

        let snap = pointer.publish(&world, &town, 1);
        let view = snap.view([1920., 1080.], ViewPan::Closed).unwrap();
        let hit = Rect::new(900., 390., 160., 220.);
        let objects = ObjectDrawnBounds::new();
        let mut drawn = DrawnBounds::new();
        drawn.insert(target, hit);
        let cursor = [960., 480.];
        let mut picks = world_picks(&snap, &view, DrawnWorld { units: &drawn, objects: &objects }).unwrap();
        let winner = hover(&picks, cursor, &[]).unwrap();
        assert_eq!(owned_pet_cast_target(&snap, winner), Some(FriendlyAim::OwnedPet { actor: target, assignment: first }));
        assert_eq!(pointer.owned_pet_cast_position(&world, target, first), Some(point));
        assert_eq!(cast_target(&snap, &picks, cursor, false), None);
        cursor_picks(&mut picks, cursor, &[]);
        assert!(hover(&picks, cursor, &[]).is_none());
        assert_eq!(pointer.owned_pet_cast_position(&world, key(27, 2), first), None);

        step(&mut world, &mut pointer, pet_update(false, 2));
        assert_eq!(pointer.owned_pet_cast_position(&world, target, first), None);
        step(&mut world, &mut pointer, pet_update(true, 3));
        assert_eq!(pointer.owned_pet_cast_position(&world, target, world.pets.assignment(27).unwrap()), None);
        step(&mut world, &mut pointer, pet_update(true, 2));
        let second = world.pets.assignment(27).unwrap();
        assert_ne!(first, second);
        assert_eq!(owned_pet_cast_target(&snap, winner), Some(FriendlyAim::OwnedPet { actor: target, assignment: first }));
        assert_eq!(pointer.owned_pet_cast_position(&world, target, first), None);
        assert_eq!(pointer.owned_pet_cast_position(&world, target, second), Some(point));
        step(&mut world, &mut pointer, remove());
        step(&mut world, &mut pointer, spawn());
        let replacement = key(27, 2);
        // The re-entered pet (new 0xAC, no new roster update, as the server sends) is still ours.
        assert_eq!(pointer.owned_pet_cast_position(&world, target, second), None);
        assert_eq!(pointer.owned_pet_cast_position(&world, replacement, second), Some(point));
        let snap = pointer.publish(&world, &town, 2);
        let mut drawn = DrawnBounds::new();
        drawn.insert(replacement, hit);
        let picks = world_picks(&snap, &snap.view([1920., 1080.], ViewPan::Closed).unwrap(), DrawnWorld { units: &drawn, objects: &objects }).unwrap();
        let winner = hover(&picks, cursor, &[]).unwrap();
        assert_eq!(owned_pet_cast_target(&snap, winner), Some(FriendlyAim::OwnedPet { actor: replacement, assignment: second }));
        step(&mut world, &mut pointer, pet_update(true, 2));
        let third = world.pets.assignment(27).unwrap();
        assert_eq!(pointer.owned_pet_cast_position(&world, replacement, third), Some(point));
        step(&mut world, &mut pointer, WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit {
            unit_type: 1, unit_id: 27, message: 6, hit_class: 0, life: 0,
        }));
        assert_eq!(pointer.owned_pet_cast_position(&world, replacement, third), None);
    }

    #[test]
    fn normal_pointer_resolves_posed_hits_and_latest_server_lifecycle() {
        use crate::casts::{CastAim, CastFacts, CastGuard, CastPress, PointerCast, PointerDispatch, SkillCosts, targets_corpse};
        use d2_gs::skill_casts::{CastHand, CastTarget};

        let mut world = ClientWorld::new("Sage");
        world.player_id = Some(2);
        world.position = Some(Position { x: 5000, y: 5100 });
        world.monsters = registry();
        world.skills.set_player(2, 1);
        let list = [0x94, 2, 2, 0, 0, 0, 36, 0, 1, 74, 0, 1];
        let (skills, _) = d2_gs::d2gs::decode_world(&list).unwrap().unwrap();
        world.apply(&skills);
        let table: String = (0..=74).map(|id| format!("skill{id}\t{id}\t1\t0\t0\t0\t0\t0\t0\t{}\n", u8::from(id == 74))).collect();
        let costs = SkillCosts::parse(&format!(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tTargetCorpse\n{table}"
        )).unwrap();
        assert!(!targets_corpse(Some(&costs), Some(0)));
        assert!(!targets_corpse(Some(&costs), Some(36)));
        assert!(targets_corpse(Some(&costs), Some(74)));
        let guard = CastGuard::new(Some(costs));

        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut pointer = PointerProducer::new(selection, StashBinding::new(None), None);
        let town = Arc::new(TownNpcList::default());
        let alive = key(27, 1);
        let front_corpse = key(28, 1);
        let act = WorldEvent::ActLoaded { act: 0, area: 1, seed: 3101 };
        step(&mut world, &mut pointer, act);
        step(&mut world, &mut pointer, WorldEvent::WalkVerified { position: Position { x: 5000, y: 5100 }, stamina: 1, target_offset: [0, 0] });
        step(&mut world, &mut pointer, monster(&assign(27, 19, 5004, 5102, 128, mode::NEUTRAL)));
        step(&mut world, &mut pointer, monster(&assign(28, 19, 5006, 5104, 0, mode::DEAD)));
        let snap = pointer.publish(&world, &town, 1);
        let view = snap.view([1920., 1080.], ViewPan::Closed).unwrap();
        let drawn = DrawnBounds::from([
            (alive, Rect::new(900., 390., 160., 220.)),
            (front_corpse, Rect::new(900., 390., 160., 220.)),
        ]);
        let objects = ObjectDrawnBounds::new();
        let frame = || world_picks(&snap, &view, DrawnWorld { units: &drawn, objects: &objects }).unwrap();
        let cursor = [960., 480.];
        let mut empty = frame();
        assert!(hover(&empty, cursor, &[]).is_some(), "broad boxes used to claim the empty cursor");
        cursor_picks(&mut empty, cursor, &[]);
        assert_eq!(frame_target(Some(&snap), Some(&empty), Some(cursor), &[], None), None);
        assert_eq!(cast_target(&snap, &empty, cursor, false), None);

        let mut hit = frame();
        cursor_picks(&mut hit, cursor, &[alive, front_corpse]);
        assert!(frame_target(Some(&snap), Some(&hit), Some(cursor), &[], None).unwrap().corpse);
        assert_eq!(cast_target(&snap, &hit, cursor, false), Some(alive));
        assert_eq!(cast_target(&snap, &hit, cursor, true), Some(front_corpse));
        let mut corpse_only = frame();
        cursor_picks(&mut corpse_only, cursor, &[front_corpse]);
        assert_eq!(cast_target(&snap, &corpse_only, cursor, false), None);
        assert_eq!(cast_target(&snap, &corpse_only, cursor, true), Some(front_corpse));
        // Posed equipment can extend past the broad body box.
        let outside_box = [1061., 480.];
        let mut equipment_hit = frame();
        cursor_picks(&mut equipment_hit, outside_box, &[alive]);
        assert_eq!(cast_target(&snap, &equipment_hit, outside_box, false), Some(alive));

        let point = Position { x: 5008, y: 5105 };
        let identity = pointer.identity();
        let free = CastPress { free: true, ..Default::default() };
        let left = CastPress { left: true, ..free };
        let right = CastPress { right: true, ..free };
        let attack = PointerCast::press(left, Some(alive), Some(point), Some(0), identity, Some((point, true))).unwrap();
        let fire = PointerCast::press(right, Some(alive), Some(point), Some(36), identity, None).unwrap();
        let mut explode = PointerCast::press(right, Some(front_corpse), Some(point), Some(74), identity, None).unwrap();
        explode.capture_corpse_revision(Some(&snap));
        let dispatch = |request: PointerCast, world: &ClientWorld, pointer: &PointerProducer, corpse| {
            request.route_pointer(request.skill, pointer, world, corpse)
        };
        let written = |request: PointerCast, world: &ClientWorld, pointer: &PointerProducer, corpse| {
            let PointerDispatch::Cast(aim) = dispatch(request, world, pointer, corpse) else { return None };
            let unit_at = |kind, id| (kind == 1).then(|| world.monsters.get(ServerUnitId(id)).map(|u| u.position)).flatten();
            let facts = CastFacts { player: world.player_id, position: world.position, left_skill: Some(0),
                right_skill: request.skill, mana: Some(50), skills: &world.skills, unit_at: &unit_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
            let command = guard.plan(&facts, request.hand, aim, request.stand).unwrap().command;
            Some((command.opcode(), command.target))
        };
        let unit = |unit_id| CastTarget::Unit { unit_type: 1, unit_id };
        assert_eq!(written(attack, &world, &pointer, false), Some((0x06, unit(27))));
        assert_eq!(written(fire, &world, &pointer, false), Some((0x0D, unit(27))));
        assert_eq!(written(explode, &world, &pointer, true), Some((0x0D, unit(28))));
        assert_eq!(attack.hand, CastHand::Left);
        assert!(PointerCast::press(left, None, Some(point), Some(0), identity, None).is_none());
        for _ in 0..20 {
            // A subsequent held frame, including after release or when a new live unit moves under the cursor,
            // has no edge. It can never enqueue a repeat command.
            assert!(PointerCast::press(free, Some(alive), Some(point), Some(0), identity, None).is_none());
        }

        // Confirmed movement and HP arrive after the input frame and before dispatch.
        step(&mut world, &mut pointer, WorldEvent::WalkVerified { position: Position { x: 5003, y: 5102 }, stamina: 1, target_offset: [0, 0] });
        assert_eq!(world.monsters.get(alive.id).unwrap().life.0, 128, "sending never changes HP");
        step(&mut world, &mut pointer, WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit {
            unit_type: 1, unit_id: alive.id.0, message: 6, hit_class: 0, life: 0,
        }));
        assert_eq!(world.monsters.get(alive.id).unwrap().life.0, 0);
        assert_eq!(pointer.cast_position(&world, alive, false), None);
        assert_eq!(pointer.cast_position(&world, alive, true), None, "zero HP cannot create a corpse");
        let change_mode = |action| WorldEvent::Monster(MonsterPacket::Action {
            id: alive.id, action, position: point, mode_data: 0, hit_class: 0,
        });
        step(&mut world, &mut pointer, change_mode(8)); // death
        assert_eq!(pointer.cast_position(&world, alive, false), None);
        assert_eq!(pointer.cast_position(&world, alive, true), None);
        assert_eq!(dispatch(attack, &world, &pointer, false), PointerDispatch::Move(point, true));
        assert_eq!(written(fire, &world, &pointer, false), Some((0x0C, CastTarget::Point { x: point.x, y: point.y })));
        step(&mut world, &mut pointer, change_mode(9)); // settled corpse, same generation
        assert_eq!(pointer.cast_position(&world, alive, true), Some(point));
        assert_eq!(dispatch(fire, &world, &pointer, false), PointerDispatch::Cast(CastAim::Point { x: point.x, y: point.y }));
        step(&mut world, &mut pointer, monster(&[0x0a, 1, 27, 0, 0, 0]));
        assert_eq!(pointer.cast_position(&world, alive, true), None);
        step(&mut world, &mut pointer, monster(&assign(27, 19, 5004, 5102, 128, mode::NEUTRAL)));
        assert_eq!(pointer.cast_position(&world, alive, false), None);
        assert!(pointer.cast_position(&world, key(27, 2), false).is_some());
        assert_eq!(dispatch(attack, &world, &pointer, false), PointerDispatch::Move(point, true));
        assert_eq!(dispatch(fire, &world, &pointer, false), PointerDispatch::Cast(CastAim::Point { x: point.x, y: point.y }));
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 1, area: 40, seed: 3102 });
        assert_eq!(dispatch(fire, &world, &pointer, false), PointerDispatch::Ignore);
    }

    #[test]
    fn npc_candidates_come_only_from_the_drawn_frame() {
        let mut r = registry();
        feed(&mut r, &assign(5, 148, 5000, 5100, 128, mode::NEUTRAL)); // Akara at the focus
        feed(&mut r, &assign(6, 19, 5001, 5101, 128, mode::NEUTRAL)); // a Fallen in front of her
        feed(&mut r, &assign(7, 19, 5003, 5103, 128, mode::DEATH)); // dying: not offered
        let mut actors = ActorSync::new();
        actors.sync(&r, 0);
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let stash = StashBinding::new(None);
        let world = crate::world::ClientWorld::new("Sage");
        // Not in town: collide lists no NPC, so nothing may ask a menu (hover and titles stay).
        let snap = PointerSnapshot::build(Some(Position { x: 5000, y: 5100 }), &actors, &selection, &TownNpcList::default(), &stash, WorldFacts::of(&world), 0);
        assert_eq!(snap.units.len(), 2, "the dying unit is left out");
        assert!(snap.objects.is_empty(), "no stash geometry: no object");
        let akara = snap.units.iter().find(|u| u.key == key(5, 1)).unwrap();
        assert!(akara.hoverable && !akara.interact);
        assert_eq!(akara.title.as_ref().map(|t| t.name.as_str()), Some("Akara"));

        let view = snap.view([1920., 1080.], ViewPan::Closed).unwrap();
        assert!(PointerSnapshot::default().view([1920., 1080.], ViewPan::Closed).is_none(), "no player: no camera");
        let objects = ObjectDrawnBounds::new();
        let mut units = DrawnBounds::new();
        let cursor = [960., 500.];
        let frame = |u: &DrawnBounds| world_picks(&snap, &view, DrawnWorld { units: u, objects: &objects }).unwrap();
        assert_eq!(frame(&units), WorldPicks::default(), "nothing drawn: no candidate");
        assert_eq!(hover(&frame(&units), cursor, &[]), None);
        // A drawn unit the snapshot does not offer (the dying Fallen) gives no candidate.
        units.insert(key(7, 1), Rect::new(0., 0., 1920., 1080.));
        assert!(frame(&units).monsters.is_empty());
        units.clear();
        units.insert(key(5, 1), Rect::new(900., 400., 120., 200.));
        let picks = frame(&units);
        let picked = hover(&picks, cursor, &[]);
        assert_eq!(picked, Some(WorldPick::Monster(key(5, 1))));
        assert_eq!(hover_title(&snap, picked).map(|t| t.name), Some("Akara".to_string()));
        assert_eq!(operate_target(&picks, cursor), None, "an NPC is not the stash");
        // The Fallen drawn over her is in front (larger classic depth) and takes the pointer.
        units.insert(key(6, 1), Rect::new(930., 450., 60., 100.));
        assert_eq!(hover(&frame(&units), cursor, &[]), Some(WorldPick::Monster(key(6, 1))));
        // A panel over the cursor takes the pointer first; an unresolved pan gives no candidates at all.
        assert_eq!(hover(&frame(&units), cursor, &[Rect::new(0., 0., 1000., 1000.)]), None);
        let unresolved = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Unresolved).unwrap();
        assert_eq!(world_picks(&snap, &unresolved, DrawnWorld { units: &units, objects: &objects }), None);
    }

    /// End to end over one authored frame: wire packets -> registry -> actors -> published pointer snapshot -> the
    /// host's drawn rectangles -> picks -> the window's cursor, cover and title (`frame_target`).
    #[test]
    fn frame_title_follows_the_drawn_live_hover() {
        use d2_gs::monsters::{OP_REMOVE_UNIT, UNIT_MONSTER};
        let mut r = registry();
        feed(&mut r, &assign(5, 148, 5000, 5100, 128, mode::NEUTRAL)); // Akara
        feed(&mut r, &assign(6, 19, 5001, 5101, 128, mode::NEUTRAL)); // a Fallen in front of her
        let mut actors = ActorSync::new();
        actors.sync(&r, 0);
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let (stash, world) = (StashBinding::new(None), crate::world::ClientWorld::new("Sage"));
        let player = Some(Position { x: 5000, y: 5100 });
        let mut views = PointerViews::default();
        let build = |actors: &ActorSync| PointerSnapshot::build(player, actors, &selection, &TownNpcList::default(), &stash, WorldFacts::of(&world), 0);
        let first = views.publish(build(&actors));
        let (size, cursor) = ([1920., 1080.], [960., 500.]);
        let view = first.view(size, ViewPan::Closed).unwrap();
        let objects = ObjectDrawnBounds::new();
        let mut drawn = DrawnBounds::new();
        drawn.insert(key(5, 1), Rect::new(900., 400., 120., 200.));
        drawn.insert(key(6, 1), Rect::new(930., 450., 60., 100.));
        let picks = world_picks(&first, &view, DrawnWorld { units: &drawn, objects: &objects }).unwrap();
        let name = |t: Option<TargetView>| t.map(|t| t.name);
        let at = |p: [f32; 2], over_ui: bool| window_cursor(p, size, over_ui);

        // The front unit of the drawn frame.
        assert_eq!(name(frame_target(Some(&*first), Some(&picks), at(cursor, false), &[], None)), Some("Fallen".into()));
        // Panel cover (a covering rectangle, or a panel / HUD flag from the window): no title.
        assert_eq!(frame_target(Some(&*first), Some(&picks), at(cursor, false), &[Rect::new(0., 0., 1000., 1000.)], None), None);
        assert_eq!(frame_target(Some(&*first), Some(&picks), at(cursor, true), &[], None), None);
        // Cursor leave (`[-1, -1]`) and the output edge: no title.
        assert_eq!((at([-1., -1.], false), at([1920., 500.], false), at([0., 0.], false)), (None, None, Some([0., 0.])));
        assert_eq!(frame_target(Some(&*first), Some(&picks), at([-1., -1.], false), &[], None), None);
        // A live pointer without a drawn frame: no title, and the published target is not used.
        let offline = TargetView { name: "Offline".into(), life: 1., rank: crate::presentation::TargetRank::Normal, corpse: false, descriptor: None, immunity_masks: [0; 3] };
        assert_eq!(frame_target(Some(&*first), None, at(cursor, false), &[], Some(&offline)), None);
        // Offline preview: no published pointer, the published target as is (picks and cursor ignored).
        assert_eq!(frame_target(None, Some(&picks), None, &[], Some(&offline)), Some(offline.clone()));
        assert_eq!(frame_target(None, None, at(cursor, false), &[], None), None);

        // Despawn and id reuse: id 6 removed and reassigned as Akara's class. The frame drawn before the change
        // still holds key (6, 1): it is dropped, and the unit behind it (Akara, id 5) takes the pointer.
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&6u32.to_le_bytes());
        feed(&mut r, &remove);
        feed(&mut r, &assign(6, 148, 5001, 5101, 128, mode::NEUTRAL));
        actors.sync(&r, 10);
        let second = views.publish(build(&actors));
        assert!(!Arc::ptr_eq(&first, &second), "a changed world publishes a new snapshot");
        assert!(second.units.iter().any(|u| u.key == key(6, 2)) && !second.units.iter().any(|u| u.key == key(6, 1)));
        let stale = WorldPicks { monsters: picks.monsters.iter().copied().filter(|c| c.key == key(6, 1)).collect(), objects: Vec::new() };
        assert_eq!(frame_target(Some(&*second), Some(&stale), at(cursor, false), &[], None), None, "only the stale key drawn: nothing");
        assert_eq!(name(frame_target(Some(&*second), Some(&picks), at(cursor, false), &[], None)), Some("Akara".into()));
        // The next drawn frame has the new key: its own title.
        drawn.remove(&key(6, 1));
        drawn.insert(key(6, 2), Rect::new(930., 450., 60., 100.));
        let next = world_picks(&second, &view, DrawnWorld { units: &drawn, objects: &objects }).unwrap();
        let only_new = WorldPicks { monsters: next.monsters.iter().copied().filter(|c| c.key == key(6, 2)).collect(), objects: Vec::new() };
        assert_eq!(name(frame_target(Some(&*second), Some(&only_new), at(cursor, false), &[], None)), Some("Akara".into()));
        assert_eq!(frame_target(Some(&*first), Some(&only_new), at(cursor, false), &[], None), None, "a new key is unknown to the old snapshot");
    }

    fn step(world: &mut ClientWorld, p: &mut PointerProducer, event: WorldEvent) {
        world.apply(&event);
        p.on_event(&event, world);
    }

    #[test]
    fn locked_chest_title_follows_the_current_assignment() {
        use crate::door_pick::{DoorBinding, container_definitions, extra_containers_on};
        use crate::object_labels::ObjectLabelCatalog;
        use d2_gs::d2gs::decode_world_typed;

        let table = concat!(
            "Class\tName\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tSubClass\tLockable\n",
            "Box\tbox\tbx\t1\t0\t0\t0\t0\t0\t0\t0\t1\t1\t-60\t4\t0\t8\t1\n",
            "Other\tbox\tot\t1\t0\t0\t0\t0\t0\t0\t0\t1\t1\t-60\t4\t0\t8\t1\n",
        );
        let index = r#"{
            "box": { "asset_path": "chests" },
            "other": { "asset_path": "caskets" }
        }"#;
        let catalog = |json: &str| ObjectLabelCatalog::parse(json.as_bytes(), "test").unwrap();
        let titles = r#"[{"Key":"box","test":"A"},{"Key":"lockedchest","test":"B"}]"#;
        let mut p = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        p.doors = DoorBinding::new(container_definitions(table, index).unwrap());
        p.object_label_catalog = catalog(titles);
        let mut world = ClientWorld::new("Sage");
        let town = Arc::new(TownNpcList::default());
        let mut publish = |p: &mut PointerProducer, bytes: &[u8]| {
            let (event, len) = decode_world_typed(bytes).unwrap().unwrap();
            assert_eq!(len, bytes.len());
            step(&mut world, p, event);
            p.publish(&world, &town, 0)
        };
        let assign = |record, flags| [0x51, 2, 42, 0, 0, 0, record, 0, 25, 0, 32, 0, 0, flags];
        let state = |mode| [0x0e, 2, 42, 0, 0, 0, 3, 1, mode, 0, 0, 0];
        let row = crate::stash_pick::ObjectRow::parse(table, 0).unwrap();
        let ordinary = catalog(titles).resolve(&row).unwrap();
        let locked = catalog(r#"[{"Key":"box","test":"B"}]"#).resolve(&row).unwrap();
        let first = publish(&mut p, &assign(0, 0x83));
        let key = first.objects[0].key;
        assert_eq!(first.object_labels[&key], locked);
        for mode in [1, 2] {
            let snap = publish(&mut p, &state(mode));
            assert!(snap.objects.is_empty() && snap.object_labels.is_empty());
        }
        assert_eq!(publish(&mut p, &state(0)).object_labels[&key], locked);
        assert!(publish(&mut p, &[0x0a, 2, 42, 0, 0, 0]).objects.is_empty());
        for (flags, expected) in [(0, &ordinary), (0x80, &locked), (3, &ordinary)] {
            let snap = publish(&mut p, &assign(0, flags));
            assert_eq!(snap.objects.len(), 1);
            assert!(!snap.object_labels.contains_key(&key));
            assert_eq!(&snap.object_labels[&snap.objects[0].key], expected);
        }
        let other = publish(&mut p, &assign(1, 0x80));
        assert_eq!(other.object_labels.get(&other.objects[0].key), extra_containers_on().then_some(&ordinary));
        assert!(publish(&mut p, &assign(60, 0x85)).objects.is_empty());

        for (json, expected) in [
            (r#"[{"Key":"box","test":"A"}]"#, Some(&ordinary)),
            (r#"[{"Key":"box","test":"A"},{"Key":"lockedchest","test":" "}]"#, Some(&ordinary)),
            (r#"[{"Key":"box","test":"A"},{"Key":"lockedchest","test":"B"},{"Key":"lockedchest","test":"B"}]"#, Some(&ordinary)),
            (r#"[{"Key":"lockedchest","test":"B"}]"#, Some(&locked)),
            ("[]", None),
        ] {
            p.object_label_catalog = catalog(json);
            let snap = publish(&mut p, &assign(0, 0x80));
            assert_eq!(snap.object_labels.get(&snap.objects[0].key), expected);
        }
        p.object_label_catalog = catalog(titles);
        for objects in [table.replace("Lockable", "Unused"), table.replace("\t1\n", "\t0\n"), table.replace("\t1\n", "\t?\n")] {
            p.doors = DoorBinding::new(container_definitions(&objects, index).unwrap());
            let snap = publish(&mut p, &assign(0, 0x80));
            assert_eq!(snap.object_labels[&snap.objects[0].key], ordinary);
        }
    }

    #[cfg(feature = "world")]
    #[test]
    fn installed_locked_chest_hover_uses_assignment_and_object_strings() {
        use crate::object_labels::{ObjectLabelCatalog, rendered_label_why};
        use crate::stash_pick::{HD_OBJECTS, OBJECTS_TXT};
        use d2_gs::d2gs::decode_world_typed;

        let files = d2r_assets::gamefiles::require();
        let objects = files.read(OBJECTS_TXT).expect("installed objects.txt");
        let index = files.read(HD_OBJECTS).expect("installed HD object index");
        let definitions = crate::door_pick::container_definitions(
            &String::from_utf8_lossy(&objects),
            &String::from_utf8_lossy(&index),
        ).unwrap();
        let chest = &definitions[&139];
        assert_eq!(chest.path, "data/hd/objects/chests/chest_outdoor_1.json");
        assert_eq!(chest.row.class, "ChestOutdoor1");
        assert_eq!(chest.row.name, "chest");
        assert_eq!(chest.row.name_offset, -60);
        assert_eq!(&chest.row.selectable[..3], &[true, false, false]);

        // Read exact keys independently of the catalog, including its fallback paths.
        let bytes = files.read(crate::portal_pick::OBJECT_STRINGS).expect("installed object strings");
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).unwrap();
        assert_eq!(crate::wire::strings::LANGUAGE, "enUS");
        let english = |key: &str| {
            let mut matches = rows.iter().filter(|row| row["Key"].as_str() == Some(key));
            let row = matches.next().unwrap_or_else(|| panic!("missing {key}"));
            assert!(matches.next().is_none(), "ambiguous {key}");
            let text = row["enUS"].as_str().unwrap_or_else(|| panic!("no English for {key}"));
            assert!(!text.trim().is_empty(), "blank English for {key}");
            text.to_owned()
        };
        let ordinary = english(&chest.row.name);
        let locked = english("lockedchest");
        assert_ne!(ordinary, locked);

        let mut p = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        p.doors = crate::door_pick::DoorBinding::from_active();
        p.object_label_catalog = ObjectLabelCatalog::from_active();
        p.rotate_object_inputs();
        let mut world = ClientWorld::new("Sage");
        world.position = Some(Position { x: 25, y: 31 });
        let town = Arc::new(TownNpcList::default());
        let mut publish = |p: &mut PointerProducer, raw: &[u8]| {
            let (event, len) = decode_world_typed(raw).unwrap().unwrap();
            assert_eq!(len, raw.len());
            step(&mut world, p, event);
            p.on_frame(raw);
            p.publish(&world, &town, 0)
        };
        let assign = |record, flags| [0x51, 2, 1, 2, 3, 4, record, 0, 25, 0, 32, 0, 0, flags];
        let state = |mode| [0x0e, 2, 1, 2, 3, 4, 3, 1, mode, 0, 0, 0];
        let raw = assign(139, 0x83);
        assert!(decode_world_typed(&raw[..13]).unwrap().is_none());
        let Some((WorldEvent::Object(a), 14)) = decode_world_typed(&raw).unwrap() else { panic!("object assignment") };
        assert_eq!((a.guid, a.class, a.mode, a.interact_type), (0x0403_0201, 139, 0, 0x83));

        // Only the drawn frame is synthetic. Use the published object's generation for both suppliers.
        let query = |snap: &PointerSnapshot, expected: &str| {
            assert_eq!(snap.objects.len(), 1);
            let key = snap.objects[0].key;
            assert_eq!(key.guid, 0x0403_0201);
            let supplier = key.supplier_key().unwrap();
            let picks = WorldPicks {
                objects: vec![PickCandidate { key, rect: Rect::new(80., 90., 40., 50.), depth: 2., selectable: true }],
                ..Default::default()
            };
            assert_eq!(hover(&picks, [100., 110.], &[]), Some(WorldPick::Object(key)));
            let extent = [1920., 1080.];
            let (text, anchor) = rendered_label_why(
                key, snap, &picks, &[(supplier, [80., 90., 40., 50.])], &[(supplier, [106., 150.])], extent,
            ).unwrap();
            assert_eq!(text, expected);
            assert_eq!(anchor, [106., 150. - 60. * snap.view(extent, ViewPan::Closed).unwrap().scale()]);
            key
        };
        let first = query(&publish(&mut p, &raw), &locked);
        for mode in [1, 2] {
            let snap = publish(&mut p, &state(mode));
            assert!(snap.objects.is_empty() && snap.object_labels.is_empty());
            assert!(p.doors.chest_label_row(first).is_none());
        }
        assert_eq!(query(&publish(&mut p, &state(0)), &locked), first);
        let removed = publish(&mut p, &[0x0a, 2, 1, 2, 3, 4]);
        assert!(removed.objects.is_empty() && removed.object_labels.is_empty());
        let mut previous = first;
        for (flags, expected) in [(0, &ordinary), (0x80, &locked), (3, &ordinary)] {
            let snap = publish(&mut p, &assign(139, flags));
            let current = query(&snap, expected);
            assert_ne!(current, previous);
            assert!(p.doors.chest_label_row(previous).is_none());
            previous = current;
        }

        let sewer = &definitions[&246].row;
        assert_eq!(sewer.name, "ratnest");
        let base = p.object_label_catalog.resolve(sewer).expect("installed sewer chest title");
        let snap = publish(&mut p, &assign(246, 0x80));
        assert_eq!(snap.objects.len(), 1);
        assert_eq!(snap.object_labels[&snap.objects[0].key], base);
    }

    #[test]
    fn installed_sewer_stairs_marker_follows_confirmed_mode_and_reassignment() {
        use crate::automap_marks::{Kind, Mark};
        use crate::portal_pick::{PortalBinding, Tables};
        use d2_gs::d2gs::decode_world_typed;

        d2r_assets::gamefiles::require();
        let tables = Tables::from_active().expect("installed object tables");
        assert_eq!(tables.objects[&366].automap, 223);
        assert_eq!(tables.objects[&74].automap, 223);
        let mut p = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        p.portals = PortalBinding::new(tables);
        p.doors = crate::door_pick::DoorBinding::from_active();
        p.rotate_object_inputs();
        let mut world = ClientWorld::new("Sage");
        let town = Arc::new(TownNpcList::default());
        let load = || WorldEvent::ActLoaded { act: 2, area: 75, seed: 3 };
        let feed = |world: &mut ClientWorld, p: &mut PointerProducer, raw: &[u8]| {
            let (event, len) = decode_world_typed(raw).unwrap().unwrap();
            assert_eq!(len, raw.len());
            step(world, p, event);
            p.on_frame(raw);
        };
        let assign = |record: u16, mode| {
            let [lo, hi] = record.to_le_bytes();
            [0x51, 2, 42, 0, 0, 0, lo, hi, 0xf6, 1, 0x58, 2, mode, 0]
        };
        let state = |mode| [0x0e, 2, 42, 0, 0, 0, 3, 1, mode, 0, 0, 0];
        let check = |p: &mut PointerProducer, world: &ClientWorld, visible: bool| {
            let snap = p.publish(world, &town, 0);
            let expected = Mark {
                subtile: [502., 600.], walk: None,
                kind: Kind::ObjectCel { cel: 223, replace_static: Some(223) },
            };
            assert_eq!(snap.automap_marks.as_slice(), visible.then_some(expected).as_slice());
        };
        step(&mut world, &mut p, load());
        feed(&mut world, &mut p, &[0x07, 100, 0, 120, 0, 92]);
        feed(&mut world, &mut p, &state(2));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &assign(366, 0));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &state(2));
        check(&mut p, &world, true);
        feed(&mut world, &mut p, &state(0));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &state(1));
        assert!(p.portals.advance_at(Instant::now() + std::time::Duration::from_secs(10)));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &state(2));
        check(&mut p, &world, true);
        feed(&mut world, &mut p, &[0x0a, 2, 42, 0, 0, 0]);
        feed(&mut world, &mut p, &state(2));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &assign(366, 2));
        check(&mut p, &world, true);
        feed(&mut world, &mut p, &assign(366, 0));
        check(&mut p, &world, false);
        feed(&mut world, &mut p, &assign(74, 0));
        check(&mut p, &world, true);
        step(&mut world, &mut p, WorldEvent::UnloadComplete);
        check(&mut p, &world, false);
        step(&mut world, &mut p, load());
        feed(&mut world, &mut p, &assign(366, 2));
        check(&mut p, &world, true);
        step(&mut world, &mut p, load());
        check(&mut p, &world, false);
    }

    #[test]
    fn hidden_door_cursor_follows_the_live_assignment_and_shown_mode() {
        use crate::door_pick::{DoorBinding, DoorHoverRelay, door_definitions};
        use crate::portal_pick::{PortalBinding, Tables, OBJECT_STRINGS, label_in};
        use crate::presentation::{Action, world_view::{FrameBounds, frame_picks_from}};
        use crate::stash_pick::{HD_OBJECTS, OBJECTS_TXT};
        use crate::wire::commands::WireCommand;
        use d2_gs::area_state::RoomMessage;
        use d2_gs::world_objects::ObjectAssign;

        // Installed selection flags and transition lengths, authored screen rectangles standing in
        // for the host's projections. Nothing sets a scripted hover or supplies a drawn leaf.
        let files = d2r_assets::gamefiles::require();
        let objects = files.read(OBJECTS_TXT).unwrap();
        let index = files.read(HD_OBJECTS).unwrap();
        let objects = String::from_utf8_lossy(&objects);
        let mut tables = Tables { door_rows: crate::door_state::door_rows(&objects).unwrap(), ..Default::default() };
        tables.add_strings(&files.read(OBJECT_STRINGS).unwrap(), "enUS").unwrap();
        let open_title = tables.by_key["ODoor"].clone();
        let blocked_title = tables.by_key["BlockedDoor"].clone();
        assert_eq!(blocked_title, "Blocked Door", "installed enUS BlockedDoor");
        let mut p = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        p.doors = DoorBinding::new(door_definitions(&objects, &String::from_utf8_lossy(&index)).unwrap());
        p.doors.defer_doors(true);
        p.portals = PortalBinding::new(tables);
        p.rotate_object_inputs();
        let town = Arc::new(TownNpcList::default());
        let mut world = ClientWorld::new("Sage");
        world.player_id = Some(2);
        let room = |op, level| WorldEvent::Room(RoomMessage::parse(&[op, 100, 0, 120, 0, level]).unwrap());
        step(&mut world, &mut p, WorldEvent::ActLoaded { act: 0, area: 34, seed: 1 });
        step(&mut world, &mut p, room(0x07, 34));
        step(&mut world, &mut p, WorldEvent::WalkVerified {
            position: Position { x: 500, y: 600 }, stamina: 1, target_offset: [0, 0],
        });
        let assign_door = |record, mode| {
            WorldEvent::Object(ObjectAssign::parse(&[0x51, 2, 42, 0, 0, 0, record, 0, 0xf6, 1, 0x58, 2, mode, 0]).unwrap())
        };
        let state = |target, mode| [0x0e, 2, 42, 0, 0, 0, 3, target, mode, 0, 0, 0];
        let size = [1920., 1080.];
        let cursor = [1000., 400.];
        let frame = |p: &PointerProducer, snap: &PointerSnapshot, key: ObjectKey, record, mode| {
            let bounds = FrameBounds {
                hidden_doors: vec![(key.supplier_key().unwrap(), record, mode, [940., 320., 120., 200.])],
                ..Default::default()
            };
            frame_picks_from(&p.object_input, Some(snap), Some(&bounds), size, None).unwrap()
        };
        step(&mut world, &mut p, assign_door(16, 2));
        let key = p.doors.key_of(42).unwrap();
        let open = p.publish(&world, &town, 0);
        let picks = frame(&p, &open, key, 16, 2);
        let winner = hover(&picks, cursor, &[]);
        assert_eq!(winner, Some(WorldPick::Object(key)));
        assert_eq!(hover(&picks, [1061., 400.], &[]), None);
        assert_eq!(hover(&picks, cursor, &[Rect::new(980., 390., 50., 50.)]), None);
        assert_eq!(ordinary_target_with_snapshot(Some(&open), &picks, &town, Some(cursor)), winner);
        assert_eq!(object_hover_with_snapshot(Some(&open), &picks, cursor, &[]), Some(key));
        assert_eq!(p.door_press(key), Some(42));
        assert!(open.classic_select.is_empty() && open.object_labels.is_empty());
        let view = open.view(size, ViewPan::Closed).unwrap();
        let label = |p: &PointerProducer| label_in(&p.portals.frame(), &open, &view, key).map(|l| l.0);
        assert_eq!(label(&p).as_deref(), Some("Open Door"));
        let mut relay = DoorHoverRelay::default();
        relay.observe(winner, Instant::now());
        assert_eq!(relay.take_requests(), [Action::Wire(WireCommand::HoverObject { key })]);
        assert_eq!(p.door_hover(key, 1_000), Some(42));
        assert_eq!(p.door_hover(key, 1_500), None);
        assert_eq!(p.door_hover(key, 1_501), Some(42));
        for (ms, mode, title) in [
            (2_100, 5, &blocked_title),
            (2_700, 2, &open_title),
            (3_300, 4, &blocked_title),
            (3_301, 2, &open_title),
        ] {
            p.on_frame(&state(1, mode));
            let snap = p.publish(&world, &town, 1);
            let picks = frame(&p, &snap, key, 16, mode);
            assert_eq!(hover(&picks, cursor, &[]), winner);
            let hovered = object_hover_with_snapshot(Some(&snap), &picks, cursor, &[]).unwrap();
            assert_eq!(hovered, key);
            assert_eq!(label(&p).as_deref(), Some(title.as_str()));
            #[cfg(feature = "world")]
            {
                let shown = crate::portal_pick::hover_label_from(&p.object_input, Some(&snap), size, None, hovered);
                assert_eq!(shown.as_ref().map(|l| l.0.as_str()), Some(title.as_str()), "published mode {mode}");
            }

            // Mode 4 silences the hover relay, but a targetable door still accepts a click.
            let Some(WorldPick::Object(clicked)) =
                ordinary_target_with_snapshot(Some(&snap), &picks, &town, Some(cursor))
            else {
                panic!("no door press in mode {mode}");
            };
            assert_eq!(clicked, hovered);
            assert_eq!(p.portals.press(clicked), None, "the portal branch must not take the door");
            assert_eq!(p.door_press(clicked), Some(42), "mode {mode}");
            assert_eq!(p.door_hover(key, ms).is_some(), mode != 4);
            if matches!(mode, 4 | 5) {
                p.on_frame(&state(0, mode));
                assert_eq!(p.door_press(clicked), None, "target withdrawn before queued press");
                let withdrawn = p.publish(&world, &town, 1);
                let empty = frame(&p, &withdrawn, key, 16, mode);
                assert_eq!(ordinary_target_with_snapshot(Some(&withdrawn), &empty, &town, Some(cursor)), None);
                assert_eq!(object_hover_with_snapshot(Some(&withdrawn), &empty, cursor, &[]), None);
                #[cfg(feature = "world")]
                assert!(label_in(&p.object_input.frame(), &withdrawn, &view, clicked).is_none());
            }
        }
        p.on_frame(&state(0, 2));
        assert_eq!(p.door_press(key), None);
        assert_eq!(p.door_hover(key, 20_000), None);
        let disabled = p.publish(&world, &town, 2);
        assert!(frame(&p, &disabled, key, 16, 2).objects.is_empty());
        assert_eq!(label(&p), None);
        p.on_frame(&state(1, 0));
        let closed = p.publish(&world, &town, 3);
        assert!(frame(&p, &closed, key, 16, 2).objects.is_empty());
        assert_eq!(label(&p).as_deref(), Some("Closed Door"));
        p.on_frame(&state(1, 2));
        let reopened = p.publish(&world, &town, 4);
        assert_eq!(reopened.hidden_doors.get(&key), Some(&(16, 2)), "one-frame door opens immediately");
        p.on_frame(&state(1, 0));
        assert_eq!(p.door_press(key), None, "queued press after the door closed");
        #[cfg(feature = "world")]
        assert!(frame(&p, &reopened, key, 16, 2).objects.is_empty(), "host mode advanced before the snapshot");
        p.on_frame(&state(1, 2));
        step(&mut world, &mut p, room(0x08, 34));
        assert_eq!(p.door_hover(key, 21_000), None);
        step(&mut world, &mut p, room(0x07, 27));
        assert!(p.publish(&world, &town, 5).hidden_doors.is_empty(), "old assignment in a different level");
        assert_eq!(p.door_press(key), None);
        assert_eq!(p.door_hover(key, 21_500), None);
        step(&mut world, &mut p, assign_door(24, 0));
        let next = p.doors.key_of(42).unwrap();
        assert_ne!(next, key);
        let t = Instant::now();
        p.portals.advance_at(t);
        p.on_frame(&state(1, 2));
        p.portals.advance_at(t + Duration::from_millis(80));
        let opening = p.publish(&world, &town, 6);
        assert_eq!(p.portals.doors().mode(42), Some(1));
        assert!(opening.objects.is_empty() && opening.hidden_doors.is_empty());
        assert!(p.portals.frame().regions.is_empty());
        assert_eq!(p.door_press(next), None);
        assert!(p.portals.advance_at(t + Duration::from_millis(120)));
        p.dirty = true;
        let opened = p.publish(&world, &town, 7);
        assert_eq!(hover(&frame(&p, &opened, next, 24, 2), cursor, &[]), Some(WorldPick::Object(next)));
        assert!(frame(&p, &opened, key, 24, 2).objects.is_empty());
        assert_eq!(p.door_press(key), None);
        assert_eq!(p.door_hover(key, 22_000), None);
        step(&mut world, &mut p, monster(&[0x0a, 2, 42, 0, 0, 0]));
        let removed = p.publish(&world, &town, 8);
        assert!(frame(&p, &removed, next, 24, 2).objects.is_empty());
        assert_eq!(p.door_press(next), None);
        assert_eq!(p.door_hover(next, 23_000), None);
        for record in [15, 23, 64, 25] {
            step(&mut world, &mut p, assign_door(record, 2));
            let current = p.doors.key_of(42).unwrap();
            let snap = p.publish(&world, &town, 9);
            assert!(snap.objects.iter().any(|o| o.key == current));
            let hit = hover(&frame(&p, &snap, current, record.into(), 2), cursor, &[]);
            assert_eq!(hit, (record != 25).then_some(WorldPick::Object(current)), "record {record}");
        }
        step(&mut world, &mut p, room(0x07, 34));
        step(&mut world, &mut p, assign_door(16, 2));
        step(&mut world, &mut p, room(0x08, 27));
        assert!(p.publish(&world, &town, 10).hidden_doors.is_empty(), "unknown level at assignment");
        step(&mut world, &mut p, assign_door(16, 2));
        let fresh = p.publish(&world, &town, 11);
        assert_eq!(fresh.hidden_doors.len(), 1);
        step(&mut world, &mut p, WorldEvent::ActLoaded { act: 0, area: 34, seed: 2 });
        assert!(p.publish(&world, &town, 12).hidden_doors.is_empty());
        #[cfg(feature = "world")]
        assert!(frame(&p, &fresh, fresh.objects[0].key, 16, 2).objects.is_empty(), "new object input generation");
    }

    fn telekinesis_hold(origin: crate::casts::PointerCast, item: bool) -> crate::casts::ActiveFireBoltHold {
        use crate::casts::{ActiveFireBoltHold, FireBoltCadence, PointerHoldGesture, PointerHoldKind};
        ActiveFireBoltHold {
            gesture: PointerHoldGesture {
                kind: PointerHoldKind::from_press(&origin).unwrap(), edge: 1,
                weapon_set: crate::presentation::WeaponSet::One, owner: crate::world::SkillOwner::for_test(2, 1),
                world: origin.world.unwrap(), level: Some(2), quick_vk: None,
            },
            weapons: [None; 4],
            cadence: FireBoltCadence::at(0),
            chest_only_objects: origin.itemless_telekinesis(item),
        }
    }

    #[test]
    fn telekinesis_press_dispatch() {
        use crate::casts::{CastAim, CastFacts, CastGuard, CastPress, PointerCast, PointerDispatch,
            TELEKINESIS, active_skill_costs, targets_corpse, targets_item};
        use crate::door_pick::{DoorBinding, container_definitions};
        use crate::ground_pick::GroundKey;
        use crate::live_items::tests::{F, bag_item, bits, code, live};
        use d2_gs::world_objects::ObjectAssign;
        use d2_items::items::{ItemAction, ItemLocation, ItemMode, ItemPacket};

        d2r_assets::gamefiles::require();
        let costs = active_skill_costs().unwrap();
        let guard = CastGuard::new(Some(costs.clone()));
        let mut world = ClientWorld::new("Sage");
        world.player_id = Some(2);
        world.monsters = registry();
        world.items = live();
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut pointer = PointerProducer::new(selection, StashBinding::new(None), None);
        let rows = concat!(
            "Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\t",
            "Selectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tSubClass\n",
            "Box\tbox\t0\tbx\t1\t0\t0\t0\t0\t0\t0\t0\t1\t1\t0\t4\t0\t8\n",
        );
        let index = "{\n  \"box\": { \"asset_path\": \"chests\" }\n}";
        pointer.doors = DoorBinding::new(container_definitions(rows, index).unwrap());
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 2, seed: 1 });
        world.skills.set_player(2, 1);
        let (list, _) = d2_gs::d2gs::decode_world(&[0x94, 2, 2, 0, 0, 0, 43, 0, 1, 90, 0, 1]).unwrap().unwrap();
        step(&mut world, &mut pointer, list);
        let at = Position { x: 30, y: 40 };
        step(&mut world, &mut pointer, monster(&assign(28, 19, at.x, at.y, 128, mode::NEUTRAL)));
        let actor = key(28, 1);
        assert_eq!(pointer.cast_position(&world, actor, false), Some(at));
        let chest = || WorldEvent::Object(ObjectAssign::parse(&[0x51, 2, 42, 0, 0, 0, 0, 0, 30, 0, 40, 0, 0, 0]).unwrap());
        step(&mut world, &mut pointer, chest());
        let object = pointer.doors.key_of(42).unwrap();
        assert_eq!(pointer.door_press(object), Some(42));
        let identity = pointer.identity().unwrap();
        let press = |skill, target, object_target, shift| {
            let input = CastPress { right: true, free: true, shift, ..Default::default() };
            let mut cast = PointerCast::press(input, target, Some(at), Some(skill), Some(identity), None).unwrap();
            cast.object_target = object_target;
            cast
        };
        let dispatch = |cast: PointerCast, current, p: &PointerProducer, w: &ClientWorld| {
            assert!(targets_item(Some(costs), current));
            cast.route_pointer_with_item(current, p, w, targets_corpse(Some(costs), current), targets_item(Some(costs), current))
        };
        let ignore = PointerDispatch::Ignore;
        let hit = press(TELEKINESIS, Some(actor), None, false);
        let open = press(TELEKINESIS, None, Some(object), false);
        let enabled = std::env::var("D2R_TELEKINESIS_OBJECT").map_or(true, |s| s.trim() != "0");
        assert_eq!(crate::casts::telekinesis_object_on(), enabled);
        for cast in [hit, open] {
            assert_eq!(dispatch(cast, Some(90), &pointer, &world), ignore);
            let mut golem = cast;
            golem.skill = Some(90);
            assert_eq!(dispatch(golem, golem.skill, &pointer, &world), ignore);
            let mut old = cast;
            old.world.as_mut().unwrap().seed += 1;
            assert_eq!(dispatch(old, old.skill, &pointer, &world), ignore);
        }

        let drop_item = |w: &mut ClientWorld| {
            w.items.apply(&ItemPacket {
                opcode: 0x9c, action: ItemAction::AddToGround, length: 0, component: 0, item_id: 77, owner: None,
                item: bits(F, ItemMode::Dropping, ItemLocation::Ground { x: at.x, y: at.y }, code(b"hax ")),
            });
        };
        drop_item(&mut world);
        let item = GroundKey { id: 77, spawn: world.items.get(77).unwrap().spawn };
        let check_wire = |cast: PointerCast, w: &ClientWorld, expected: [u8; 9]| {
            let result = dispatch(cast, cast.skill, &pointer, w);
            let PointerDispatch::Cast(aim) = result else { panic!("{cast:?} dispatched as {result:?}") };
            let position = |kind, id| match (kind, id) {
                (1, 28) => pointer.cast_position(w, actor, false),
                (2, 42) => pointer.object_position(id),
                (4, 77) => w.items.get(id).and_then(|it| match it.place {
                    crate::live_items::Place::Ground { x, y } => Some(Position { x, y }),
                    _ => None,
                }),
                _ => None,
            };
            let facts = CastFacts {
                player: w.player_id, position: Some(Position { x: 29, y: 40 }), left_skill: None,
                right_skill: cast.skill, mana: Some(100), skills: &w.skills, unit_at: &position,
                in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2],
            };
            let plan = guard.plan(&facts, cast.hand, aim, cast.stand).unwrap();
            assert_eq!(plan.command.encode(), expected);
            if cast.skill == Some(43) && cast.ground_item.is_none() && crate::casts::all_skills_hold_on() {
                let hold = telekinesis_hold(cast, true);
                assert!(hold.chest_only_objects);
                assert_eq!(cast.route_active_repeat(&hold, &pointer, w, false), result);
                let mut wire = expected;
                wire[0] = if cast.stand { 0x11 } else { 0x10 };
                let planned = guard.plan_pointer_hold(&facts, hold.gesture.kind, aim, cast.stand,
                    d2_gs::skill_casts::CastRepeat::Held).unwrap();
                assert_eq!(planned.command.encode(), wire);
            }
        };
        let mut overlaps = [hit, open, press(90, Some(actor), None, false)];
        for cast in &mut overlaps {
            cast.ground_item = Some(item);
            check_wire(*cast, &world, [0x0d, 4, 0, 0, 0, 77, 0, 0, 0]);
        }
        let stale = |w: &ClientWorld| {
            for cast in overlaps {
                assert_eq!(dispatch(cast, cast.skill, &pointer, w), ignore);
            }
        };
        bag_item(&mut world.items, 77, b"hax ", 0, 0);
        assert_eq!(world.items.get(77).unwrap().spawn, item.spawn);
        stale(&world);
        world.items.remove(77);
        stale(&world);
        drop_item(&mut world);
        assert_ne!(world.items.get(77).unwrap().spawn, item.spawn);
        stale(&world);
        world.items.remove(77);

        assert_eq!(hit.route_pointer(hit.skill, &pointer, &world, false),
            PointerDispatch::Cast(CastAim::Unit { unit_type: 1, unit_id: 28 }));
        if enabled {
            check_wire(open, &world, [0x0d, 2, 0, 0, 0, 42, 0, 0, 0]);
        } else {
            assert_eq!(dispatch(open, open.skill, &pointer, &world), ignore);
            assert_eq!(open.route_pointer(open.skill, &pointer, &world, false), ignore);
        }
        check_wire(hit, &world, [0x0d, 1, 0, 0, 0, 28, 0, 0, 0]);
        check_wire(press(43, Some(actor), None, true), &world, [0x0e, 1, 0, 0, 0, 28, 0, 0, 0]);
        for cast in &overlaps[..2] {
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, false), ignore);
        }
        step(&mut world, &mut pointer, chest());
        assert_ne!(pointer.doors.key_of(42), Some(object));
        let wrong_spawn = press(43, Some(key(28, 2)), None, false);
        for cast in [open, wrong_spawn, press(43, None, None, false)] {
            assert_eq!(dispatch(cast, cast.skill, &pointer, &world), ignore);
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, false), ignore);
            if crate::casts::all_skills_hold_on() {
                let hold = telekinesis_hold(hit, true);
                assert_eq!(cast.route_active_repeat(&hold, &pointer, &world, false), ignore);
            }
        }
        let bolt = press(36, None, None, false);
        assert_eq!(bolt.route_pointer(bolt.skill, &pointer, &world, false),
            PointerDispatch::Cast(CastAim::Point { x: at.x, y: at.y }));
    }

    #[test]
    fn telekinesis_press_without_item_metadata_has_no_point_fallback() {
        use crate::casts::{CastPress, PointerCast, PointerDispatch, PointerHoldGesture, PointerHoldKind, TELEKINESIS};
        let mut world = ClientWorld::new("Sage");
        let mut pointer = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 2, seed: 1 });
        let input = CastPress { right: true, free: true, ..Default::default() };
        let cast = PointerCast::press(input, None, Some(Position { x: 30, y: 40 }),
            Some(TELEKINESIS), pointer.identity(), None).unwrap();
        assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, false), PointerDispatch::Ignore);
        if crate::casts::all_skills_hold_on() {
            let gesture = PointerHoldGesture {
                kind: PointerHoldKind::RightGeneric { skill: TELEKINESIS }, edge: 1,
                weapon_set: crate::presentation::WeaponSet::One, owner: crate::world::SkillOwner::for_test(2, 1),
                world: pointer.identity().unwrap(), level: Some(2), quick_vk: None,
            };
            assert_eq!(PointerHoldKind::from_press(&cast), Some(gesture.kind));
            assert_eq!(cast.route_hold_repeat_for_world(gesture, &pointer, &world, false), PointerDispatch::Ignore);
        }
    }

    #[test]
    fn telekinesis_press_menu_boundaries() {
        use crate::casts::{CastAim, CastPress, PointerCast, PointerDispatch};
        use crate::ground_pick::GroundKey;
        use crate::live_items::tests::{F, bits, code, live};
        use d2_items::items::{ItemAction, ItemLocation, ItemMode, ItemPacket};
        use d2_gs::d2gs::decode_world_typed;

        d2r_assets::gamefiles::require();
        let enabled = crate::casts::telekinesis_object_on();
        let ignore = PointerDispatch::Ignore;
        let unit = |unit_type| PointerDispatch::Cast(CastAim::Unit { unit_type, unit_id: 28 });
        let at = Position { x: 5600, y: 4600 };
        for (area, class, mode) in [(2u8, 119u16, 0), (1, 119, 2), (1, 267, 0)] {
            let mut world = ClientWorld::new("Owner");
            world.towns = Some(std::sync::Arc::new(d2_gs::area_state::TownLevels::from_tables(
                b"act\ttown\n0\tAct 1 - Town\n", b"Name\tId\nAct 1 - Town\t1\nAct 1 - Wilderness 1\t2\n",
            ).unwrap()));
            world.monsters = registry();
            world.items = live();
            let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
            let mut pointer = PointerProducer::new(selection, StashBinding::from_active(), None);
            let decode = |raw: &[u8]| decode_world_typed(raw).unwrap().unwrap().0;
            for e in [
                // Act load names the town. The room message below selects the actual level.
                WorldEvent::ActLoaded { act: 0, area: 1, seed: 43 },
                WorldEvent::PlayerAssigned { id: 2, class: 1, name: b"Owner".to_vec(), position: at },
                decode(&[7, 96, 4, 152, 3, area]),
                WorldEvent::LoadComplete,
            ] {
                step(&mut world, &mut pointer, e);
            }
            assert_eq!(world.in_town(), Some(area == 1));
            let [lo, hi] = class.to_le_bytes();
            let assign_menu = || decode(&[0x51, 2, 28, 0, 0, 0, lo, hi, 0xe6, 0x15, 0xf8, 0x11, mode, 0]);
            step(&mut world, &mut pointer, assign_menu());
            let object = if class == 267 {
                pointer.stash().live_stash().unwrap().0
            } else {
                let rows = pointer.stash().live_waypoints();
                assert_eq!((rows[0].2, rows[0].3), (mode, true));
                rows[0].0
            };
            assert!(pointer.object_telekinesis_live(object, &world));
            let input = CastPress { right: true, free: true, ..Default::default() };
            let mut menu = PointerCast::press(input, None, Some(at), Some(43), pointer.identity(), None).unwrap();
            menu.object_target = Some(object);
            let route = |cast: PointerCast, item, p: &PointerProducer, w: &ClientWorld| {
                cast.route_pointer_with_item(cast.skill, p, w, false, item)
            };
            assert_eq!(route(menu, true, &pointer, &world), ignore);
            assert_eq!(route(menu, false, &pointer, &world), if enabled { unit(2) } else { ignore });
            let mut mixed = menu;
            world.items.apply(&ItemPacket {
                opcode: 0x9c, action: ItemAction::AddToGround, length: 0, component: 0, item_id: 28, owner: None,
                item: bits(F, ItemMode::Dropping, ItemLocation::Ground { x: at.x, y: at.y }, code(b"hax ")),
            });
            mixed.ground_item = Some(GroundKey { id: 28, spawn: world.items.get(28).unwrap().spawn });
            assert_eq!(route(mixed, true, &pointer, &world), unit(4));
            let empty = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
            let mut absent = mixed;
            absent.world = None;
            assert_eq!(empty.identity(), None);
            assert_eq!(route(absent, true, &empty, &world), ignore);
            assert_eq!(route(mixed, false, &pointer, &world), ignore);
            if crate::casts::all_skills_hold_on() {
                let item_hold = telekinesis_hold(mixed, true);
                let legacy = telekinesis_hold(menu, false);
                assert!(!item_hold.chest_only_objects && !legacy.chest_only_objects);
                for hold in [&item_hold, &legacy] {
                    let repeat = |sample: PointerCast| sample.route_active_repeat(hold, &pointer, &world, false);
                    assert_eq!(repeat(menu), if enabled { unit(2) } else { ignore });
                    assert_eq!(repeat(mixed), ignore);
                    let mut old = menu;
                    old.world.as_mut().unwrap().seed += 1;
                    assert_eq!(repeat(old), ignore);
                    old = menu;
                    old.skill = Some(90);
                    assert_eq!(repeat(old), ignore);
                    old = menu;
                    old.object_target = None;
                    assert_eq!(repeat(old), ignore);
                }
            }
            world.items.remove(28);
            assert_eq!(route(mixed, true, &pointer, &world), ignore);
            {
                step(&mut world, &mut pointer, monster(&assign(28, 19, at.x, at.y, 128, mode::NEUTRAL)));
                let actor = PointerCast::press(input, Some(key(28, 1)), Some(at), Some(43), pointer.identity(), None).unwrap();
                assert_eq!(route(actor, true, &pointer, &world), unit(1));
                if crate::casts::all_skills_hold_on() {
                    let hold = telekinesis_hold(actor, true);
                    assert!(hold.chest_only_objects);
                    assert_eq!(menu.route_active_repeat(&hold, &pointer, &world, false), ignore);
                }
            }
            step(&mut world, &mut pointer, assign_menu());
            assert!(!pointer.object_telekinesis_live(object, &world));
            if crate::casts::all_skills_hold_on() {
                let hold = telekinesis_hold(menu, false);
                assert_eq!(menu.route_active_repeat(&hold, &pointer, &world, false), ignore);
            }
            for item in [true, false] {
                assert_eq!(route(menu, item, &pointer, &world), ignore);
            }
        }
        let world = ClientWorld::new("Owner");
        let p = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        let at = Some(at);
        let cast = PointerCast::press(CastPress { right: true, free: true, ..Default::default() },
            None, at, Some(43), None, None).unwrap();
        assert_eq!(cast.route_pointer(Some(43), &p, &world, false), ignore);
    }

    #[test]
    fn queued_press_requires_the_picked_death_on_the_same_spawn() {
        use crate::casts::{CastAim, CastPress, PointerCast, PointerDispatch};
        use d2_gs::monsters::Life128;

        let mut world = ClientWorld::new("Sage");
        world.monsters = registry();
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut pointer = PointerProducer::new(selection, StashBinding::new(None), None);
        let town = Arc::new(TownNpcList::default());
        let key = key(28, 1);
        let at = Position { x: 5006, y: 5104 };
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
        step(&mut world, &mut pointer, monster(&assign(key.id.0, 19, at.x, at.y, 0, mode::DEAD)));
        let first = pointer.publish(&world, &town, 1);
        let right = CastPress { right: true, free: true, ..Default::default() };
        let identity = pointer.identity();
        let presses = |snapshot: &PointerSnapshot| [131, 142, 150].map(|skill| {
            let mut cast = PointerCast::press(right, Some(key), None, Some(skill), identity, None).unwrap();
            cast.capture_corpse_revision(Some(snapshot));
            cast
        });
        let old = presses(&first);
        let accepted = PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: key.id.0 });
        for cast in old {
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, true), accepted);
        }
        step(&mut world, &mut pointer, WorldEvent::Monster(MonsterPacket::Stop { id: key.id, position: at, life: Life128(128) }));
        for cast in old {
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, true), PointerDispatch::Ignore);
        }
        // Both mode transitions reach the registry between adjacent pointer publishes.
        step(&mut world, &mut pointer, WorldEvent::Monster(MonsterPacket::Action {
            id: key.id, action: 9, position: at, mode_data: 0, hit_class: 0,
        }));
        let second = pointer.publish(&world, &town, 2);
        assert_ne!(first.corpse_revisions[&key], second.corpse_revisions[&key]);
        let fresh = presses(&second);
        for (old, fresh) in old.into_iter().zip(fresh) {
            assert_eq!(old.route_pointer(old.skill, &pointer, &world, true), PointerDispatch::Ignore);
            assert_eq!(fresh.route_pointer(fresh.skill, &pointer, &world, true), accepted);
            assert_eq!(fresh.route_pointer(Some(0), &pointer, &world, true), PointerDispatch::Ignore);
            let mut uncaptured = fresh;
            uncaptured.capture_corpse_revision(None);
            assert_eq!(uncaptured.route_pointer(fresh.skill, &pointer, &world, true), PointerDispatch::Ignore);
            // A stale corpse press is not cast at the ground point either (no corpse, no cast).
            let mut terrain = old;
            terrain.ground = Some(at);
            assert_eq!(terrain.route_pointer(old.skill, &pointer, &world, true), PointerDispatch::Ignore);
        }
        step(&mut world, &mut pointer, monster(&assign(key.id.0, 19, at.x, at.y, 0, mode::DEAD)));
        assert_ne!(world.monsters.get(key.id).unwrap().spawn, key.spawn);
        for cast in fresh {
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, true), PointerDispatch::Ignore);
        }
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 1, area: 40, seed: 2 });
        for mut cast in fresh {
            cast.ground = Some(at);
            assert_eq!(cast.route_pointer(cast.skill, &pointer, &world, true), PointerDispatch::Ignore);
        }
    }

    #[test]
    fn held_repeat_corpse_action_rejects_stale_death_and_empty_ground() {
        use crate::casts::{CastAim, CastPress, PointerCast, PointerDispatch, PointerHoldGesture, PointerHoldKind};
        use crate::presentation::WeaponSet;
        use crate::world::SkillOwner;

        let mut world = ClientWorld::new("Barb");
        world.monsters = registry();
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut pointer = PointerProducer::new(selection, StashBinding::new(None), None);
        let town = Arc::new(TownNpcList::default());
        let key = key(28, 1);
        let at = Position { x: 5006, y: 5104 };
        step(&mut world, &mut pointer, WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
        step(&mut world, &mut pointer, monster(&assign(key.id.0, 19, at.x, at.y, 0, mode::DEAD)));
        let first = pointer.publish(&world, &town, 1);
        let identity = pointer.identity().unwrap();
        let right = CastPress { right: true, free: true, ..Default::default() };
        let gesture = |skill| PointerHoldGesture {
            kind: PointerHoldKind::RightGeneric { skill },
            edge: 1,
            weapon_set: WeaponSet::One,
            owner: SkillOwner::for_test(1, 1),
            world: identity,
            level: Some(1),
            quick_vk: None,
        };
        let accepted = PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: key.id.0 });

        let mut old_holds = Vec::new();
        for skill in [131u16, 142, 150] {
            let mut cast = PointerCast::press(right, Some(key), Some(at), Some(skill), Some(identity), None).unwrap();
            cast.capture_corpse_revision(Some(&first));
            assert_eq!(cast.route_hold_repeat_for_world(gesture(skill), &pointer, &world, true), accepted);
            // Moving cursor off a corpse onto empty ground must not cast a corpse skill.
            let ground_only = PointerCast::press(right, None, Some(at), Some(skill), Some(identity), None).unwrap();
            assert_eq!(ground_only.route_hold_repeat_for_world(gesture(skill), &pointer, &world, true), PointerDispatch::Ignore);
            old_holds.push((skill, cast));
        }

        // Direct DEAD -> DEATH -> DEAD re-death on the same spawn advances death_revision (0x69 actions 8 and 9).
        step(&mut world, &mut pointer, WorldEvent::Monster(MonsterPacket::Action {
            id: key.id, action: 8, position: at, mode_data: 0, hit_class: 0,
        }));
        step(&mut world, &mut pointer, WorldEvent::Monster(MonsterPacket::Action {
            id: key.id, action: 9, position: at, mode_data: 0, hit_class: 0,
        }));
        let second = pointer.publish(&world, &town, 2);
        assert_ne!(first.corpse_revisions[&key], second.corpse_revisions[&key]);
        for (skill, old) in old_holds {
            assert_eq!(old.route_hold_repeat_for_world(gesture(skill), &pointer, &world, true), PointerDispatch::Ignore);
            let mut fresh = PointerCast::press(right, Some(key), Some(at), Some(skill), Some(identity), None).unwrap();
            fresh.capture_corpse_revision(Some(&second));
            assert_eq!(fresh.route_hold_repeat_for_world(gesture(skill), &pointer, &world, true), accepted);
        }
    }

    fn monster(bytes: &[u8]) -> WorldEvent {
        let (packet, len): (MonsterPacket, usize) = decode(bytes).unwrap().unwrap();
        assert_eq!(len, bytes.len());
        WorldEvent::Monster(packet)
    }

    #[test]
    fn ordinary_npc_press_uses_current_drawn_pick_and_confirmed_spawn() {
        use d2_gs::area_state::{RoomMessage, TownLevels};

        let mut world = ClientWorld::new("Sage");
        world.monsters = registry();
        let levels = b"Name\tId\nAct 1 - Town\t1\nAct 1 - Wilderness 1\t2\n";
        let acts = b"act\ttown\n0\tAct 1 - Town\n";
        world.towns = Some(Arc::new(TownLevels::from_tables(acts, levels).unwrap()));
        world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 3101 });
        let room = |op, level| WorldEvent::Room(RoomMessage::parse(&[op, 17, 0, 7, 0, level]).unwrap());
        let settlement = room(0x07, 1);
        world.apply(&settlement);
        let assign_akara = monster(&assign(7, 148, 5000, 5100, 128, mode::NEUTRAL));
        world.apply(&assign_akara);
        let npc = key(7, 1);
        let live = TownNpcList { npcs: crate::npc_pick::town_npcs(&world) };
        assert!(live.get(npc).is_some());
        let bounds = Rect::new(100., 100., 40., 50.);
        let bank = ObjectKey { guid: 90, generation: 1 };
        let mut frame = WorldPicks {
            monsters: vec![PickCandidate { key: npc, rect: bounds, depth: 2., selectable: true }],
            objects: vec![PickCandidate { key: bank, rect: bounds, depth: 1., selectable: true }],
        };
        let inside = [110., 110.];
        let size = [1920., 1080.];
        assert_eq!(ordinary_target(&frame, &live, window_cursor(inside, size, true)), None);
        assert_eq!(ordinary_target(&frame, &live, window_cursor([-1., -1.], size, false)), None);
        let cursor = window_cursor(inside, size, false);
        assert_eq!(ordinary_target(&frame, &live, cursor), Some(WorldPick::Monster(npc)));
        frame.monsters[0].key = key(7, 2);
        assert_eq!(ordinary_target(&frame, &live, cursor), None, "frontmost key lacks a live match");
        frame.monsters[0].selectable = false;
        assert_eq!(ordinary_target(&frame, &live, cursor), Some(WorldPick::Object(bank)));

        let now = Instant::now();
        let free = HeldInteraction::default();
        let busy = HeldInteraction { stash_open: true, ..free };
        let mut press = NpcPress::default();
        let mut menu = NpcMenuSession::new();
        let info = |unit_type, guid| {
            NpcInfo::parse(&NpcInfo { unit_type, guid, count: 0, messages: [(0, 0); 8] }.encode()).unwrap()
        };
        let reply = info(UNIT_MONSTER, 7);
        let write = |command: NpcCommand| {
            assert_eq!(command.encode(), [0x13, 1, 0, 0, 0, 7, 0, 0, 0]);
            Ok(())
        };
        let refused = |_| panic!("must not write");
        let expect_init = |result: Option<NpcCommand>| {
            assert_eq!(result.unwrap().encode(), [0x2f, 1, 0, 0, 0, 7, 0, 0, 0]);
        };
        assert_eq!(press.on_info(&world, &mut menu, &reply, free), None);
        press.send(&world, npc, busy, now, refused).unwrap();
        assert!(press.send(&world, npc, free, now, |_| Err(std::io::ErrorKind::BrokenPipe.into())).is_err());
        assert_eq!(press.on_info(&world, &mut menu, &reply, free), None);

        press.send(&world, npc, free, now, write).unwrap();
        press.send(&world, npc, free, now, refused).unwrap();
        assert_eq!(press.on_info(&world, &mut menu, &info(2, 7), free), None);
        assert_eq!(press.on_info(&world, &mut menu, &info(UNIT_MONSTER, 8), free), None);
        expect_init(press.on_info(&world, &mut menu, &reply, free));
        assert_eq!(menu.open().unwrap().class, 148);
        assert_eq!(press.on_info(&world, &mut menu, &reply, free), None);
        assert_eq!(menu.opens(), 1);
        menu.reset_act();

        press.send(&world, npc, free, now, write).unwrap();
        world.apply(&monster(&[0x0a, UNIT_MONSTER, 7, 0, 0, 0]));
        world.apply(&assign_akara);
        let replacement = key(7, 2);
        assert!(crate::npc_pick::interact_target(&world, replacement).is_some());
        press.send(&world, replacement, free, now, refused).unwrap();
        assert_eq!(press.on_info(&world, &mut menu, &reply, free), None, "reused GUID");
        press.send(&world, npc, free, now, refused).unwrap();
        press.send(&world, replacement, free, now, write).unwrap();
        assert_eq!(press.on_info(&world, &mut menu, &reply, busy), None, "overlapping holder");

        press.send(&world, replacement, free, now, write).unwrap();
        world.apply(&room(0x08, 1));
        press.observe_level(world.town_level());
        world.apply(&room(0x07, 2));
        press.observe_level(world.town_level());
        world.apply(&room(0x08, 2));
        world.apply(&settlement);
        press.observe_level(world.town_level());
        assert_eq!(crate::npc_pick::interact_target(&world, replacement), Some(7), "returned to town");
        assert_eq!(press.on_info(&world, &mut menu, &reply, free), None, "level changed during press");
        press.send(&world, replacement, free, now, write).unwrap();
        world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 3101 });
        press.observe_level(None);
        world.apply(&settlement);
        world.apply(&assign_akara);
        let after_load = key(7, 3);
        assert!(live.get(after_load).is_none());
        assert_eq!(crate::npc_pick::interact_target(&world, after_load), Some(7));
        press.send(&world, after_load, free, now, refused).unwrap();
        press.send(&world, after_load, free, now + Duration::from_millis(CONFIRM_TIMEOUT_MS), write).unwrap();
        expect_init(press.on_info(&world, &mut menu, &reply, free));
        assert_eq!(menu.opens(), 2);
    }

    #[cfg(feature = "world")]
    mod remote_facing {
        use super::*;
        use crate::play::movement::{MovementLane, local_position, others::OtherLife};
        use crate::world_feed::host_commands;
        use d2_gs::monsters::{OP_TARGET_ACTION, direction_angle};
        use d2_gs::skill_casts::CastPacket;
        use d2r_render::world_frame::{KindReady, WorldUnitCommand, WorldUnits, external_units::ExternalUnits, server_key};

        struct Scene {
            world: ClientWorld,
            lane: MovementLane,
            pointer: PointerProducer,
            town: Arc<TownNpcList>,
            inbox: CommandInbox,
            units: WorldUnits,
            drawn: ExternalUnits,
            ms: u64,
        }

        impl Scene {
            fn event(&mut self, event: WorldEvent) {
                self.ms += 10;
                self.world.apply(&event);
                if let Some(point) = local_position(&event, self.world.player_id) {
                    self.world.position = Some(point);
                }
                self.lane.observe(&event, self.world.position, self.world.player_id, self.ms);
                self.pointer.on_event_with_players(&event, &self.world, self.ms, self.ms, &self.lane.players);
            }

            fn player(&mut self, id: u32, name: &[u8], x: u16, y: u16) {
                self.event(WorldEvent::PlayerAssigned { id, name: name.to_vec(), class: 1, position: Position { x, y } });
            }

            fn attack(&mut self, target: u8) {
                self.event(monster(&[OP_TARGET_ACTION, 5, 0, 0, 0, 10, 0, target, 0, 0, 0, 0]));
            }

            fn remove(&mut self) {
                self.event(monster(&[0x0a, 0, 8, 0, 0, 0]));
                assert!(!self.lane.players.units.contains_key(&8));
            }

            fn apply_update(&mut self, supplied: Option<u8>) {
                self.pointer.publish(&self.world, &self.town, self.ms);
                let commands = host_commands(self.inbox.drain());
                let updates: Vec<_> = commands.iter().filter_map(|c| match c {
                    WorldUnitCommand::Update(u) => Some((u.server_id, u.generation, u.facing)),
                    _ => None,
                }).collect();
                assert_eq!(updates, [(5, self.world.monsters.get(ServerUnitId(5)).unwrap().spawn, supplied.map(direction_angle))], "supplier at {} ms", self.ms);
                let now = self.ms as f64 / 1000.;
                assert_eq!(self.units.apply(commands, now).updated, 1);
            }

            fn publish(&mut self, supplied: Option<u8>, displayed: u8) {
                self.apply_update(supplied);
                // Allow the classic turn to finish (at most 64 frames at 25 Hz).
                self.ms += 3000;
                let now = self.ms as f64 / 1000.;
                assert_eq!(self.units.stage(now, &|_, _| KindReady::Ready, &|_, _| Some(0.), &mut self.drawn).drawn, 1);
                assert_eq!(self.drawn.get(server_key(self.world.monsters.get(ServerUnitId(5)).unwrap().spawn, 5).unwrap()).unwrap().facing, Some(direction_angle(displayed)));
            }

            fn new() -> Self {
                let inbox = CommandInbox::default();
                let mut s = Self {
                    world: ClientWorld::new("Sage"),
                    lane: MovementLane::new(None, false, false),
                    pointer: PointerProducer::new(HashMap::new(), StashBinding::new(None), Some(inbox.clone())),
                    town: Arc::new(TownNpcList::default()), inbox,
                    units: WorldUnits::default(), drawn: ExternalUnits::default(), ms: 0,
                };
                s.world.monsters = registry();
                s.event(WorldEvent::ActLoaded { act: 0, area: 2, seed: 7 });
                s.player(7, b"Sage", 4996, 5096);
                s.player(8, b"Other", 5004, 5104);
                assert_eq!(s.world.player_id, Some(7));
                assert_eq!(s.lane.players.units[&8].generation, 1);
                s.event(monster(&assign(5, 19, 5000, 5100, 128, mode::NEUTRAL)));
                s.pointer.publish(&s.world, &s.town, s.ms);
                assert_eq!(s.units.apply(host_commands(s.inbox.drain()), s.ms as f64 / 1000.).spawned, 1);
                s.attack(7);
                s.publish(Some(32), 32);
                s
            }
        }

        // Use the real path sampler with a fixed speed, independent of installed class tables.
        // On receipt the peer is 0.75 subtile along +y. At delayed dispatch it is 1.5 along.
        fn moving_peer_sample(event: impl Fn() -> WorldEvent, origin: Position, coincident: bool) {
            use crate::play::movement::{PredictedPath, locomotion::{Locomotion, Motion}};
            for delay in [0_u64, 120] {
                let mut s = Scene::new();
                let x = f32::from(origin.x) + if coincident { 0.75 } else { 1.0 };
                let y = f32::from(origin.y);
                let peer = s.lane.players.units.get_mut(&8).unwrap();
                peer.path = PredictedPath {
                    from: [x, y], to: [x, y + 3.0], since_ms: s.ms, speed: 6.25,
                    ..PredictedPath::default()
                };
                peer.travel = Some(Motion {
                    locomotion: Locomotion::Walk, velocity_percent: 100, path_velocity: 1024,
                    subtiles_per_second: 6.25, rate: 1.0,
                });
                let receipt_ms = s.ms + 120;
                let dispatch_ms = receipt_ms + delay;
                let event = event();
                s.world.apply(&event);
                s.lane.observe(&event, s.world.position, s.world.player_id, receipt_ms);
                assert_eq!(s.world.monsters.get(ServerUnitId(5)).unwrap().position, origin);
                let peer = &s.lane.players.units[&8];
                assert!(peer.travelling(receipt_ms as f64).is_some());
                assert_eq!(peer.at(receipt_ms as f64), [x, y + 0.75]);
                assert_eq!(peer.at(dispatch_ms as f64), [x, y + if delay == 0 { 0.75 } else { 1.5 }]);
                s.pointer.on_event_with_players(&event, &s.world, dispatch_ms, receipt_ms, &s.lane.players);
                // Publish after the boundary even in the immediate-dispatch control.
                s.ms = receipt_ms + 120;
                // Truncation gives +x (sector 56) or the origin itself. Neither case
                // may borrow a heading from later travel or the peer's confirmed cell.
                s.apply_update(if coincident { None } else { Some(56) });
            }
        }

        #[test]
        fn target_action_uses_fractional_receipt_position() {
            moving_peer_sample(
                || monster(&[OP_TARGET_ACTION, 5, 0, 0, 0, 10, 0, 8, 0, 0, 0, 0]),
                Position { x: 5000, y: 5100 }, false,
            );
        }

        #[test]
        fn target_action_at_uses_receipt_position_and_packet_origin() {
            moving_peer_sample(
                || monster(&[
                    d2_gs::monsters::OP_TARGET_ACTION_AT, 5, 0, 0, 0, 10, 0, 8, 0, 0, 0, 0,
                    0x90, 0x13, 0xf4, 0x13,
                ]),
                Position { x: 5008, y: 5108 }, false,
            );
        }

        #[test]
        fn on_unit_uses_receipt_position_before_delayed_dispatch() {
            moving_peer_sample(
                || WorldEvent::Cast(CastPacket::OnUnit {
                    queued: false, unit_type: 1, unit_id: 5, skill: 36, level: 1,
                    target_type: 0, target_id: 8, item_effect: 0,
                }),
                Position { x: 5000, y: 5100 }, false,
            );
        }

        #[test]
        fn coincident_receipt_cell_does_not_acquire_later_heading() {
            moving_peer_sample(
                || monster(&[OP_TARGET_ACTION, 5, 0, 0, 0, 10, 0, 8, 0, 0, 0, 0]),
                Position { x: 5000, y: 5100 }, true,
            );
        }

        #[test]
        fn dying_dead_and_corpse_do_not_supply_facing() {
            let mut s = Scene::new();
            for code in [0x08, 0x09] {
                s.event(WorldEvent::Cast(CastPacket::PlayerHit {
                    unit_type: 0, unit_id: 8, hit_class: code, x: 5004, y: 5104, hit_type: 0, life: 0,
                }));
                let life = if code == 8 { OtherLife::Dying(s.ms) } else { OtherLife::Dead };
                assert_eq!(s.lane.players.units[&8].life, life);
                s.attack(8);
                s.publish(None, 32);
                s.attack(7);
                s.publish(Some(32), 32);
            }
            s.event(WorldEvent::Motion(d2_gs::movement::ServerMotion::Corpse {
                player_message: false, assign: true, owner: 7, corpse: 8,
            }));
            assert_eq!(s.lane.players.units[&8].corpse_of, Some(7));
            s.attack(8);
            s.publish(None, 32);
        }

        #[test]
        fn death_between_attack_and_publish_preserves_only_the_old_sample() {
            let mut s = Scene::new();
            s.attack(8);
            s.event(WorldEvent::Cast(CastPacket::UnitHit {
                unit_type: 0, unit_id: 8, life: 0, message: 0, hit_class: 0,
            }));
            assert_eq!(s.lane.players.units[&8].life, OtherLife::Dying(s.ms));
            s.publish(Some(0), 0);
            s.attack(8);
            s.publish(None, 0);
        }

        #[test]
        fn missing_target_cannot_bind_to_later_assignment() {
            let mut s = Scene::new();
            s.remove();
            s.attack(8);
            s.player(8, b"Next", 5004, 5104);
            assert_eq!(s.lane.players.units[&8].generation, 2);
            s.publish(None, 32);
            s.attack(8);
            s.publish(Some(0), 0);
        }

        #[test]
        fn zero_point_cast_cannot_rebind_an_absent_target() {
            let mut s = Scene::new();
            s.remove();
            s.attack(8);
            s.player(8, b"Next", 5004, 5104);
            assert_eq!(s.lane.players.units[&8].generation, 2);
            s.event(WorldEvent::Cast(CastPacket::AtPoint {
                queued: false, unit_type: 1, unit_id: 5, skill: 36, level: 1, x: 0, y: 0, item_effect: 0,
            }));
            assert!(matches!(s.world.monsters.get(ServerUnitId(5)).unwrap().aim,
                Some(d2_gs::monsters::Aim::Unit(t)) if t.unit_type == 0 && t.id.0 == 8));
            s.apply_update(None);
            s.event(WorldEvent::Cast(CastPacket::OnUnit {
                queued: false, unit_type: 1, unit_id: 5, skill: 36, level: 1,
                target_type: 0, target_id: 8, item_effect: 0,
            }));
            s.apply_update(Some(0));
        }

        #[test]
        fn positioned_attack_samples_packet_origin_before_peer_moves() {
            let mut s = Scene::new();
            // The old origin and the later peer placement would each give 0.
            s.event(monster(&[
                d2_gs::monsters::OP_TARGET_ACTION_AT, 5, 0, 0, 0, 10, 0, 8, 0, 0, 0, 0,
                0x90, 0x13, 0xf4, 0x13,
            ]));
            assert_eq!(s.world.monsters.get(ServerUnitId(5)).unwrap().position, Position { x: 5008, y: 5108 });
            s.event(WorldEvent::Position { unit_type: 0, id: 8, position: Position { x: 5012, y: 5112 } });
            assert_eq!(s.lane.players.units[&8].at(s.ms as f64), [5012., 5112.]);
            s.publish(Some(32), 32);
            s.attack(8);
            s.publish(Some(0), 0);
        }

        #[test]
        fn roster_departure_preserves_only_the_predeparture_sample() {
            let mut s = Scene::new();
            s.attack(8);
            s.event(WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player: 8 }));
            assert!(!s.lane.players.units.contains_key(&8));
            s.publish(Some(0), 0);
            s.attack(8);
            s.publish(None, 0);
            s.player(8, b"Next", 4996, 5096);
            assert_eq!(s.lane.players.units[&8].generation, 2);
            s.attack(8);
            s.publish(Some(32), 32);
        }

        #[test]
        fn act_reset_retires_pending_aim_and_both_generations() {
            use crate::world_feed::UnitCommand;
            let mut s = Scene::new();
            s.attack(8);
            s.event(WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 });
            assert!(s.world.monsters.get(ServerUnitId(5)).is_none());
            assert!(!s.lane.players.units.contains_key(&8));
            s.player(7, b"Sage", 4996, 5096);
            s.event(monster(&assign(5, 19, 5000, 5100, 128, mode::NEUTRAL)));
            s.attack(8);
            s.player(8, b"Next", 5004, 5104);
            assert_eq!(s.lane.players.units[&8].generation, 2);
            s.pointer.publish(&s.world, &s.town, s.ms);
            let batch = s.inbox.drain();
            // Inspect the sample before the host adds a default heading to every spawn.
            assert!(batch.iter().any(|c| matches!(c, UnitCommand::Reset(_))));
            let spawns: Vec<_> = batch.iter().filter_map(|c| match c {
                UnitCommand::Spawn(a) => Some((a.key, a.aim_direction)),
                _ => None,
            }).collect();
            assert_eq!(spawns, [(key(5, 2), None)]);
            assert_eq!(s.units.apply(host_commands(batch), s.ms as f64 / 1000.).spawned, 1);
            s.attack(8);
            s.publish(Some(0), 0);
            assert!(s.drawn.get(server_key(1, 5).unwrap()).is_none());
        }

        #[test]
        fn sampled_attack_survives_reuse_until_next_attack() {
            let mut s = Scene::new();
            s.attack(8);
            s.remove();
            s.player(8, b"Next", 4996, 5096);
            assert_eq!(s.lane.players.units[&8].generation, 2);
            s.publish(Some(0), 0);
            s.attack(8);
            s.publish(Some(32), 32);
        }
    }

    fn spawned(commands: &[crate::world_feed::UnitCommand]) -> Vec<ActorKey> {
        commands.iter().filter_map(|c| if let crate::world_feed::UnitCommand::Spawn(a) = c { Some(a.key) } else { None }).collect()
    }

    /// The game state producer over authored world events: act load, assignments, a dying unit, id reuse, a second
    /// act load; one actor sync for the snapshot and the host commands.
    #[test]
    fn producer_publishes_the_live_actors_after_world_events() {
        use crate::world_feed::UnitCommand;
        use d2_gs::monsters::{OP_REMOVE_UNIT, UNIT_MONSTER};
        let mut world = ClientWorld::new("Sage");
        world.monsters = registry();
        world.position = Some(Position { x: 5000, y: 5100 });
        let inbox = CommandInbox::default();
        let selection = d2r_ui::monster_target::selection_table(MONSTATS, MONSTATS2);
        let mut p = PointerProducer::new(selection.clone(), StashBinding::new(None), Some(inbox.clone()));
        let town = Arc::new(TownNpcList::default());
        let first_act = WorldIdentity { act: 0, area: 1, seed: 7 };
        step(&mut world, &mut p, WorldEvent::ActLoaded { act: 0, area: 1, seed: 7 });
        step(&mut world, &mut p, monster(&assign(5, 148, 5000, 5100, 128, mode::NEUTRAL))); // Akara
        step(&mut world, &mut p, monster(&assign(6, 19, 5001, 5101, 128, mode::NEUTRAL))); // a Fallen
        step(&mut world, &mut p, monster(&assign(7, 19, 5003, 5103, 128, mode::DEATH))); // dying
        let a = p.publish(&world, &town, 0);
        let keys = |s: &PointerSnapshot| s.units.iter().map(|u| u.key).collect::<Vec<_>>();
        let titles = |s: &PointerSnapshot| s.units.iter().map(|u| u.title.as_ref().map(|t| t.name.clone())).collect::<Vec<_>>();
        assert_eq!((keys(&a), titles(&a)), (vec![key(5, 1), key(6, 1)], vec![Some("Akara".into()), Some("Fallen".into())]), "the dying unit is not offered");
        assert_eq!((a.player, p.identity()), (world.position, Some(first_act)));
        // The host commands come from the same sync: the act's reset, then every drawable instance (the dying one too).
        let commands = inbox.drain();
        assert_eq!(commands.first(), Some(&UnitCommand::Reset(Some(first_act))));
        assert_eq!(spawned(&commands), vec![key(5, 1), key(6, 1), key(7, 1)]);
        assert_eq!(p.actors().actors().map(|x| x.key).collect::<Vec<_>>(), vec![key(5, 1), key(6, 1), key(7, 1)], "one actor set");
        // No event, the same town list: the same Arc, no rebuild, no command.
        assert!(Arc::ptr_eq(&a, &p.publish(&world, &town, 5)) && inbox.drain().is_empty());
        // A new town list Arc with equal content rebuilds to an equal snapshot: still the same Arc.
        assert!(Arc::ptr_eq(&a, &p.publish(&world, &Arc::new(TownNpcList::default()), 6)));

        // Id reuse: id 6 removed and assigned again as Akara's class: a new key, its own title, despawn then spawn.
        let mut remove = vec![OP_REMOVE_UNIT, UNIT_MONSTER];
        remove.extend_from_slice(&6u32.to_le_bytes());
        step(&mut world, &mut p, monster(&remove));
        step(&mut world, &mut p, monster(&assign(6, 148, 5001, 5101, 128, mode::NEUTRAL)));
        let b = p.publish(&world, &town, 10);
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!((keys(&b), titles(&b)), (vec![key(5, 1), key(6, 2)], vec![Some("Akara".into()), Some("Akara".into())]));
        let commands = inbox.drain();
        assert_eq!((commands.first(), spawned(&commands)), (Some(&UnitCommand::Despawn(key(6, 1))), vec![key(6, 2)]));

        // A second act load: every unit dropped, a reset for the new world; an id the new act assigns again is a new key.
        let second_act = WorldIdentity { act: 1, area: 40, seed: 8 };
        step(&mut world, &mut p, WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 });
        let c = p.publish(&world, &town, 20);
        assert!(c.units.is_empty() && p.identity() == Some(second_act));
        assert_eq!(inbox.drain(), vec![UnitCommand::Reset(Some(second_act))]);
        step(&mut world, &mut p, monster(&assign(5, 19, 5000, 5100, 128, mode::NEUTRAL)));
        assert_eq!(keys(&p.publish(&world, &town, 30)), vec![key(5, 2)]);

        // Without a selection table nothing is offered; without an inbox the commands are not kept.
        let mut bare = PointerProducer::new(HashMap::new(), StashBinding::new(None), None);
        bare.on_event(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 8 }, &world);
        assert!(bare.publish(&world, &town, 40).units.is_empty());
        assert!(bare.feed.take_commands().is_empty(), "dropped at publish");
        let mut no_inbox = PointerProducer::new(selection, StashBinding::new(None), None);
        assert_eq!(keys(&no_inbox.publish(&world, &town, 50)), vec![key(5, 2)]);
        assert!(no_inbox.feed.take_commands().is_empty());
    }

    #[test]
    fn stash_click_needs_the_drawn_live_object() {
        let stash = StashBinding::new(None);
        let world = crate::world::ClientWorld::new("Sage");
        let k = ObjectKey { guid: 9, generation: 1 };
        let snap = PointerSnapshot { player: Some(Position { x: 5000, y: 5100 }), units: Vec::new(), objects: vec![PickableObject { key: k, subtile: [5000., 5100.], depth: iso_depth([5000., 5100.]) }], ..Default::default() };
        let view = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Closed).unwrap();
        let units = DrawnBounds::new();
        let mut objects = ObjectDrawnBounds::new();
        let cursor = [960., 500.];
        let not_drawn = world_picks(&snap, &view, DrawnWorld { units: &units, objects: &objects }).unwrap();
        assert_eq!(operate_target(&not_drawn, cursor), None, "not drawn");
        objects.extend(crate::stash_pick::drawn_from_supplier(&[(k.supplier_key().unwrap(), [900., 420., 120., 120.])]));
        let picks = world_picks(&snap, &view, DrawnWorld { units: &units, objects: &objects }).unwrap();
        assert_eq!(hover(&picks, cursor, &[]), Some(WorldPick::Object(k)));
        assert_eq!(hover_title(&snap, Some(WorldPick::Object(k))), None, "object title UNRESOLVED");
        assert_eq!(operate_target(&picks, cursor), Some(k));
        // The live re-check goes through the binding: without a live stash nothing is sent.
        assert_eq!(object_target(k, &stash, WorldFacts::of(&world), HeldInteraction::default()), Err(PointerRefusal::NotEligible));
        assert!(HeldInteraction { trading: true, ..HeldInteraction::default() }.busy() && !HeldInteraction::default().busy());
        // One Arc per change of the published snapshot.
        let mut views = PointerViews::default();
        let a = views.publish(snap.clone());
        assert!(Arc::ptr_eq(&a, &views.publish(snap.clone())));
        assert!(!Arc::ptr_eq(&a, &views.publish(PointerSnapshot::default())));
    }

    /// A Waypoint stays hoverable and clickable when overlapped by a higher-depth dead
    /// corpse or allied mercenary, while a living hostile monster directly in front still wins.
    #[test]
    fn waypoint_clickable_under_corpse_and_allied_merc() {
        let wp = ObjectKey { guid: 494, generation: 1 };
        let corpse = key(10, 1);
        let merc = key(11, 1);
        let hostile = key(12, 1);
        let wp_depth = iso_depth([5000., 5100.]);
        let front_depth = wp_depth + 4.;
        let snap = PointerSnapshot {
            player: Some(Position { x: 5000, y: 5100 }),
            units: vec![
                PointerUnit { key: corpse, depth: front_depth, hoverable: true, corpse: true, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None },
                PointerUnit { key: merc, depth: front_depth + 1., hoverable: true, corpse: false, allied_pet: true, owned_pet_assignment: None, pet: true, interact: false, title: None },
                PointerUnit { key: hostile, depth: front_depth + 2., hoverable: true, corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None },
            ],
            objects: vec![PickableObject { key: wp, subtile: [5000., 5100.], depth: wp_depth }],
            ..Default::default()
        };
        let box_rect = Rect::new(900., 420., 120., 120.);
        let cursor = [960., 480.];
        let town = TownNpcList::default();

        // Corpse + allied merc in front of Waypoint -> Waypoint wins BOTH hover and click!
        let picks_corpse_merc = WorldPicks {
            monsters: vec![
                PickCandidate { key: corpse, rect: box_rect, depth: front_depth, selectable: true },
                PickCandidate { key: merc, rect: box_rect, depth: front_depth + 1., selectable: true },
            ],
            objects: vec![PickCandidate { key: wp, rect: box_rect, depth: wp_depth, selectable: true }],
        };
        assert_eq!(ordinary_target_with_snapshot(Some(&snap), &picks_corpse_merc, &town, Some(cursor)), Some(WorldPick::Object(wp)));
        assert_eq!(object_hover_with_snapshot(Some(&snap), &picks_corpse_merc, cursor, &[]), Some(wp));

        // Living hostile monster directly in front -> hostile still wins (does not open waypoint mid-fight).
        let mut picks_hostile = picks_corpse_merc.clone();
        picks_hostile.monsters.push(PickCandidate { key: hostile, rect: box_rect, depth: front_depth + 2., selectable: true });
        assert_eq!(ordinary_target_with_snapshot(Some(&snap), &picks_hostile, &town, Some(cursor)), None);
        assert_eq!(object_hover_with_snapshot(Some(&snap), &picks_hostile, cursor, &[]), None);
    }

    /// Corpses never show hover titles when no `TargetCorpse` skill
    /// is equipped on Left or Right hand, and do not hide a living monster behind them; when a `TargetCorpse`
    /// skill IS equipped (`allow_corpse = true`), corpse hover titles appear normally.
    #[test]
    fn corpse_hover_gated_by_corpse_skill() {
        let corpse = key(20, 1);
        let living = key(21, 1);
        let box_rect = Rect::new(400., 300., 80., 80.);
        let cursor = [440., 340.];
        let corpse_title = TargetView { name: "Fallen".into(), life: 0.0, rank: crate::presentation::TargetRank::Minion, corpse: true, descriptor: Some("Minion".into()), immunity_masks: [0; 3] };
        let living_title = TargetView { name: "Quill Rat".into(), life: 1.0, rank: crate::presentation::TargetRank::Normal, corpse: false, descriptor: None, immunity_masks: [0; 3] };
        let snap = PointerSnapshot {
            units: vec![
                PointerUnit { key: corpse, depth: 100., hoverable: true, corpse: true, allied_pet: false, pet: false, owned_pet_assignment: None, interact: false, title: Some(corpse_title.clone()) },
                PointerUnit { key: living, depth: 90., hoverable: true, corpse: false, allied_pet: false, pet: false, owned_pet_assignment: None, interact: false, title: Some(living_title.clone()) },
            ],
            ..Default::default()
        };
        let picks_corpse_only = WorldPicks {
            monsters: vec![PickCandidate { key: corpse, rect: box_rect, depth: 100., selectable: true }],
            objects: Vec::new(),
        };
        assert_eq!(frame_target_with_corpse(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], None, false), None);
        assert_eq!(frame_target_with_corpse(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], None, true), Some(corpse_title.clone()));

        let picks_both = WorldPicks {
            monsters: vec![
                PickCandidate { key: corpse, rect: box_rect, depth: 100., selectable: true },
                PickCandidate { key: living, rect: box_rect, depth: 90., selectable: true },
            ],
            objects: Vec::new(),
        };
        assert_eq!(frame_target_with_corpse(Some(&snap), Some(&picks_both), Some(cursor), &[], None, false), Some(living_title));

        // The renderer's corpse highlight follows the corpse name bar only.
        assert_eq!(hovered_corpse(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], true), Some(corpse));
        assert_eq!(hovered_corpse(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], false), None);
        assert_eq!(hovered_corpse(Some(&snap), Some(&picks_both), Some(cursor), &[], false), None);
        assert_eq!(hovered_corpse(Some(&snap), Some(&picks_corpse_only), None, &[], true), None);
        assert_eq!(hovered_corpse(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[box_rect], true), None);

        // The unit highlight follows the title: the living monster in front of a gated corpse, the corpse when allowed.
        assert_eq!(hovered_unit(Some(&snap), Some(&picks_both), Some(cursor), &[], false), Some(living));
        assert_eq!(hovered_unit(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], true), Some(corpse));
        assert_eq!(hovered_unit(Some(&snap), Some(&picks_corpse_only), Some(cursor), &[], false), None);
        assert_eq!(hovered_unit(Some(&snap), Some(&picks_both), Some(cursor), &[box_rect], false), None);
        let not_selectable = PointerSnapshot {
            units: snap.units.iter().cloned().map(|u| PointerUnit { hoverable: false, ..u }).collect(),
            ..Default::default()
        };
        assert_eq!(hovered_unit(Some(&not_selectable), Some(&picks_both), Some(cursor), &[], true), None);
    }

    #[test]
    fn cast_target_excludes_party_pets_and_name_only_statues() {
        let party_pet = key(30, 1);
        let hostile = key(31, 1);
        let box_rect = Rect::new(400., 300., 80., 80.);
        let cursor = [440., 340.];
        let snap = PointerSnapshot {
            units: vec![
                PointerUnit { key: party_pet, depth: 100., hoverable: true, corpse: false, allied_pet: false, pet: true, owned_pet_assignment: None, interact: false, title: None },
                PointerUnit { key: hostile, depth: 90., hoverable: true, corpse: false, allied_pet: false, pet: false, owned_pet_assignment: None, interact: false, title: None },
            ],
            ..Default::default()
        };
        let picks_pet_only = WorldPicks {
            monsters: vec![PickCandidate { key: party_pet, rect: box_rect, depth: 100., selectable: true }],
            objects: Vec::new(),
        };
        assert_eq!(cast_target(&snap, &picks_pet_only, cursor, false), None);

        let picks_both = WorldPicks {
            monsters: vec![
                PickCandidate { key: party_pet, rect: box_rect, depth: 100., selectable: true },
                PickCandidate { key: hostile, rect: box_rect, depth: 90., selectable: true },
            ],
            objects: Vec::new(),
        };
        assert_eq!(cast_target(&snap, &picks_both, cursor, false), Some(hostile));
    }
}

