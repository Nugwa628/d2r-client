//! A melee skill pressed on a monster out of reach walks to it first and attacks in reach.
//!
//! The 1.14d model has unverified retail D2R parity. Unit skills with approach (0x06, 0x09,
//! 0x0D, 0x10) can cause a run without a swing when the target is out of reach. The server
//! does not echo that choice to the local player. Without Shift, queue melee skills behind
//! a walk or run (0x02 / 0x04) and recheck the live target at 25 Hz. Cancel on a new press,
//! death or removal. `D2R_MELEE_APPROACH=0` writes the skill immediately.
//!
//! skills.txt `range` values are none (0), h2h (1), rng (2), both (3) and loc (4). Treat
//! both as ranged with bow or xbw and melee otherwise. Moving targets extend reach by one
//! subtile. Count monster modes 2 and 15, plus modes 8 and 9 for monstats base 110 (`vulture1`).
//!
//! - Test from the drawn hero to the estimated monster position one round trip ahead, allowing
//!   for both the age of the position and command latency.
//! - **The refused swing.** A monster can move out of reach before the command arrives. Infer a possible refusal from
//!   movement beyond verify tolerance or distinct server points after a round trip plus one
//!   server frame (40 ms). An unchanged point alone is insufficient. Requeue the skill and
//!   retry at contact or at the end of a walk in reach. `D2R_MELEE_RETRY=0` disables retries.
//! - The walk to the unit is drawn (`MovementLane::request_melee_walk`).
//! - **HOST POLICY:** the walk is written again when the target's sub-tile changed since the last one, or the
//!   drawn walk ended somewhere else than it was asked from, checked every [`CLIENT_TICK_MS`]. The classic client
//!   writes it on every tick with a path; the server takes each as a new path to the same unit.
//! - Check mask 0x804 between units. A monster
//!   inside the reach and not touching, with a missile barrier or a door on the line, is out of reach. The walk to
//!   the unit is written as for any monster out of reach. `D2R_FREE_LINE=0` off.
//! - KNOWN DIFFERENCES: skill weapon class 4 (`loc`) and the aura branch (`srvdofunc` 0x13) are not ported (written at once, as
//!   before); the player state that makes `both` class 1 with a bow is not read; hostile players are not covered;
//!   the Baal tentacle family (its own reach rule) is written at once.
//! - **Right-button Bash** (`D2R_BASH_GATE=0` gives it back to `bash_approach`, which was tried first before).
//!   The server can omit a final position near the last reported point. Use the same drawn
//!   positions, approach and refusal checks as for other melee skills.
//!   A press that carries no unit (the window picked none under the cursor) is a cast at the ground point: the
//!   swing on the spot. That is the window's pick, not this gate.
//! - The drawn swing faces the monster's drawn place ([`Network::unit_face`], `D2R_UNIT_FACE=0` off).
//! - Every skill at a living monster is aimed at the monster's drawn place ([`Network::unit_aim`],
//!   `D2R_UNIT_AIM=0` off): the drawn cast and missile direction, the drawn Charge travel and the Leap landing took
//!   the registry point too. The written command names the unit only.

use std::collections::HashMap;
use std::sync::OnceLock;

use d2r_assets::item_catalog::WEAPONS;
use d2r_game::skills::Tsv;
use d2_gs::d2gs::Position;
use d2_gs::monsters::{Aim, ServerUnitId, mode};
use d2_gs::skill_casts::{CastHand, CastRepeat, CastTarget};

use crate::casts::{CastAim, CastGuard, PlannedCast, SKILLS, UNIT_MONSTER};
use crate::presentation::Action;
use crate::world_feed::WorldIdentity;

use super::Network;
use super::approach::{EXPIRE_MS, MELEE_REACH, PLAYER_SIZE};
use super::movement::units::PlaceKind;
use super::movement::{LifeState, UnitTarget, move_trace_on};

/// Check deferred actions at 25 Hz.
pub(super) const CLIENT_TICK_MS: u64 = 40;
const RMB_WALK_THROTTLE_MS: u64 = 160;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MELEE_APPROACH").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_CHARGE_REACH=0`: a Charge at a unit within two sub-tiles draws no travel, as before.
fn charge_reach_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CHARGE_REACH").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_BASH_GATE=0`: a right-button Bash at a monster out of reach is left to `bash_approach` again (module
/// note "Right-button Bash").
pub(super) fn bash_gate_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on() && *ON.get_or_init(|| std::env::var("D2R_BASH_GATE").map_or(true, |v| v.trim() != "0"))
}

fn retry_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MELEE_RETRY").map_or(true, |v| v.trim() != "0"))
}

/// Use `drawn_moving(now)` instead of `moving()`, clear stale `+1` reach
/// once a monster's `0x67` walk reached its destination, round drawn hero coordinates, tighten mid-chase edge
/// trigger while running after a moving monster, walk toward far targets (> 40 sub-tiles) instead of air-swinging,
/// and wait out transient `STATE_SKILLDELAY`. `D2R_MELEE_CHASE=0` restores prior behavior.
fn chase_fix_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MELEE_CHASE").map_or(true, |v| v.trim() != "0"))
}

/// Use exact un-floored drawn monster coordinates and guard against
/// 180-degree flip when the chasing hero's fractional subtile slightly overshoots or overlaps the target.
/// `D2R_MELEE_FACE_FIX=0` restores floored `reach_place` facing.
fn melee_face_fix_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MELEE_FACE_FIX").map_or(true, |v| v.trim() != "0"))
}

/// Pure helper for melee swing target facing: prevents 180° backward flip when the chasing hero's
/// fractional stop position slightly overshoots or overlaps the monster's subtile.
fn resolve_melee_face(hero: [f32; 2], target: [f32; 2], approach_from: Option<[f32; 2]>) -> [f32; 2] {
    let dx = target[0] - hero[0];
    let dy = target[1] - hero[1];
    let dist = dx.hypot(dy);
    if let Some(origin) = approach_from {
        let ax = hero[0] - origin[0];
        let ay = hero[1] - origin[1];
        let ad = ax.hypot(ay);
        if ad > 0.25 {
            let dot = dx * ax + dy * ay;
            if dist < 0.35 || (dist < 1.25 && dot < 0.0) {
                return [hero[0] + (ax / ad) * 2.0, hero[1] + (ay / ad) * 2.0];
            }
        }
    }
    target
}

/// Base class with extra moving modes 8 and 9 (monstats `vulture1`).
const VULTURE_BASE: u16 = 110;

/// Whether a monster's current mode extends melee reach.
pub(super) fn moving_mode(mode: u8, base: Option<u16>, class: &str) -> bool {
    matches!(mode, mode::WALK | mode::RUN)
        || (matches!(mode, mode::SKILL1 | mode::SKILL2) && (base == Some(VULTURE_BASE) || (base.is_none() && class.starts_with("vulture"))))
}

/// skills.txt `range`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Range {
    None,
    HandToHand,
    Ranged,
    Both,
    Location,
}

fn skill_ranges(text: &[u8]) -> Option<HashMap<u16, Range>> {
    let table = Tsv::parse(text);
    if !table.has("*Id") || !table.has("range") {
        return None;
    }
    Some(
        table
            .rows
            .iter()
            .filter_map(|row| {
                let id = table.get(row, "*Id").trim().parse().ok()?;
                let range = match table.get(row, "range").trim() {
                    "h2h" => Range::HandToHand,
                    "rng" => Range::Ranged,
                    "both" => Range::Both,
                    "loc" => Range::Location,
                    _ => Range::None,
                };
                Some((id, range))
            })
            .collect(),
    )
}

/// weapons.txt `code` -> the weapon is a bow or a crossbow (`wclass` bow / xbw).
fn ranged_weapons(text: &[u8]) -> Option<HashMap<String, bool>> {
    let table = Tsv::parse(text);
    if !table.has("code") || !table.has("wclass") {
        return None;
    }
    Some(
        table
            .rows
            .iter()
            .filter_map(|row| {
                let code = table.get(row, "code");
                (!code.is_empty()).then(|| (code.to_owned(), matches!(table.get(row, "wclass").trim(), "bow" | "xbw")))
            })
            .collect(),
    )
}

fn active_tables() -> Option<&'static (HashMap<u16, Range>, HashMap<String, bool>)> {
    static TABLES: OnceLock<Option<(HashMap<u16, Range>, HashMap<String, bool>)>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES
        .get_or_init(|| Some((skill_ranges(&files.read(SKILLS).ok()?)?, ranged_weapons(&files.read(WEAPONS).ok()?)?)))
        .as_ref()
}

pub(super) fn prewarm() {
    let _ = active_tables();
}

/// Weapon class for the skill's range and equipped weapon.
fn weapon_class(range: Range, ranged_weapon: bool) -> u8 {
    match range {
        Range::None => 0,
        Range::HandToHand => 1,
        Range::Ranged => 2,
        Range::Both if ranged_weapon => 2,
        Range::Both => 1,
        Range::Location => 4,
    }
}

/// The hero and the target of one reach test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Measure {
    hero: [u16; 2],
    unit: [u16; 2],
    size: i32,
    /// How the unit's place is known; None: the registry's last sent point.
    place: Option<PlaceKind>,
    moving: bool,
    /// Size-adjusted distance between units.
    distance: i32,
    /// The weapon's `rangeadder` + 1, + 1 for a moving target.
    reach: i32,
    /// The sub-tile that blocks the line to the unit (mask 0x804); None: free, or not tested.
    blocked: Option<[i64; 2]>,
}

impl Measure {
    fn new(hero: [f32; 2], unit: [u16; 2], size: i32, place: Option<PlaceKind>, moving: bool, weapon_reach: i32) -> Self {
        // Use whole subtiles for range.
        let hero = [hero[0].floor().clamp(0., 65_535.) as u16, hero[1].floor().clamp(0., 65_535.) as u16];
        let (dx, dy) = (i32::from(unit[0]) - i32::from(hero[0]), i32::from(unit[1]) - i32::from(hero[1]));
        Self {
            hero,
            unit,
            size,
            place,
            moving,
            distance: crate::monster_motion::unit_range(dx, dy, size, PLAYER_SIZE),
            reach: weapon_reach + i32::from(moving),
            blocked: None,
        }
    }

    /// Touching, or within reach with a clear line.
    fn in_reach(&self) -> bool {
        self.distance <= 0 || (self.distance <= self.reach && self.blocked.is_none())
    }

    /// Test initial reach without the moving-target bonus.
    /// The line answer stays: it was taken for the longer reach.
    fn at_start(mut self) -> Self {
        self.reach -= i32::from(self.moving);
        self.moving = false;
        self
    }

    /// The line test applies (inside the reach, not touching).
    fn line_tested(&self) -> bool {
        self.distance > 0 && self.distance <= self.reach
    }

    /// Touching units are in reach regardless of weapon and mode.
    fn touches(&self) -> bool {
        self.distance <= 0
    }

    /// A walk to the unit can be written from here.
    fn in_command_distance(&self) -> bool {
        self.hero[0].abs_diff(self.unit[0]).max(self.hero[1].abs_diff(self.unit[1])) <= super::movement::command_reach()
    }
}

/// Pending skill and its target unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pending {
    hand: CastHand,
    skill: u16,
    unit: u32,
    spawn: u32,
    world: Option<WorldIdentity>,
    run: bool,
    started_ms: u64,
    /// The last written walk: the unit's sub-tile and the hero's then.
    walked: Option<([u16; 2], [u16; 2])>,
    tick_ms: u64,
    walks: u32,
    /// The server refused this skill so often (module note "the refused swing"): from the first refusal on the skill
    /// is written only when the hero touches the unit or its walk ended in reach.
    refused: u32,
    hold: Option<crate::casts::PointerHoldGesture>,
    hold_repeat: bool,
}

impl Pending {
    /// The walk is written again (module note, HOST POLICY).
    fn walks_again(&self, m: &Measure, hero_walks: bool) -> bool {
        match self.walked {
            None => true,
            Some((unit, hero)) => unit != m.unit || (!hero_walks && hero != m.hero),
        }
    }

    /// The queued skill is written now.
    fn writes(&self, m: &Measure, hero_walks: bool) -> bool {
        self.writes_with_chase(m, hero_walks, chase_fix_on())
    }

    fn writes_with_chase(&self, m: &Measure, hero_walks: bool, chase_fix: bool) -> bool {
        if !m.in_reach() {
            return false;
        }
        if self.refused > 0 {
            return m.touches() || (!hero_walks && self.walked.is_some());
        }
        // While actively running after a moving monster, the client's drawn hero typically leads the server by
        // 1-3 sub-tiles; closing 1 extra sub-tile past the `+1` moving-target edge prevents silent server refusals
        // when the monster walks away, while still swinging immediately once the walk ends or on initial press.
        if chase_fix && self.walks > 0 && hero_walks && m.moving && !m.touches() && m.distance >= m.reach {
            return false;
        }
        true
    }
}

/// The name of a command that clears the queue, for the outcome line.
fn command_name(action: &Action) -> &'static str {
    match action {
        Action::Move { .. } | Action::MoveInPlacement { .. } | Action::WalkWorld(_) => "a walk to a point",
        Action::MoveToUnit { .. } => "a walk to a unit",
        Action::Cast { .. } | Action::PointerCast(_) => "a new skill press",
        Action::SelectSkill { .. } => "a skill selection",
        Action::InteractNpc { .. } | Action::InteractPlayer { .. } | Action::OperateStash { .. } | Action::PickUpGroundItem { .. } => "an interaction",
        Action::Resurrect => "resurrect",
        Action::Closed => "the window closed",
        _ => "another command",
    }
}

/// A written melee skill whose start the server has not shown (module note "the refused swing").
#[derive(Clone, Copy, Debug, PartialEq)]
struct Written {
    p: Pending,
    at_ms: u64,
    /// The drawn hero at the write.
    stop: [f32; 2],
    /// The server's last point of the hero at the write.
    server: Option<Position>,
    /// The first server point received after the command had arrived (one round trip after the write).
    after: Option<Position>,
}

impl Written {
    /// The server point `now` says the server moved the hero on after the write (module note "the refused swing"):
    /// farther than `tolerance` from the point of the write and from where the server had the hero then.
    fn refused_by(&self, now: Position, tolerance: f32) -> bool {
        let far = |from: [f32; 2]| (f32::from(now.x) - from[0]).hypot(f32::from(now.y) - from[1]) > tolerance;
        far(self.stop) && self.server.is_none_or(|s| far([f32::from(s.x), f32::from(s.y)]))
    }

    /// The second sign of a refusal (module note "the refused swing"): `now` is a server point received after the
    /// command had arrived (one round trip and one server frame after the write), and it is not the first such point. A started skill stands the server's hero where the
    /// command met it, so its later points are one point; a hero that still moves runs to the unit.
    fn moved_on(&mut self, now: Option<Position>) -> bool {
        match (now, self.after) {
            (Some(p), None) => {
                self.after = Some(p);
                false
            }
            (Some(p), Some(first)) => p != first,
            (None, _) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RmbGroundWalk {
    last_target: Position,
    last_sent_ms: u64,
    last_hero: [u16; 2],
    last_run: bool,
}

impl RmbGroundWalk {
    fn should_send(&self, target: Position, hero: [u16; 2], run: bool, hero_walks: bool, now: u64) -> bool {
        if run != self.last_run {
            return true;
        }
        if now.saturating_sub(self.last_sent_ms) >= RMB_WALK_THROTTLE_MS {
            target != self.last_target || !hero_walks
        } else {
            !hero_walks && hero != self.last_hero
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeleeCandidate {
    unit_id: u32,
    unit_pos: [u16; 2],
    hero_pos: [u16; 2],
}

fn pick_best_melee_target(candidates: impl IntoIterator<Item = MeleeCandidate>, cursor: Position) -> Option<u32> {
    candidates
        .into_iter()
        .min_by_key(|c| {
            let cdx = i64::from(c.unit_pos[0]) - i64::from(cursor.x);
            let cdy = i64::from(c.unit_pos[1]) - i64::from(cursor.y);
            let hdx = i64::from(c.unit_pos[0]) - i64::from(c.hero_pos[0]);
            let hdy = i64::from(c.unit_pos[1]) - i64::from(c.hero_pos[1]);
            (cdx * cdx + cdy * cdy, hdx * hdx + hdy * hdy, c.unit_id)
        })
        .map(|c| c.unit_id)
}

fn is_attackable_hostile_monster(
    unit: &crate::monsters::MonsterUnit,
    pets: &[d2_gs::hirelings::PetEntry],
    npc_interactable: bool,
    pointer_eligible: bool,
) -> bool {
    unit.alive()
        && unit.life.0 > 0
        && !unit.class.npc
        && !unit.class.interact
        && unit.class.killable
        && unit.class.selectable
        && !npc_interactable
        && pointer_eligible
        && !pets.iter().any(|p| p.pet == unit.id.0)
        && unit.unique_info().is_none_or(|i| i.hireling_owner.is_none())
}

#[derive(Debug)]
pub(super) struct MeleeApproach {
    pending: Option<Pending>,
    /// The tick writes the queued skill now: the gate lets it through.
    replaying: bool,
    /// The run flag of the last press that carried one.
    run: Option<bool>,
    /// The melee skill the gate or the tick lets through now, and the last one written.
    offered: Option<Pending>,
    written: Option<Written>,
    /// Skills the server refused and the client queued again (log and tests).
    pub refusals: u32,
    /// Approaches started and queued skills written (log and tests).
    pub approaches: u32,
    pub casts: u32,
    /// Hero position when the active melee chase started, for 180° overshoot protection.
    last_chase_origin: Option<(u32, [f32; 2])>,
    continuous_melee_attack: bool,
    rmb_ground_walk: Option<RmbGroundWalk>,
}

impl Default for MeleeApproach {
    fn default() -> Self {
        Self {
            pending: None,
            replaying: false,
            run: None,
            offered: None,
            written: None,
            refusals: 0,
            approaches: 0,
            casts: 0,
            last_chase_origin: None,
            continuous_melee_attack: true,
            rmb_ground_walk: None,
        }
    }
}

impl MeleeApproach {
    /// A new player command clears the queue. A held frame of the same button
    /// is the same command.
    pub(super) fn cleared_by(action: &Action) -> bool {
        matches!(
            action,
            Action::Move { .. }
                | Action::MoveInPlacement { .. }
                | Action::MoveToUnit { .. }
                | Action::WalkWorld(_)
                | Action::Cast { .. }
                | Action::PointerCast(_)
                | Action::SelectSkill { .. }
                | Action::InteractNpc { .. }
                | Action::InteractPlayer { .. }
                | Action::OperateStash { .. }
                | Action::PickUpGroundItem { .. }
                | Action::Resurrect
                | Action::Closed
        )
    }

    pub(super) fn clear(&mut self) {
        self.pending = None;
        self.offered = None;
        self.written = None;
        self.last_chase_origin = None;
        self.rmb_ground_walk = None;
    }

    pub(super) fn with_continuous_melee_attack(continuous_melee_attack: bool) -> Self {
        Self { continuous_melee_attack, ..Self::default() }
    }

    pub(super) fn continuous_melee_attack(&self) -> bool {
        self.continuous_melee_attack
    }

    pub(super) fn set_continuous_melee_attack(&mut self, enabled: bool) {
        self.continuous_melee_attack = enabled;
    }

    pub(super) fn has_pending_for(&self, hand: CastHand, skill: u16) -> bool {
        self.pending.is_some_and(|p| p.hand == hand && p.skill == skill)
    }

    pub(super) fn has_pending_hold(&self, gesture: crate::casts::PointerHoldGesture) -> bool {
        self.pending.is_some_and(|p| p.hold == Some(gesture))
    }

    pub(super) fn attach_hold(&mut self, gesture: crate::casts::PointerHoldGesture, hold_repeat: bool) {
        if let Some(p) = self.pending.as_mut()
            && p.hand == gesture.kind.hand()
            && p.skill == gesture.kind.skill()
            && p.hold != Some(gesture)
        {
            p.hold = Some(gesture);
            p.hold_repeat = hold_repeat;
        }
    }

    pub(super) fn attach_written_hold(&mut self, gesture: crate::casts::PointerHoldGesture, hold_repeat: bool) {
        if let Some(w) = self.written.as_mut()
            && w.p.hand == gesture.kind.hand()
            && w.p.skill == gesture.kind.skill()
            && w.p.hold != Some(gesture)
        {
            w.p.hold = Some(gesture);
            w.p.hold_repeat = hold_repeat;
        }
    }

    pub(super) fn clear_pending_hold(&mut self) -> bool {
        let Some(p) = self.pending.as_mut() else { return false };
        let drop_repeat = p.hold_repeat;
        p.hold = None;
        p.hold_repeat = false;
        if drop_repeat {
            self.pending = None;
        }
        drop_repeat
    }

    pub(super) fn cancel_hold_repeat(&mut self, hand: CastHand) -> bool {
        if self.pending.is_some_and(|p| p.hand == hand && p.hold_repeat) {
            self.pending = None;
            return true;
        }
        false
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending = None;
    }

    pub(super) fn rmb_ground_target(&self) -> Option<Position> {
        self.rmb_ground_walk.map(|w| w.last_target)
    }

    pub(super) fn rmb_ground_run(&self) -> Option<bool> {
        self.rmb_ground_walk.map(|w| w.last_run)
    }

    pub(super) fn rmb_ground_walk(&self) -> Option<(Position, bool)> {
        self.rmb_ground_walk.map(|w| (w.last_target, w.last_run))
    }

    pub(super) fn clear_rmb_ground_walk(&mut self) -> bool {
        self.rmb_ground_walk.take().is_some()
    }

    /// A new command of the player (`cleared_by`) clears the queue; a queued skill gets its outcome line.
    pub(super) fn clear_by(&mut self, action: &Action, now: u64) {
        if let Some(p) = self.pending {
            eprintln!("melee: queued {:?} skill {} at unit {} dropped after {} ms and {} walk command(s): a new command of the player ({})",
                p.hand, p.skill, p.unit, now.saturating_sub(p.started_ms), p.walks, command_name(action));
        }
        self.clear();
    }

    /// The gait of a pointer press on a unit, when the window sent one.
    pub(super) fn press_run(&mut self, run: Option<bool>) {
        if run.is_some() {
            self.run = run;
        }
    }
}

impl Network {
    /// The reach test of the local hero and the living monster `unit` at `now`, and the monster's spawn. None: no
    /// such monster, a town NPC, or a family with its own reach rule.
    fn melee_measure(&self, unit: u32, now: u64) -> Option<(Measure, u32)> {
        let m = self.world.monsters.get(ServerUnitId(unit))?;
        let class = m.class.id.as_deref()?;
        if !m.alive() || m.life.0 == 0 || m.class.npc || class.starts_with("baaltentacle") || class.starts_with("tentacle") {
            return None;
        }
        let hero = self.movement.predicted(now).or(self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]))?;
        let chased = matches!(m.aim, Some(Aim::Unit(u)) if u.unit_type == 0 && Some(u.id.0) == self.world.player_id).then_some(hero);
        // where the server has a walker when a command written now arrives (module note)
        let (at, size, place) = match self.movement.units.reach_place(unit, now + self.movement.round_trip(), chased) {
            Some((at, size, place)) => (at, size, Some(place)),
            None => ([m.position.x, m.position.y], m.class.size_x.filter(|&s| s >= 0)?, None),
        };
        let mut moving = moving_mode(m.mode, m.class.base_class, class);
        if chase_fix_on() && moving && matches!(m.mode, mode::WALK | mode::RUN)
            && self.movement.units.actively_moving(unit, now) == Some(false)
        {
            moving = false;
        }
        let hero_measure = if chase_fix_on() { [hero[0].round(), hero[1].round()] } else { hero };
        let reach = self.melee_reach().unwrap_or(MELEE_REACH);
        let mut measure = Measure::new(hero_measure, at, size, place, moving, reach);
        if measure.line_tested() {
            measure.blocked = self.movement.line_hit(measure.hero, at, size, false, None);
        }
        Some((measure, m.spawn))
    }

    /// Charge has skills.txt `range` none and is written immediately. A target already within melee
    /// reach gets an attack in place. Return `None` for a missing monster or `D2R_CHARGE_REACH=0`
    /// so the caller falls back to its two-subtile rule.
    pub(super) fn charge_in_reach(&self, unit: u32, now: u64) -> Option<bool> {
        if !charge_reach_on() {
            return None;
        }
        let m = self.melee_measure(unit, now)?.0.at_start();
        if move_trace_on() || m.blocked.is_some() {
            eprintln!("casts: charge at unit {unit} {now} ms: {} -> {}", measure_text(&m), if m.in_reach() { "the plain attack, no travel" } else { "travels" });
        }
        Some(m.in_reach())
    }

    /// The point the drawn swing of a melee skill at a
    /// monster faces: the monster's drawn place (`ServerUnits::reach_place` at `now`). The cast plan carries the
    /// registry point (`monsters::MonsterUnit::position`), which a 0x67 walk does not change and a 0x68 chase sets to
    /// the monster's initial point. This can leave the facing behind a moving monster.
    /// Keep the planned point for non-melee skills, missing or dead targets, or `D2R_UNIT_FACE=0`.
    pub(super) fn unit_face(&self, planned: &PlannedCast, now: u64) -> Option<[f32; 2]> {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("D2R_UNIT_FACE").map_or(true, |v| v.trim() != "0")) {
            return None;
        }
        let CastTarget::Unit { unit_type, unit_id } = planned.command.target else { return None };
        if unit_type != u32::from(UNIT_MONSTER) || self.skill_weapon_class(planned.skill) != Some(1) {
            return None;
        }
        let m = self.world.monsters.get(ServerUnitId(unit_id)).filter(|m| m.alive())?;
        let hero = self.movement.predicted(now)?;
        let chased = matches!(m.aim, Some(Aim::Unit(u)) if u.unit_type == 0 && Some(u.id.0) == self.world.player_id).then_some(hero);
        let (at, place) = if melee_face_fix_on() {
            let (raw, place) = self.movement.units.drawn_point(unit_id, now, chased)?;
            let origin = self.melee.last_chase_origin.filter(|(u, _)| *u == unit_id).map(|(_, p)| p);
            (resolve_melee_face(hero, raw, origin), place)
        } else {
            let (at, _, place) = self.movement.units.reach_place(unit_id, now, chased)?;
            ([f32::from(at[0]), f32::from(at[1])], place)
        };
        if move_trace_on() || at != planned.target_subtile {
            eprintln!("melee: skill {} at unit {unit_id} written {now} ms faces the unit's place {at:?} ({place:?}); registry point {:?}, hero [{:.2}, {:.2}]",
                planned.skill, planned.target_subtile, hero[0], hero[1]);
        }
        Some(at)
    }

    /// The point of a skill at a
    /// living monster is the monster's drawn place, for every skill. The cast plan's point is the registry point
    /// ([`Self::unit_face`]: a walk does not move it), and it is the point the drawn cast is aimed at
    /// (`world_host` `PlayerCast::target_xz`: the hero's facing and a drawn missile's direction) and the point
    /// the drawn Charge travel (`charge_travel`) and Leap landing (`leap_written`) go to. The written command
    /// carries the unit's type and id only, so the server aims at its own unit. Presentation only: no range test and
    /// no command reads the new point. None: not a living monster the lane knows, or `D2R_UNIT_AIM=0`.
    pub(super) fn unit_aim(&self, planned: &PlannedCast, now: u64) -> Option<[f32; 2]> {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("D2R_UNIT_AIM").map_or(true, |v| v.trim() != "0")) {
            return None;
        }
        let CastTarget::Unit { unit_type, unit_id } = planned.command.target else { return None };
        if unit_type != u32::from(UNIT_MONSTER) {
            return None;
        }
        let m = self.world.monsters.get(ServerUnitId(unit_id)).filter(|m| m.alive())?;
        let hero = self.movement.predicted(now)?;
        let chased = matches!(m.aim, Some(Aim::Unit(u)) if u.unit_type == 0 && Some(u.id.0) == self.world.player_id).then_some(hero);
        let (at, place) = if melee_face_fix_on() {
            let (raw, place) = self.movement.units.drawn_point(unit_id, now, chased)?;
            let origin = self.melee.last_chase_origin.filter(|(u, _)| *u == unit_id).map(|(_, p)| p);
            let resolved = if self.skill_weapon_class(planned.skill) == Some(1) {
                resolve_melee_face(hero, raw, origin)
            } else {
                raw
            };
            (resolved, place)
        } else {
            let (at, _, place) = self.movement.units.reach_place(unit_id, now, chased)?;
            ([f32::from(at[0]), f32::from(at[1])], place)
        };
        if at != planned.target_subtile {
            let off = (at[0] - planned.target_subtile[0]).hypot(at[1] - planned.target_subtile[1]);
            eprintln!("casts: skill {} at unit {unit_id} {now} ms aims at the unit's place {at:?} ({place:?}), {off:.2} from its registry point {:?}; hero [{:.2}, {:.2}]",
                planned.skill, planned.target_subtile, hero[0], hero[1]);
        }
        Some(at)
    }

    fn ranged_weapon_equipped(&self) -> Option<bool> {
        if let Some((_, ranged)) = active_tables()
            && let Some(code) = self.weapon_code()
        {
            return match code {
                Some(c) => ranged.get(c.as_str()).copied(),
                None => Some(false),
            };
        }
        crate::casts::ranged_weapon_equipped(&self.world.items)
    }

    pub(super) fn is_rmb_melee_walk_skill(&self, skill: u16) -> bool {
        let Some(row) = self.casts.row(skill) else { return false };
        let ranged = if row.range_both {
            let Some(r) = self.ranged_weapon_equipped() else { return false };
            r
        } else {
            false
        };
        if !row.is_melee_attack(skill, ranged) {
            return false;
        }
        self.skill_weapon_class(skill).is_none_or(|wc| wc == 1)
    }

    pub(super) fn acquire_melee_target(&self, cursor: Position, now: u64) -> Option<u32> {
        if self.movement.life != LifeState::Alive
            || crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now))
        {
            return None;
        }
        let pets = self.world.pets.entries();
        let candidates = self.world.monsters.units().filter_map(|unit| {
            let key = crate::monster_view::ActorKey { id: unit.id, spawn: unit.spawn };
            let npc_interactable = crate::npc_pick::interact_target(&self.world, key).is_some();
            let pointer_eligible = self.pointer.cast_position(&self.world, key, false).is_some();
            if !is_attackable_hostile_monster(unit, pets, npc_interactable, pointer_eligible) {
                return None;
            }
            let (m, _) = self.melee_measure(unit.id.0, now)?;
            m.in_reach().then_some(MeleeCandidate { unit_id: unit.id.0, unit_pos: m.unit, hero_pos: m.hero })
        });
        pick_best_melee_target(candidates, cursor)
    }

    pub(super) fn rmb_melee_ground_walk(&mut self, target: Position, run: bool, now: u64, force: bool) -> bool {
        if self.movement.life != LifeState::Alive
            || crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now))
        {
            return false;
        }
        let Some(hero) = self.movement.predicted(now).or(self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)])) else {
            return false;
        };
        let hero_cell = [hero[0].floor().clamp(0., 65_535.) as u16, hero[1].floor().clamp(0., 65_535.) as u16];
        if [target.x, target.y] == hero_cell {
            if let Some(w) = self.melee.rmb_ground_walk.as_mut() {
                w.last_target = target;
                w.last_run = run;
            } else {
                self.melee.rmb_ground_walk = Some(RmbGroundWalk { last_target: target, last_sent_ms: now, last_hero: hero_cell, last_run: run });
            }
            return false;
        }
        let hero_walks = self.movement.drawn_moving(now);
        if !force && self.melee.rmb_ground_walk.is_some_and(|w| !w.should_send(target, hero_cell, run, hero_walks, now)) {
            if let Some(w) = self.melee.rmb_ground_walk.as_mut() {
                w.last_target = target;
                w.last_run = run;
            }
            return false;
        }
        self.movement_context();
        let move_run = run && self.world.hud.stamina != Some(0);
        let command = match self.movement.request_move(target, move_run, self.world.player_id, self.world.position, now) {
            Ok(command) => command,
            Err(_) => {
                if let Some(w) = self.melee.rmb_ground_walk.as_mut() {
                    w.last_target = target;
                    w.last_run = run;
                }
                return false;
            }
        };
        if let Err(e) = self.session.send_move(&command) {
            eprintln!("melee: could not send RMB ground walk {command:?}: {e}");
            return false;
        }
        if let Some(script) = self.movement_script.as_mut() {
            script.sent(&command);
        }
        self.melee.rmb_ground_walk = Some(RmbGroundWalk { last_target: target, last_sent_ms: now, last_hero: hero_cell, last_run: run });
        true
    }

    /// The skill weapon class of `skill` with the equipped weapon; None while a table or the inventory is unknown.
    fn skill_weapon_class(&self, skill: u16) -> Option<u8> {
        if let Some((ranges, ranged)) = active_tables() {
            let range = *ranges.get(&skill)?;
            let ranged_weapon = match self.weapon_code()? {
                Some(code) => *ranged.get(code.as_str())?,
                None => false,
            };
            return Some(weapon_class(range, ranged_weapon));
        }
        let row = self.casts.row(skill)?;
        if row.melee {
            return Some(1);
        }
        if row.range_both {
            return Some(if self.ranged_weapon_equipped()? { 2 } else { 1 });
        }
        None
    }

    /// A planned cast before it is written. True: the
    /// approach took it (a walk to the unit was written or is under way) and the cast is not written now.
    pub(super) fn melee_gate(&mut self, planned: &PlannedCast, now: u64) -> bool {
        if self.melee.replaying {
            return false;
        }
        let hand = planned.command.hand;
        let queued = self.melee.pending.take();
        self.melee.offered = None;
        // the outcome line of a queued skill that another cast replaces
        let replaced = |why: &str| {
            if let Some(p) = queued {
                eprintln!("melee: queued {:?} skill {} at unit {} dropped after {} ms and {} walk command(s): {why}", p.hand, p.skill, p.unit, now.saturating_sub(p.started_ms), p.walks);
            }
        };
        let CastTarget::Unit { unit_type, unit_id } = planned.command.target else {
            replaced("a cast that is not at a unit was written");
            return false;
        };
        if unit_type != u32::from(UNIT_MONSTER)
            || planned.command.stand
            || self.movement.life != LifeState::Alive
            || crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now))
            || self.skill_weapon_class(planned.skill) != Some(1)
        {
            replaced("a cast without an approach was written (another unit type, Shift, a skill that is not melee, town or death)");
            return false;
        }
        let Some((m, spawn)) = self.melee_measure(unit_id, now) else {
            replaced("the pressed unit is no living monster of the registry");
            return false;
        };
        let same = queued.filter(|p| (p.hand, p.skill, p.unit, p.spawn) == (hand, planned.skill, unit_id, spawn));
        if same.is_none() {
            replaced("a press with another hand, skill or unit took its place");
        }
        let hero_walks = if chase_fix_on() { self.movement.drawn_moving(now) } else { self.movement.moving() };
        if let Some(p) = same.filter(|p| on() && (p.refused > 0 || (chase_fix_on() && p.walks > 0)) && !p.writes(&m, hero_walks)) {
            // a held frame during chase or after a refusal: the tick walks up to the monster first
            self.melee.pending = Some(p);
            return true;
        }
        if m.in_reach() || !on() || (!chase_fix_on() && !m.in_command_distance()) {
            if move_trace_on() || !m.in_reach() || same.is_some() {
                let why = if m.in_reach() { "in reach" } else if !on() { "D2R_MELEE_APPROACH=0" } else { "too far for a walk command" };
                let queue = same.map_or(String::new(), |p| format!(", the skill queued {} ms ago with {} walk command(s)", now.saturating_sub(p.started_ms), p.walks));
                eprintln!("melee: press {now} ms {hand:?} skill {} unit {unit_id}: {} -> written at once ({why}{queue})", planned.skill, measure_text(&m));
            }
            if on() && m.in_reach() {
                let run = self.melee.run.unwrap_or(self.approach.run);
                let fresh = Pending { hand, skill: planned.skill, unit: unit_id, spawn, world: self.pointer.identity(), run, started_ms: now, walked: None, tick_ms: now, walks: 0, refused: 0, hold: None, hold_repeat: false };
                self.melee.offered = Some(same.unwrap_or(fresh));
            }
            return false;
        }
        if let Some(p) = same {
            // a held frame of the same press: the tick walks
            self.melee.pending = Some(p);
            return true;
        }
        let run = self.melee.run.unwrap_or(self.approach.run);
        let mut p = Pending { hand, skill: planned.skill, unit: unit_id, spawn, world: self.pointer.identity(), run, started_ms: now, walked: None, tick_ms: now, walks: 0, refused: 0, hold: None, hold_repeat: false };
        if !self.melee_walk(&mut p, &m, now) {
            return false;
        }
        self.melee.approaches += 1;
        if let Some(origin) = self.movement.predicted(now) {
            self.melee.last_chase_origin = Some((unit_id, origin));
        }
        eprintln!("melee: press {now} ms {hand:?} skill {} unit {unit_id}: {} -> {} to the unit, skill queued", planned.skill, measure_text(&m), if p.run { "run" } else { "walk" });
        self.melee.pending = Some(p);
        true
    }

    /// Writes the walk or run to the queued unit and draws it. False: refused or not written.
    fn melee_walk(&mut self, p: &mut Pending, m: &Measure, now: u64) -> bool {
        self.movement_context();
        let run = p.run && self.world.hud.stamina != Some(0);
        let target_pos = Position { x: m.unit[0], y: m.unit[1] };
        let res = if !m.in_command_distance() && chase_fix_on() {
            // Beyond one room (`command_reach`), a unit walk is ignored by the server; walk toward the unit's
            // sub-tile clamped to command reach until close enough for `0x02`/`0x04`.
            self.movement.request_move(target_pos, run, self.world.player_id, self.world.position, now)
        } else {
            let target = UnitTarget { presence: Some(p.unit), at: target_pos, size: m.size, own: None };
            self.movement.request_melee_walk(p.unit, target, run, self.world.player_id, self.world.position, now)
        };
        let command = match res {
            Ok(command) => command,
            Err(why) => {
                if move_trace_on() {
                    eprintln!("melee: walk to unit {} refused at {now} ms: {why:?}", p.unit);
                }
                return false;
            }
        };
        if let Err(e) = self.session.send_move(&command) {
            eprintln!("melee: could not send {command:?}: {e}");
            return false;
        }
        if let Some(script) = self.movement_script.as_mut() {
            script.sent(&command);
        }
        p.walked = Some((m.unit, m.hero));
        p.walks += 1;
        if move_trace_on() {
            eprintln!("move: wire {now} ms C2S {:#04x} melee approach {command:?} walk {} of this press, {}", command.opcode(), p.walks, measure_text(m));
        }
        true
    }

    /// Check whether to continue approaching or cast the queued skill.
    pub(super) fn tick_melee(&mut self, now: u64) {
        self.melee_refused(now);
        let Some(mut p) = self.melee.pending.take() else { return };
        if let Some(gesture) = p.hold
            && self.cast_feed.as_ref().is_some_and(|feed| feed.fire_bolt_aim_stand(gesture))
        {
            if let Some(hold) = self.fire_bolt_hold.as_mut().filter(|h| h.gesture == gesture)
                && now >= self.cast_lock_until
            {
                hold.cadence = crate::casts::FireBoltCadence::at(now);
            }
            return;
        }
        if now.saturating_sub(p.tick_ms) < CLIENT_TICK_MS {
            self.melee.pending = Some(p);
            return;
        }
        p.tick_ms = now;
        let skill = match p.hand {
            CastHand::Left => self.world.hud.left_skill,
            CastHand::Right => self.world.hud.right_skill,
        };
        let waited = now.saturating_sub(p.started_ms);
        if self.movement.life != LifeState::Alive || self.pointer.identity() != p.world || skill != Some(p.skill) {
            eprintln!("melee: queued {:?} skill {} at unit {} dropped after {waited} ms: the hero, the level or the hand's skill changed", p.hand, p.skill, p.unit);
            return;
        }
        if p.hold_repeat
            && (!self.melee.continuous_melee_attack() || p.hold.is_some_and(|g| !self.hold_still_active(g)))
        {
            return;
        }
        let Some((m, _)) = self.melee_measure(p.unit, now).filter(|&(_, spawn)| spawn == p.spawn) else {
            eprintln!("melee: queued {:?} skill {} at unit {} dropped after {waited} ms: the target is gone or dead", p.hand, p.skill, p.unit);
            return;
        };
        let hero_walks = if chase_fix_on() { self.movement.drawn_moving(now) } else { self.movement.moving() };
        if p.writes(&m, hero_walks) {
            eprintln!("melee: queued {:?} skill {} at unit {} written after {waited} ms and {} walk command(s){}: {}", p.hand, p.skill, p.unit, p.walks,
                if p.refused > 0 { format!(", refused {} time(s) before", p.refused) } else { String::new() }, measure_text(&m));
            let active_gesture = p.hold
                .or_else(|| {
                    self.fire_bolt_hold
                        .as_ref()
                        .filter(|h| h.gesture.kind.hand() == p.hand && h.gesture.kind.skill() == p.skill)
                        .map(|h| h.gesture)
                })
                .filter(|&g| self.melee.continuous_melee_attack() && self.hold_still_active(g));
            let hold_arg = active_gesture.map(|g| (g.kind, if p.hold_repeat { CastRepeat::Held } else { CastRepeat::Press }));
            self.melee.casts += 1;
            self.melee.replaying = true;
            self.melee.offered = Some(p);
            let before = self.session.commands_written();
            if active_gesture.is_none() {
                self.fire_bolt_hold = None;
            }
            self.end_left_ground_hold(now);
            let cast = self.cast_command(p.hand, CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: p.unit }, false, now, true, hold_arg, None);
            self.melee.replaying = false;
            self.melee.offered = None;
            if let (Some(gesture), Some((cast, sent_at))) = (active_gesture, cast) {
                self.arm_fire_bolt(gesture, cast, sent_at, false);
            } else if self.session.commands_written() == before {
                let skill_delay = self.world.resistance.player_state(crate::casts::STATE_SKILLDELAY) == Some(true);
                if chase_fix_on() && skill_delay && waited < EXPIRE_MS {
                    self.melee.pending = Some(p);
                    return;
                }
                eprintln!("melee: queued {:?} skill {} at unit {} was NOT written: the cast was refused (the casts line above) and the queue is dropped", p.hand, p.skill, p.unit);
            }
            return;
        }
        // after a refusal the walk is written even inside the reach the client measures
        if p.walks_again(&m, hero_walks) && (m.in_command_distance() || chase_fix_on()) && !m.touches() {
            self.melee_walk(&mut p, &m, now);
        }
        self.melee.pending = Some(p);
    }

    /// The refused swing (module note): the server moved the hero on after a written melee skill.
    fn melee_refused(&mut self, now: u64) {
        let Some(mut w) = self.melee.written else { return };
        if now.saturating_sub(w.at_ms) >= EXPIRE_MS || self.melee.pending.is_some() {
            self.melee.written = None;
            return;
        }
        let Some(server) = self.movement.confirmed_after(w.at_ms) else { return };
        let d = (f32::from(server.x) - w.stop[0]).hypot(f32::from(server.y) - w.stop[1]);
        let tolerance = self.movement.verify_tolerance();
        let first = w.after;
        let moved_on = w.moved_on(self.movement.confirmed_after(w.at_ms + self.movement.round_trip() + CLIENT_TICK_MS));
        self.melee.written = Some(w);
        if first.is_none() && let Some(p) = w.after {
            eprintln!("melee: {:?} skill {} at unit {} written at {} ms: {} ms later the server has the hero on ({}, {}), {d:.2} from the point of the write; watched for a run",
                w.p.hand, w.p.skill, w.p.unit, w.at_ms, now.saturating_sub(w.at_ms), p.x, p.y);
        }
        if !w.refused_by(server, tolerance as f32) && !moved_on {
            return;
        }
        self.melee.written = None;
        self.melee.refusals += 1;
        let waited = now.saturating_sub(w.at_ms);
        let sign = match first.filter(|_| moved_on) {
            Some(f) => format!("it stood on ({}, {}) after the command arrived and moved on", f.x, f.y),
            None => format!("tolerance {tolerance}"),
        };
        eprintln!("melee: {:?} skill {} at unit {} written at {} ms was not started: {waited} ms later the server has the hero on ({}, {}), {d:.2} from the point of the write [{:.2}, {:.2}] ({sign}): it runs to the unit; walk and skill queued again",
            w.p.hand, w.p.skill, w.p.unit, w.at_ms, server.x, server.y, w.stop[0], w.stop[1]);
        // the tick below writes the walk
        self.melee.pending = Some(Pending { walked: None, tick_ms: 0, refused: w.p.refused + 1, ..w.p });
    }

    /// A skill command was written. A drawn walk ends where the hero is drawn, unless the skill draws its own travel.
    pub(super) fn cast_written(&mut self, planned: &PlannedCast, now: u64) {
        if !skips_cast_stops_walk(&self.casts, planned.skill, d2r_assets::skill_identity::retail) {
            self.movement.cast_stops_walk(now);
        }
        // a melee skill at a monster: its start is watched (module note "the refused swing")
        let offered = self.melee.offered.take().filter(|p| {
            retry_on() && p.hand == planned.command.hand && p.skill == planned.skill
                && planned.command.target == (CastTarget::Unit { unit_type: u32::from(UNIT_MONSTER), unit_id: p.unit })
        });
        self.melee.written = offered.and_then(|p| {
            let stop = self.movement.predicted(now).or(self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]))?;
            Some(Written { p, at_ms: now, stop, server: self.movement.confirmed_after(0), after: None })
        });
    }
}

/// Whirlwind and Charge by their row functions; Leap (132) and Leap Attack (143) only as the retail skills.
fn skips_cast_stops_walk(casts: &CastGuard, skill: u16, retail: impl Fn(u32) -> bool) -> bool {
    casts.is_whirlwind(skill) || casts.is_charge(skill) || (matches!(skill, 132 | 143) && retail(u32::from(skill)))
}

fn measure_text(m: &Measure) -> String {
    format!(
        "hero ({}, {}) unit ({}, {}) size {} place {} distance {} reach {}{}{}",
        m.hero[0],
        m.hero[1],
        m.unit[0],
        m.unit[1],
        m.size,
        m.place.map_or("last point (registry)".to_owned(), |k| format!("{k:?}")),
        m.distance,
        m.reach,
        if m.moving { " (moving target)" } else { "" },
        m.blocked.map_or(String::new(), |c| format!(", line blocked on ({}, {})", c[0], c[1]))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_weapon_class_follows_the_range_column_and_the_weapon() {
        let skills = b"skill\t*Id\trange\nAttack\t0\tboth\nKick\t1\th2h\nThrow\t2\trng\nFire Bolt\t36\tnone\nTelekinesis\t43\tloc\nBlank\t9\t\n";
        let ranges = skill_ranges(skills).unwrap();
        assert_eq!(ranges[&0], Range::Both);
        assert_eq!((ranges[&1], ranges[&2], ranges[&36], ranges[&43], ranges[&9]), (Range::HandToHand, Range::Ranged, Range::None, Range::Location, Range::None));
        assert!(skill_ranges(b"skill\t*Id\nAttack\t0\n").is_none(), "a table without the column is unknown");
        let weapons = ranged_weapons(b"name\tcode\twclass\nShort Bow\tsbw\tbow\nLight Crossbow\tlxb\txbw\nHand Axe\thax\t1hs\n").unwrap();
        assert_eq!((weapons["sbw"], weapons["lxb"], weapons["hax"]), (true, true, false));
        // Attack is melee unless a bow or crossbow is drawn.
        assert_eq!((weapon_class(Range::Both, false), weapon_class(Range::Both, true)), (1, 2));
        assert_eq!((weapon_class(Range::HandToHand, true), weapon_class(Range::Ranged, false), weapon_class(Range::None, false), weapon_class(Range::Location, false)), (1, 2, 0, 4));
    }

    fn travel_guard(rows: &[(u16, u16)]) -> CastGuard {
        let mut t = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tsrvdofunc\n");
        for id in 0..=724u16 {
            let func = rows.iter().find(|r| r.0 == id).map_or(0, |r| r.1);
            t.push_str(&format!("s{id}\t{id}\t1\t0\t0\t0\t0\t0\t0\t{func}\n"));
        }
        CastGuard::new(Some(crate::casts::SkillCosts::parse(&t).unwrap()))
    }

    #[test]
    fn custom_whirlwind_and_charge_rows_draw_their_own_travel() {
        let casts = travel_guard(&[(177, 67), (724, 76)]);
        assert!(skips_cast_stops_walk(&casts, 724, |_| false));
        assert!(skips_cast_stops_walk(&casts, 177, |_| false));
        assert!(!skips_cast_stops_walk(&casts, 1, |_| true));
    }

    #[test]
    fn repurposed_leap_ids_stop_the_walk() {
        let casts = travel_guard(&[]);
        for skill in [107, 132, 143, 151] {
            assert!(!skips_cast_stops_walk(&casts, skill, |_| false), "{skill}");
        }
    }

    #[test]
    fn the_retail_travel_skills_still_draw_their_own_travel() {
        let tabled = travel_guard(&[(107, 67), (132, 77), (143, 78), (151, 76)]);
        for casts in [tabled, CastGuard::new(None)] {
            for skill in [107, 132, 143, 151] {
                assert!(skips_cast_stops_walk(&casts, skill, |_| true), "{skill}");
            }
        }
    }

    /// A blocked line prevents a swing unless the hero touches the target.
    #[test]
    fn a_blocked_line_is_out_of_reach_unless_the_hero_touches() {
        // the offset (4, 0) to a size 2 monster has the range 2: in reach with reach 2
        let mut m = Measure::new([5000.5, 5000.5], [5004, 5000], 2, None, false, 2);
        assert!(m.in_reach() && m.line_tested() && !m.touches(), "{m:?}");
        m.blocked = Some([5002, 5000]);
        assert!(!m.in_reach());
        assert!(measure_text(&m).ends_with(", line blocked on (5002, 5000)"), "{}", measure_text(&m));
        // touching: no line test
        let mut touching = Measure::new([5000.5, 5000.5], [5002, 5000], 2, None, false, 1);
        assert!(touching.touches() && !touching.line_tested());
        touching.blocked = Some([5001, 5000]);
        assert!(touching.in_reach());
        // out of the reach: no line test either
        assert!(!Measure::new([5000.5, 5000.5], [5008, 5000], 2, None, false, 1).line_tested());
    }

    /// Charge receives no extra reach against moving targets.
    #[test]
    fn a_skill_start_tests_the_reach_without_the_moving_target() {
        // offset (4, 0) between two size 2 units has the range 2: in reach of a press (reach 1 + 1 moving)
        let press = Measure::new([5000.5, 5000.5], [5004, 5000], 2, None, true, 1);
        assert!(press.in_reach());
        let start = press.at_start();
        assert_eq!((start.reach, start.moving, start.in_reach()), (1, false, false));
        // a standing target: the same test
        let stand = Measure::new([5000.5, 5000.5], [5003, 5000], 2, None, false, 1);
        assert_eq!((stand.at_start().reach, stand.at_start().in_reach()), (stand.reach, stand.in_reach()));
        // a blocked line inside the reach: the charge travels
        let mut wall = Measure::new([5000.5, 5000.5], [5004, 5000], 2, None, false, 2);
        assert!(wall.at_start().in_reach() && !wall.touches());
        wall.blocked = Some([5002, 5000]);
        assert!(!wall.at_start().in_reach());
    }

    #[test]
    fn the_reach_takes_the_weapon_and_a_moving_target() {
        // offset (4, 0) between two size 2 units has the range 2
        let stand = Measure::new([5000.9, 5000.2], [5004, 5000], 2, Some(PlaceKind::Stands), false, 1);
        assert_eq!((stand.hero, stand.distance, stand.reach), ([5000, 5000], 2, 1));
        assert!(!stand.in_reach() && stand.in_command_distance());
        // the same offset: a walking target is in reach, and so is a standing one with `rangeadder` 1
        assert!(Measure::new([5000., 5000.], [5004, 5000], 2, Some(PlaceKind::Walks), true, 1).in_reach());
        assert!(Measure::new([5000., 5000.], [5004, 5000], 2, None, false, 2).in_reach());
        // touching units are in reach whatever the weapon
        assert!(Measure::new([5000., 5000.], [5002, 5001], 2, None, false, 1).in_reach());
        let far = Measure::new([5000., 5000.], [5060, 5000], 2, None, false, 1);
        assert!(!far.in_reach() && !far.in_command_distance());
    }

    #[test]
    fn the_walk_is_written_again_when_the_target_moved_or_the_walk_ended_elsewhere() {
        let m = |hero: [f32; 2], unit: [u16; 2]| Measure::new(hero, unit, 2, Some(PlaceKind::Walks), true, 1);
        let mut p = Pending { hand: CastHand::Left, skill: 0, unit: 7, spawn: 1, world: None, run: true, started_ms: 0, walked: None, tick_ms: 0, walks: 0, refused: 0, hold: None, hold_repeat: false };
        assert!(p.walks_again(&m([5000., 5000.], [5020, 5000]), false), "nothing written yet");
        p.walked = Some(([5020, 5000], [5000, 5000]));
        // the hero walks, the target keeps its sub-tile: nothing new
        assert!(!p.walks_again(&m([5006., 5000.], [5020, 5000]), true));
        // the target's sub-tile changed
        assert!(p.walks_again(&m([5006., 5000.], [5021, 5000]), true));
        // the drawn walk ended short (a closed step) and the target did not move: once more from there
        assert!(p.walks_again(&m([5009., 5000.], [5020, 5000]), false));
        p.walked = Some(([5020, 5000], [5009, 5000]));
        assert!(!p.walks_again(&m([5009., 5000.], [5020, 5000]), false), "not again from the same sub-tile");
    }

    #[test]
    fn a_refused_skill_is_written_again_only_at_the_monster() {
        let m = |hero: [f32; 2]| Measure::new(hero, [5008, 5000], 2, Some(PlaceKind::Walks), true, 3);
        let mut p = Pending { hand: CastHand::Left, skill: 0, unit: 7, spawn: 1, world: None, run: true, started_ms: 0, walked: None, tick_ms: 0, walks: 0, refused: 0, hold: None, hold_repeat: false };
        let (edge, touching) = (m([5003., 5000.]), m([5005., 5000.]));
        assert_eq!((edge.distance, edge.reach, touching.distance), (4, 4, 0));
        // never refused: the classic rule, at the edge of the reach
        assert!(p.writes(&edge, true) && !p.writes(&m([5002., 5000.]), true));
        // refused once: not at the edge while the hero walks or before a walk was written, ...
        p.refused = 1;
        assert!(!p.writes(&edge, true) && !p.writes(&edge, false));
        // ... but when the hero touches the monster, or its written walk ended in reach
        assert!(p.writes(&touching, true));
        p.walked = Some(([5008, 5000], [4990, 5000]));
        assert!(p.writes(&edge, false) && !p.writes(&edge, true));
        assert!(!p.writes(&m([4990., 5000.]), false), "out of reach stays out of reach");
    }

    /// The second sign: the first server point after the command arrived is where a started skill stands the hero;
    /// the same point again is no refusal, another point is.
    #[test]
    fn a_hero_that_moves_on_after_the_command_arrived_was_refused() {
        let p = Pending { hand: CastHand::Left, skill: 0, unit: 21, spawn: 1, world: None, run: true, started_ms: 0, walked: None, tick_ms: 0, walks: 1, refused: 0, hold: None, hold_repeat: false };
        let at = |x, y| Position { x, y };
        let mut w = Written { p, at_ms: 1000, stop: [4687., 4643.], server: Some(at(4685, 4643)), after: None };
        assert!(!w.moved_on(None), "no server point after the arrival yet");
        assert!(!w.moved_on(Some(at(4686, 4643))), "the first point is where the command met the hero");
        assert!(!w.moved_on(Some(at(4686, 4643))), "the same point again: the hero stands");
        assert!(w.moved_on(Some(at(4688, 4643))), "two sub-tiles on, within the verify tolerance: the hero runs to the unit");
        assert!(!w.refused_by(at(4688, 4643), 3.), "the first sign does not see this run");
    }

    #[test]
    fn a_server_point_that_did_not_move_is_no_refusal() {
        let p = Pending { hand: CastHand::Left, skill: 0, unit: 21, spawn: 1, world: None, run: true, started_ms: 0, walked: None, tick_ms: 0, walks: 0, refused: 0, hold: None, hold_repeat: false };
        let at = |x, y| Position { x, y };
        // Model a server run from (4685, 4643) to (4694, 4642) after the first command.
        let w = Written { p, at_ms: 22_224, stop: [4687., 4643.], server: Some(at(4685, 4643)), after: None };
        assert!(w.refused_by(at(4694, 4642), 3.));
        assert!(!w.refused_by(at(4686, 4643), 3.), "a late point of the walk before");
        // the second write: the drawn hero 5 from the server's, which stays where it was and swings
        let w = Written { p, at_ms: 22_851, stop: [4689., 4643.], server: Some(at(4694, 4642)), after: None };
        assert!(!w.refused_by(at(4694, 4642), 3.) && !w.refused_by(at(4695, 4643), 3.));
        assert!(w.refused_by(at(4700, 4642), 3.), "it ran on");
        // no server point before the write: the point of the write decides
        let w = Written { server: None, ..w };
        assert!(w.refused_by(at(4694, 4642), 3.) && !w.refused_by(at(4690, 4643), 3.));
    }

    #[test]
    fn a_monster_moves_in_walk_and_run_and_a_vulture_in_its_flight_modes() {
        assert!(moving_mode(mode::WALK, Some(19), "fallen1") && moving_mode(mode::RUN, None, "fallen1"));
        assert!(!moving_mode(mode::NEUTRAL, Some(19), "fallen1") && !moving_mode(mode::ATTACK1, Some(19), "fallen1"));
        assert!(!moving_mode(mode::SKILL1, Some(19), "fallen1"));
        assert!(moving_mode(mode::SKILL1, Some(VULTURE_BASE), "vulture3") && moving_mode(mode::SKILL2, None, "vulture2"));
        assert!(!moving_mode(mode::ATTACK2, Some(VULTURE_BASE), "vulture1"));
        // The Bash approach shares this rule; a doom knight attacking or blocking is not moving
        assert!(!moving_mode(mode::ATTACK2, Some(0), "doomknight1") && !moving_mode(mode::BLOCK, None, "doomknight3"));
    }

    #[test]
    fn a_new_command_clears_the_queue_and_a_held_frame_does_not() {
        assert!(MeleeApproach::cleared_by(&Action::Resurrect));
        assert!(MeleeApproach::cleared_by(&Action::Closed));
        assert!(!MeleeApproach::cleared_by(&Action::ApproachRun { run: true }));
        assert!(!MeleeApproach::cleared_by(&Action::CastHeld(crate::casts::HeldStep::Release { hand: CastHand::Left })));
    }

    /// 1. While actively running (`walks > 0 && hero_walks`) after a moving target (`m.moving`), `Pending::writes`
    ///    waits past the `+1` moving-target edge (`distance == reach`) so client lead does not cause silent server
    ///    refusals, while still swinging immediately once 1 sub-tile closer (`distance < reach`) or once the drawn
    ///    walk finishes (`!hero_walks`) or on an initial press (`walks == 0`).
    /// 2. `ServerUnits::actively_moving` reports `Some(true)` while a `0x67` walk is in flight and `Some(false)`
    ///    once it has reached its destination, preventing a stale `+1` reach bonus on a stopped monster.
    #[test]
    fn moving_target_chase_tightens_running_edge_and_clears_finished_walk() {
        // offset (4, 0) -> distance 2 (exact moving edge for reach 1+1=2); offset (3, 1) -> distance 1 (not touching)
        let moving_edge = Measure::new([5000., 5000.], [5004, 5000], 2, Some(PlaceKind::Drawn), true, 1);
        let moving_close = Measure::new([5001., 5001.], [5004, 5000], 2, Some(PlaceKind::Drawn), true, 1);
        assert_eq!((moving_edge.distance, moving_edge.reach), (2, 2));
        assert_eq!((moving_close.distance, moving_close.reach, moving_close.touches()), (1, 2, false));

        let mut p = Pending { hand: CastHand::Left, skill: 0, unit: 7, spawn: 1, world: None, run: true, started_ms: 0, walked: Some(([5004, 5000], [4995, 5000])), tick_ms: 0, walks: 1, refused: 0, hold: None, hold_repeat: false };
        // Actively running at exact `+1` edge: holds swing 1 sub-tile to cover client lead
        assert!(!p.writes_with_chase(&moving_edge, true, true));
        // 1 sub-tile closer while running, or once drawn walk ends: swings immediately
        assert!(p.writes_with_chase(&moving_close, true, true));
        assert!(p.writes_with_chase(&moving_edge, false, true));
        // Kill-switch off restores immediate edge write
        assert!(p.writes_with_chase(&moving_edge, true, false));
        // Initial standing/unwalked press (walks == 0) swings at edge immediately
        p.walks = 0;
        assert!(p.writes_with_chase(&moving_edge, true, true));

        // Monster 0x67 walk finishes after distance/speed seconds -> actively_moving transitions true -> false
        let mut units = super::super::movement::units::ServerUnits::default();
        let path = crate::monster_motion::MonsterPath {
            from: [5010., 5000.],
            to: [5014., 5000.],
            speed: 4.,
            since_ms: 1_000,
            chase: None,
            corners: crate::monster_motion::Corners::NONE,
        };
        let fact = super::super::movement::units::UnitFact {
            id: 7,
            at: Position { x: 5010, y: 5000 },
            walk: Some(Some(Position { x: 5014, y: 5000 })),
            speed: Some(4.),
            big: false,
            size: 2,
            drawn: Some((Some(path), [5010., 5000.])),
        };
        units.set([fact].into_iter(), 1_000);
        assert_eq!(units.actively_moving(7, 1_500), Some(true), "halfway through 1 s walk");
        assert_eq!(units.actively_moving(7, 2_050), Some(false), "0x67 walk reached destination");
    }

    #[test]
    fn melee_face_prevents_180_flip_on_chase_overshoot() {
        // Hero chased from [5000, 5000] toward monster at [5010, 5000] (+x direction).
        // Case 1: normal separation ahead of hero -> keeps exact monster point.
        assert_eq!(resolve_melee_face([5008.0, 5000.0], [5010.0, 5000.0], Some([5000.0, 5000.0])), [5010.0, 5000.0]);
        // Case 2: hero slightly overshot monster to [5010.8, 5000.0] -> raw delta is (-0.8, 0) which would flip 180 deg!
        // resolve_melee_face keeps the chase heading (+x) instead of flipping backward.
        let faced = resolve_melee_face([5010.8, 5000.0], [5010.0, 5000.0], Some([5000.0, 5000.0]));
        assert!(faced[0] > 5010.8, "must stay facing +x along chase heading, got {faced:?}");
        // Case 3: exact overlap -> projects forward along chase heading.
        let overlap = resolve_melee_face([5010.0, 5000.0], [5010.0, 5000.0], Some([5000.0, 5000.0]));
        assert!(overlap[0] > 5010.0, "overlap must face forward along chase heading, got {overlap:?}");
    }

    #[test]
    fn melee_target_auto_acquire_prioritizes_cursor_then_hero_then_unit_id() {
        let cursor = Position { x: 5005, y: 5000 };
        let hero = [5000, 5000];
        let cands = [
            MeleeCandidate { unit_id: 30, unit_pos: [5001, 5000], hero_pos: hero },
            MeleeCandidate { unit_id: 10, unit_pos: [5004, 5000], hero_pos: hero },
        ];
        assert_eq!(pick_best_melee_target(cands, cursor), Some(10), "closest to cursor wins");

        let cursor_tie = Position { x: 5002, y: 5000 };
        let tie_cursor = [
            MeleeCandidate { unit_id: 20, unit_pos: [5003, 5000], hero_pos: hero },
            MeleeCandidate { unit_id: 25, unit_pos: [5001, 5000], hero_pos: hero },
        ];
        assert_eq!(pick_best_melee_target(tie_cursor, cursor_tie), Some(25), "tie breaks by closest to hero");

        let tie_both = [
            MeleeCandidate { unit_id: 42, unit_pos: [5002, 5001], hero_pos: hero },
            MeleeCandidate { unit_id: 19, unit_pos: [5002, 4999], hero_pos: hero },
        ];
        assert_eq!(pick_best_melee_target(tie_both, cursor_tie), Some(19), "full tie breaks by lowest unit_id");
    }

    #[test]
    fn hostile_melee_candidate_excludes_dead_corpse_npc_pet_hireling_and_unselectable() {
        use d2_gs::hirelings::PetEntry;
        use d2_gs::monsters::{MonsterPacket, OP_ASSIGN, decode};
        use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
        use std::collections::HashSet;
        use std::sync::Arc;

        struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
        impl MonsterFiles for Fake {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.get(rel).cloned().ok_or_else(|| rel.to_string())
            }
            fn contains(&self, rel: &str) -> bool {
                self.1.contains(rel)
            }
        }
        let monstats = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tnpc\tinteract\tinTown\tkillable\n\
            fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\t\t\t\t1\n\
            akara\t148\takara\tAkara\takara\tPS\t1\t1\t1\t1\t\n\
            statue\t537\tstatue\tStatue\tstatue\tST\t1\t\t1\t\t1\n\
            critter\t200\tcritter\tCritter\tcritter\tCR\t1\t\t\t\t0\n";
        let monstats2 = "Id\tSizeX\tisSel\talSel\tnoSel\tshiftSel\tcorpseSel\n\
            fallen1\t2\t1\t0\t0\t0\t1\n\
            akara\t2\t1\t0\t0\t0\t0\n\
            statue\t2\t1\t0\t0\t0\t0\n\
            critter\t1\t0\t0\t1\t0\t0\n";
        let strings = br#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"Akara","enUS":"Akara"},{"Key":"Statue","enUS":"Statue"},{"Key":"Critter","enUS":"Critter"}]"#;
        let hd = br#"{"fallen1":"fallen1","akara":"akara","statue":"statue","critter":"critter"}"#;
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, monstats.as_bytes().to_vec());
        files.insert(cat::MONSTATS2, monstats2.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        let exists = [cat::entity_path(EntityFolder::Enemy, "fallen1")].into_iter().collect();
        let mut reg = crate::monsters::MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))));

        let assign = |id: u32, class: u16, life: u8, monmode: u8| {
            let mut p = vec![OP_ASSIGN];
            p.extend_from_slice(&id.to_le_bytes());
            p.extend_from_slice(&class.to_le_bytes());
            p.extend_from_slice(&5002u16.to_le_bytes());
            p.extend_from_slice(&5000u16.to_le_bytes());
            p.push(life);
            p.push(14);
            p.push(monmode);
            let (pkt, _): (MonsterPacket, usize) = decode(&p).unwrap().unwrap();
            pkt
        };
        reg.apply(&assign(1, 19, 100, mode::NEUTRAL));
        reg.apply(&assign(2, 19, 0, mode::DEAD));
        reg.apply(&assign(3, 19, 100, mode::DEATH));
        reg.apply(&assign(4, 148, 100, mode::NEUTRAL));
        reg.apply(&assign(5, 537, 100, mode::NEUTRAL));
        reg.apply(&assign(6, 200, 100, mode::NEUTRAL));
        reg.apply(&assign(7, 19, 100, mode::NEUTRAL));
        reg.apply(&assign(8, 19, 100, mode::NEUTRAL));

        let pets = [
            PetEntry { pet_type: 7, monster_class: 19, pet: 7, owner: 1, name: None },
            PetEntry { pet_type: 1, monster_class: 19, pet: 8, owner: 99, name: None },
        ];

        assert!(is_attackable_hostile_monster(reg.get(ServerUnitId(1)).unwrap(), &pets, false, true));
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(1)).unwrap(), &pets, true, true), "town/side NPC interactable excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(1)).unwrap(), &pets, false, false), "pointer-ineligible excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(2)).unwrap(), &pets, false, true), "dead corpse excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(3)).unwrap(), &pets, false, true), "dying monster excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(4)).unwrap(), &pets, false, true), "NPC excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(5)).unwrap(), &pets, false, true), "interactable statue excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(6)).unwrap(), &pets, false, true), "unkillable/unselectable excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(7)).unwrap(), &pets, false, true), "own pet/hireling excluded");
        assert!(!is_attackable_hostile_monster(reg.get(ServerUnitId(8)).unwrap(), &pets, false, true), "party pet/minion excluded");
    }

    #[test]
    fn rmb_ground_walk_throttle_and_pending_hold_state_machine() {
        let w = RmbGroundWalk { last_target: Position { x: 5010, y: 5000 }, last_sent_ms: 1000, last_hero: [5000, 5000], last_run: true };
        assert!(!w.should_send(Position { x: 5012, y: 5000 }, [5001, 5000], true, true, 1100), "throttled while walking");
        assert!(w.should_send(Position { x: 5010, y: 5000 }, [5001, 5000], false, true, 1050), "gait change sends immediately");
        assert!(w.should_send(Position { x: 5012, y: 5000 }, [5002, 5000], true, true, 1160), "new target after throttle window");
        assert!(!w.should_send(Position { x: 5010, y: 5000 }, [5002, 5000], true, true, 1200), "same target while still walking");
        assert!(w.should_send(Position { x: 5010, y: 5000 }, [5004, 5000], true, false, 1050), "walk ended at new cell");

        let mut m = MeleeApproach::default();
        assert!(m.continuous_melee_attack());
        assert!(!MeleeApproach::cleared_by(&Action::SetContinuousMeleeAttack(false)));

        let mut cw = crate::world::ClientWorld::new("Hero");
        cw.apply(&d2_gs::d2gs::WorldEvent::PlayerAssigned { id: 1, class: 3, name: b"Hero".to_vec(), position: Position { x: 5000, y: 5000 } });
        let gesture = crate::casts::PointerHoldGesture {
            kind: crate::casts::PointerHoldKind::RightGeneric { skill: 106 },
            edge: 1,
            weapon_set: crate::presentation::WeaponSet::One,
            owner: cw.hud.skill_owner.unwrap(),
            world: WorldIdentity { act: 0, area: 2, seed: 1 },
            level: None,
            quick_vk: None,
        };
        m.pending = Some(Pending {
            hand: CastHand::Right, skill: 106, unit: 9, spawn: 1, world: None, run: true,
            started_ms: 0, walked: None, tick_ms: 0, walks: 1, refused: 0, hold: None, hold_repeat: false,
        });
        m.attach_hold(gesture, false);
        assert_eq!(m.pending.unwrap().hold, Some(gesture));
        assert!(!m.pending.unwrap().hold_repeat);
        m.attach_hold(gesture, true);
        assert!(!m.pending.unwrap().hold_repeat, "same gesture keeps initial-press flag");
        assert!(!m.cancel_hold_repeat(CastHand::Right), "single-click initial press survives release");
        assert!(!m.clear_pending_hold(), "toggling OFF preserves single-click swing but clears hold");
        assert_eq!(m.pending.unwrap().hold, None);

        m.attach_hold(gesture, true);
        assert!(m.pending.unwrap().hold_repeat);
        assert!(m.cancel_hold_repeat(CastHand::Right), "held-repeat chase cancels on release");
        assert!(m.pending.is_none());
    }
}
