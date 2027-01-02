//! The other player units of the game for the world frame (presentation only).
//!
//! The server owns their positions, modes and lives; this tracker follows its messages and draws between them:
//!
//! - Units: a 0x59 (`WorldEvent::PlayerAssigned`) of another id adds a player unit (name, class, position). A 0x59 of
//!   an id already tracked is a new generation (the world frame draws a new actor). A 0x0A of unit type 0 retires
//!   that unit from view. The roster's 0x5C also retires a departing player's id; independently assigned corpses
//!   keep their own lifetimes.
//! - Treat a new 0x59 id with a known player's name as a corpse, including the local player's.
//!   A 0x74 or 0x8E assignment also links a corpse to its owner. Draw the corpse dead.
//! - Position: 0x0F (`WorldEvent::Movement`) walks / runs from the drawn point toward its target at the unit's
//!   ground speed and stops there. For 0x10 (move to a unit) the mover's point corrects its origin; the packet's
//!   typed unit names the destination, if currently in view. A later update can move that same incarnation.
//!   0x0D (stop / hit) and 0x15 place or stop it; 0x16 supplies the current server point.
//! - Keep travel anchored at the drawn point for 0x0F, 0x10 and 0x16 within [`CLASSIC_OTHER_TOLERANCE`]
//!   per axis. Correct larger gaps and apply a standing unit's 0x16 position immediately.
//! - Walk / run codes are 0x00 / 0x18 for 0x10 and 0x01 / 0x17 for 0x0F. The actor walks or
//!   runs while the path travels, then stands; the local hero's rule (`locomotion::Motion::of`) with the unit's class velocities and its 0x20
//!   stat 67. Death (0x08) plays the death clip once, dead (0x09) holds the dead clip, any later travel or neutral
//!   mode is alive again.
//! - Look: the class of its 0x59 and its worn items (0x9D items held by the unit at body locations head / tors /
//!   right arm / left arm, `crate::live_items`).
//!
//! HYPOTHESIS: the path is a straight line at the class speed (the original path finder is not run); other players'
//! town state is the local one (TownWalk / TownNeutral in the local town).
//! - Item speed: FRW (stat 96) and item stat 67 are the totals of the items the unit wears
//!   ([`OthersTracker::set_item_speeds`], `ResistanceFeed::unit_item_totals`), recomputed when the items change;
//!   a travelling unit continues from its drawn point at the new speed. HYPOTHESIS: the server sends the full stat
//!   lists of other players' worn items (community knowledge: classic item viewers read them from the client's unit
//!   data); not yet seen in a live capture with a magic item.
//!
//! - others-rate: the states of the unit (0xAA / 0xA8 stat lists, `ResistanceFeed::unit_state_totals`) add
//!   to the item totals ([`unit_speed`]): Burst of Speed, Vigor, Frenzy, Feral Rage, Increased Speed (a passive
//!   state, sent to every viewer), Holy Freeze, Decrepify and chill change the drawn speed; the cast pose carries the
//!   unit's cast and attack rates ([`ItemSpeed::rates`]: stat 105, stat 68 with the weapon speed, stat 93).
//!
//! UNRESOLVED: other players' charms (their inventory is not sent: charm FRW / IAS / FCR are missing, the server's
//! points correct the drift), stamina, knockback and get-hit poses (they stand), the corpse's facing.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{ServerUnitId, UnitRef};
use d2_gs::movement::{PlayerMessage, ServerMotion};
use d2_gs::skill_casts::CastPacket;

use super::PredictedPath;
use super::locomotion::{ClassVelocity, Locomotion, Motion, SpeedStats, VELOCITY_PERCENT};
use crate::live_items::{Holder, LiveItems, Place};

/// Body locations drawn on a player (wire body location -> `frontend_hero::gfx` location).
const WORN: [(u8, &str); 4] = [(1, "head"), (3, "tors"), (4, "rarm"), (5, "larm")];

/// The life of another player unit as its messages show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OtherLife {
    #[default]
    Alive,
    /// A death mode code (0x08) at this lane time.
    Dying(u64),
    Dead,
}

/// One other player unit.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherUnit {
    pub id: u32,
    pub generation: u32,
    pub name: Vec<u8>,
    pub class: u8,
    /// The last server position, including updates whose drift was hidden by the drawn path.
    pub confirmed: Position,
    /// The drawn path (lane ms): from the last server point toward the server's target, stopping there.
    pub path: PredictedPath,
    /// The travel mode of the path (walk / run) and its motion; None: standing.
    pub travel: Option<Motion>,
    unit_move: Option<UnitMove>,
    pub life: OtherLife,
    /// A corpse: its player's unit id.
    pub corpse_of: Option<u32>,
    /// 0x20 stat 67 (velocitypercent) of the unit, if sent.
    pub velocity_percent: Option<i32>,
    /// Base attack rate from 0x20 stat 68, when sent.
    pub attack_rate_base: Option<i32>,
    /// Base other_animrate from 0x20 stat 69, when sent.
    pub other_anim_rate_base: Option<i32>,
    /// The speed stats of the worn items and the states ([`OthersTracker::set_item_speeds`]).
    pub item_speed: ItemSpeed,
    /// The last cast the server published for the unit (0x4C / 0x4D).
    pub cast: Option<OtherCast>,
    // Whether the cast still owns the stationary pose. The last cast stays available
    // to the slow-frame latch even after a later path replaces it in the same millisecond.
    holds_cast: bool,
    // Preserve the last cast for readers of its serial, but never replay a
    // short cast from an earlier life when a slow frame first sees the unit.
    cast_this_life: bool,
}

/// The current confirmed sample for a unit resolved by its type and ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MoveTargetSample {
    pub generation: u32,
    pub point: Position,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct UnitMove {
    target: UnitRef,
    generation: u32,
}

#[derive(Clone, Copy, Debug)]
struct PendingUnitMove {
    mover: u32,
    target: UnitRef,
    motion: Motion,
    at_ms: u64,
}

/// Another player's cast (0x4C on a unit, 0x4D at a point) faces the target in the skill's mode. The packets
/// carry no position or rate: the unit casts where it is drawn (its path ends there). The queued forms 0x99 / 0x9A
/// are not drawn as casts (their client handling is UNRESOLVED).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OtherCast {
    pub skill: u32,
    /// Effective level carried by this exact player cast.
    pub level: u8,
    /// Counts the unit's casts (a new value plays the clip again).
    pub serial: u32,
    /// Lane ms of the packet.
    pub at_ms: u64,
    /// The target point in subtiles; None while a target unit's point is unknown.
    pub target: Option<[f32; 2]>,
    /// A target unit whose point [`OthersTracker::resolve_cast_targets`] still has to find (type, id).
    pub target_unit: Option<(u8, u32)>,
}

/// The speed stats of a unit beyond its 0x20 base stats: the totals of the items it wears and of
/// its state stat lists (0xAA / 0xA8): stat 96 (FRW), 67 (velocitypercent), 68 (attackrate), 93 (IAS) and 105 (FCR),
/// and the weapon speed of its arm weapons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemSpeed {
    pub frw: i32,
    pub velocity: i32,
    /// Stat 68 beyond the base (skill states: Fanaticism, Burst of Speed, Frenzy, Werewolf; Holy Freeze and
    /// Decrepify slow it).
    pub attack_rate: i32,
    /// Stat 93 `item_fasterattackrate`.
    pub faster_attack: i32,
    /// Stat 69 `other_animrate` beyond its base 100.
    pub other_anim_rate: i32,
    /// Stat 105 `item_fastercastrate`.
    pub faster_cast: i32,
    /// The weapon speed the attack rate loses (`cast_sounds::HitClasses::weapon_rate_for_class`); None
    /// without the installed weapon tables (no rates then).
    pub weapon_speed: Option<i32>,
}

/// itemstatcost.txt `attackrate`.
pub const ATTACK_RATE: u16 = 68;
/// itemstatcost.txt `other_animrate`.
pub const OTHER_ANIM_RATE: u16 = 69;
/// itemstatcost.txt `item_fasterattackrate`.
pub const FASTER_ATTACK_RATE: u16 = 93;
/// itemstatcost.txt `item_fastercastrate`.
pub const FASTER_CAST_RATE: u16 = 105;

/// The cast and attack rates of another player unit (the engine's `CastRates`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtherRates {
    /// The total faster cast rate (stat 105, negative totals as 0), before the diminishing.
    pub fcr: u32,
    /// attackrate + 120 IAS / (120 + IAS) - weapon speed, unclamped.
    pub attack_rate: i32,
    /// Stat 69 `other_animrate`, 100 when unmodified.
    pub other_anim_rate: i32,
}

impl OtherRates {
    /// The attack mode rate percent.
    pub fn attack_rate_pct(&self) -> u32 {
        self.attack_rate.clamp(15, 175).unsigned_abs()
    }
}

impl ItemSpeed {
    /// From stat totals (`(stat, value)`); no weapon speed.
    pub fn of(totals: &[(u16, i32)]) -> Self {
        let total = |id: u16| totals.iter().filter(|(s, _)| *s == id).map(|(_, v)| *v).sum::<i32>();
        Self {
            frw: total(super::locomotion::FASTER_MOVE_VELOCITY),
            velocity: total(VELOCITY_PERCENT),
            attack_rate: total(ATTACK_RATE),
            faster_attack: total(FASTER_ATTACK_RATE),
            other_anim_rate: total(OTHER_ANIM_RATE),
            faster_cast: total(FASTER_CAST_RATE),
            weapon_speed: None,
        }
    }

    /// From the worn items' totals and the states' totals (both `(stat, value)`) and the weapon speed.
    pub fn of_parts(items: &[(u16, i32)], states: &[(u16, i32)], weapon_speed: Option<i32>) -> Self {
        let all: Vec<(u16, i32)> = items.iter().chain(states).copied().collect();
        Self { weapon_speed, ..Self::of(&all) }
    }

    /// Use 0x20 stat 68 (default 100), add state and item bonuses, subtract weapon speed and
    /// add `120 * IAS / (120 + IAS)`, unclamped. Cast speed uses merged stat 105.
    /// Return `None` without weapon tables.
    pub fn rates(&self, attack_rate_base: Option<i32>) -> Option<OtherRates> {
        self.rates_with_bases(attack_rate_base, None)
    }

    fn rates_with_bases(&self, attack_rate_base: Option<i32>, other_base: Option<i32>) -> Option<OtherRates> {
        let weapon_speed = self.weapon_speed?;
        let rate = attack_rate_base.unwrap_or(100) + self.attack_rate - weapon_speed;
        Some(OtherRates {
            fcr: u32::try_from(self.faster_cast).unwrap_or(0),
            attack_rate: crate::cast_sounds::raw_rate(rate, self.faster_attack),
            other_anim_rate: other_base.unwrap_or(100).saturating_add(self.other_anim_rate),
        })
    }
}

/// The speed inputs of another player unit `id` of class `class`: its worn items' stat totals
/// (`ResistanceFeed::unit_item_totals`), its state stat totals (`ResistanceFeed::unit_state_totals`) and the
/// weapon speed of its arm weapons (`cast_sounds::unit_weapon_rate`). Independent of the realm type: every
/// input is what a 1.14d server sends about any other player.
pub fn unit_speed(resistance: &crate::resistance_feed::ResistanceFeed, items: &LiveItems, id: u32, class: u8) -> ItemSpeed {
    let weapon = crate::cast_sounds::unit_weapon_rate(items, id, class).map(|(_, speed)| speed);
    let speed = ItemSpeed::of_parts(&resistance.unit_item_totals(items, id), &resistance.unit_state_totals(id), weapon);
    if std::env::var("D2R_OTHER_RATES_TRACE").is_ok_and(|v| v.trim() == "1") {
        trace_worn(resistance, items, id);
    }
    speed
}

/// Every worn item of another player unit with its own
/// stat state and its speed stats, once per change of the listing.
fn trace_worn(resistance: &crate::resistance_feed::ResistanceFeed, items: &LiveItems, id: u32) {
    use crate::live_items::OwnStats;
    static LAST: std::sync::Mutex<BTreeMap<u32, String>> = std::sync::Mutex::new(BTreeMap::new());
    let worn: Vec<_> = items.items().filter(|i| i.holder == Holder::Unit { unit_type: 0, unit_id: id }).collect();
    let mut text = format!("states known {} totals {:?}", resistance.unit_states_known(id), resistance.unit_state_totals(id));
    for i in &worn {
        let own = i.own_stats();
        let kind = match own {
            OwnStats::Nothing => "nothing".to_owned(),
            OwnStats::NotSent => "not sent".to_owned(),
            OwnStats::Lists(s) => format!("lists {}", s.lists.len()),
            OwnStats::Unknown => format!("unknown ({:?})", match &i.tail {
                crate::live_items::InstanceTail::Unresolved(why) => why.clone(),
                crate::live_items::InstanceTail::NotDecoded => "not decoded".to_owned(),
                crate::live_items::InstanceTail::Compact => "compact".to_owned(),
                crate::live_items::InstanceTail::Decoded { tail, .. } => format!("decoded, lists {:?}", tail.stat_lists),
            }),
        };
        let speed: Vec<String> = [105u16, 96, 93, 67, 68].iter().filter_map(|&s| own.active_total(s, 0).filter(|v| *v != 0).map(|v| format!("{s}={v}"))).collect();
        text += &format!("\n  item {} {:?} {:?} {:?} rw {:?} flags {:?}: {kind} [{}]", i.id, i.code.as_ref().map(|c| c.as_str()), i.quality, i.place, i.runeword, i.flags, speed.join(" "));
    }
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.get(&id) != Some(&text) {
        eprintln!("others-rate trace: player {id} ({} items) {text}", worn.len());
        last.insert(id, text);
    }
}

impl OtherUnit {
    fn point(p: Position) -> [f32; 2] {
        [f32::from(p.x), f32::from(p.y)]
    }

    fn enter_death(&mut self, life: OtherLife) {
        self.life = life;
        self.holds_cast = false;
        self.cast_this_life = false;
        if self.class == 7 && self.cast.is_some_and(|cast| cast.skill == 382) {
            self.cast = None;
        } else if let Some(cast) = &mut self.cast {
            cast.target_unit = None;
        }
    }

    fn replace_path(&mut self, path: PredictedPath) {
        self.path = path;
        self.holds_cast = false;
    }

    /// The drawn point at `now_ms`.
    pub fn at(&self, now_ms: f64) -> [f32; 2] {
        self.path.at(now_ms)
    }

    /// The travel motion while the path runs at `now_ms`, else None (standing).
    pub fn travelling(&self, now_ms: f64) -> Option<Motion> {
        let at = self.path.at(now_ms);
        self.travel.filter(|_| self.life == OtherLife::Alive && (at[0] - self.path.to[0]).hypot(at[1] - self.path.to[1]) > 1e-3)
    }
}

/// Every other player unit (module note); changes bump [`Self::revision`].
#[derive(Debug, Default)]
pub struct OthersTracker {
    pub units: BTreeMap<u32, OtherUnit>,
    /// The local player's first id and name (the local corpse rule).
    local: Option<(u32, Vec<u8>)>,
    generations: HashMap<u32, u32>,
    // Only the event currently being dispatched can start a non-player move.
    pending_unit_move: Option<PendingUnitMove>,
    pub revision: u64,
    published: Option<((u64, u64, bool), Arc<OthersView>)>,
    /// Cached worn gear per player GUID so a Decoy keeps its owner's exact appearance
    /// even if the owner temporarily leaves view or another party member walks up to the Decoy.
    worn_cache: HashMap<u32, Vec<(String, String)>>,
    published_world: Option<((u64, u64, u64, usize, bool), Arc<OthersView>)>,
    /// The items revision, the other units' states revision and the unit revision the speeds were computed at.
    item_speeds_at: Option<(u64, u64, u64)>,
    /// Server points (0x0F origins, 0x16 entries of travelling units) within the classic tolerance of the drawn point
    /// (the drawn path went on) and beyond it (the unit was put at the server point): live duo counters.
    pub tolerance_kept: u32,
    pub tolerance_warps: u32,
    /// The local player's confirmed point (a cast on the local player faces it); set by the lane.
    pub local_point: Option<[f32; 2]>,
    /// Casts counted per unit id (the serial of [`OtherCast`]).
    cast_serials: HashMap<u32, u32>,
    /// The cast serials the window's frames sampled (shared by every published view).
    cast_latch: CastLatch,
    /// Local player's own corpses remembered across room unloads
    /// (0x0A on resurrect to town) until picked up (`0x8E assign=false`; a `0x74 assign=false` body reveal keeps it) or
    /// act change.
    pub own_corpses: BTreeMap<u32, ([f32; 2], Vec<u8>)>,
}

/// The last cast serial per unit id that a window frame published ([`OthersView::players`]). A
/// new serial is the frame's pose once even when the unit moved again before the frame (clientsorc duo 33: at
/// about 1 FPS the 0x4C Fire Bolt and 0x4D Fire Wall poses ended between two frames and no frame started them).
#[derive(Clone, Debug, Default)]
pub struct CastLatch(Arc<std::sync::Mutex<HashMap<u32, u32>>>);

impl PartialEq for CastLatch {
    /// The latch is frame state, not part of what the view shows.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// A cast older than this (lane ms) at a frame is not latched any more (HOST POLICY: a frame step of a slow window
/// is about 1.0-1.6 s; an old cast of a unit that comes into view is not replayed).
pub const CAST_LATCH_MS: f64 = 5_000.;

/// Maximum per-axis gap in subtiles before correcting a moving remote player's position.
const CLASSIC_OTHER_TOLERANCE: f32 = 15.;

fn within_classic_tolerance(drawn: [f32; 2], server: [f32; 2]) -> bool {
    (drawn[0] - server[0]).abs() <= CLASSIC_OTHER_TOLERANCE && (drawn[1] - server[1]).abs() <= CLASSIC_OTHER_TOLERANCE
}

fn trimmed(name: &[u8]) -> &[u8] {
    &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())]
}

impl OthersTracker {
    fn bump(&mut self) {
        self.revision += 1;
    }

    fn set_velocity_percent(&mut self, unit_id: u32, value: i32) {
        if let Some(u) = self.units.get_mut(&unit_id) {
            // A corpse's zero stat is not a speed.
            if u.corpse_of.is_none() && u.velocity_percent != Some(value) {
                u.velocity_percent = Some(value);
                self.bump();
            }
        }
    }

    fn set_attack_rate_base(&mut self, unit_id: u32, value: i32) {
        if let Some(u) = self.units.get_mut(&unit_id) {
            // The base attackrate (a corpse's zero stat is not a rate).
            if u.corpse_of.is_none() && u.attack_rate_base != Some(value) {
                u.attack_rate_base = Some(value);
                self.bump();
            }
        }
    }

    fn speed(unit: &OtherUnit, locomotion: Locomotion, class: Option<ClassVelocity>) -> Option<Motion> {
        let stats = SpeedStats { frw: unit.item_speed.frw, velocity_base: unit.velocity_percent, velocity_extra: unit.item_speed.velocity };
        Motion::of(locomotion, class?, stats)
    }

    /// Travel from the drawn point toward `target` in `mode`, or stand there (`mode` None: keep the travel mode).
    fn travel(unit: &mut OtherUnit, target: [f32; 2], locomotion: Option<Locomotion>, class: Option<ClassVelocity>, now: u64) {
        let from = unit.path.at(now as f64);
        let motion = locomotion.filter(|l| l.moving()).and_then(|l| Self::speed(unit, l, class));
        match motion {
            Some(m) => {
                unit.replace_path(PredictedPath { from, since_ms: now, to: target, speed: m.subtiles_per_second, ..PredictedPath::default() });
                unit.travel = Some(m);
            }
            // No velocity (no charstats row) or a standing mode: at the server point at once.
            None => {
                unit.replace_path(PredictedPath { from: target, since_ms: now, to: target, speed: 0., ..PredictedPath::default() });
                unit.travel = None;
            }
        }
    }

    fn place(unit: &mut OtherUnit, at: [f32; 2], now: u64) {
        unit.replace_path(PredictedPath { from: at, since_ms: now, to: at, speed: 0., ..PredictedPath::default() });
        unit.travel = None;
        unit.unit_move = None;
    }

    fn mode(unit: &mut OtherUnit, code: u8, now: u64) {
        match PlayerMessage::of(code) {
            PlayerMessage::Death if unit.life == OtherLife::Alive => unit.enter_death(OtherLife::Dying(now)),
            PlayerMessage::Dead => unit.enter_death(OtherLife::Dead),
            PlayerMessage::Walk | PlayerMessage::Run | PlayerMessage::Neutral if unit.corpse_of.is_none() => unit.life = OtherLife::Alive,
            _ => {}
        }
    }

    /// After `ClientWorld::apply`: `player` is the world's local id, `velocity` the charstats row of a class.
    pub fn observe(&mut self, event: &WorldEvent, player: Option<u32>, in_town: bool, velocity: &dyn Fn(u8) -> Option<ClassVelocity>, now: u64) {
        self.pending_unit_move = None;
        self.observe_event(event, player, in_town, velocity, now);
        self.refresh_unit_moves(now, true, player, &|_| None);
    }

    fn observe_event(&mut self, event: &WorldEvent, player: Option<u32>, in_town: bool, velocity: &dyn Fn(u8) -> Option<ClassVelocity>, now: u64) {
        match event {
            WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete => {
                if !self.units.is_empty() || !self.own_corpses.is_empty() || !self.worn_cache.is_empty() {
                    self.worn_cache.clear();
                    self.units.clear();
                    self.own_corpses.clear();
                    self.bump();
                }
            }
            WorldEvent::PlayerAssigned { id, name, class, position } => {
                let name = trimmed(name).to_vec();
                let local = match &self.local {
                    None if player == Some(*id) => {
                        self.local = Some((*id, name.clone()));
                        return;
                    }
                    Some((first, _)) if first == id => return,
                    Some((first, n)) if n.eq_ignore_ascii_case(&name) => Some(*first),
                    _ => None,
                };
                // A known player's name with a new id: that player's corpse (module note).
                let owner = local.or_else(|| self.units.values().find(|u| u.id != *id && u.corpse_of.is_none() && u.name.eq_ignore_ascii_case(&name)).map(|u| u.id));
                self.worn_cache.remove(id);
                let generation = {
                    let g = self.generations.entry(*id).or_insert(0);
                    *g += 1;
                    *g
                };
                let at = OtherUnit::point(*position);
                let previous = self.units.get(id).map(|u| u.velocity_percent);
                let attack_rate_base = self.units.get(id).and_then(|u| u.attack_rate_base);
                let other_anim_rate_base = self.units.get(id).and_then(|u| u.other_anim_rate_base);
                let item_speed = self.units.get(id).map(|u| u.item_speed).unwrap_or_default();
                let unit = OtherUnit {
                    id: *id,
                    generation,
                    name,
                    class: *class,
                    confirmed: *position,
                    path: PredictedPath { from: at, since_ms: now, to: at, speed: 0., ..PredictedPath::default() },
                    travel: None,
                    unit_move: None,
                    life: if owner.is_some() { OtherLife::Dead } else { OtherLife::Alive },
                    corpse_of: owner,
                    velocity_percent: previous.flatten(),
                    attack_rate_base: if owner.is_some() { None } else { attack_rate_base },
                    other_anim_rate_base: if owner.is_some() { None } else { other_anim_rate_base },
                    item_speed: if owner.is_some() { ItemSpeed::default() } else { item_speed },
                    cast: None,
                    holds_cast: false,
                    cast_this_life: false,
                };
                if local.is_some() {
                    self.own_corpses.insert(*id, (at, unit.name.clone()));
                }
                self.units.insert(*id, unit);
                self.bump();
            }
            WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) => {
                if unit.unit_type == 0 && self.units.remove(&unit.id.0).is_some() {
                    self.bump();
                }
                let mut changed = false;
                for u in self.units.values_mut() {
                    if u.unit_move.is_some_and(|b| b.target == *unit) {
                        Self::place(u, u.at(now as f64), now);
                        changed = true;
                    }
                    // A unit cast can precede its target's position. A replacement
                    // with the same ID cannot supply that missing aim.
                    if let Some(cast) = u.cast.as_mut()
                        && cast.target_unit == Some((unit.unit_type, unit.id.0))
                    {
                        cast.target_unit = None;
                        changed = true;
                    }
                }
                if changed {
                    self.bump();
                }
            }
            // 0x74 assign 0 is a body revealed after its death frame (`super::corpse_reveal_link_on`). It
            // links the body to its owner like an assign 1 and keeps the local player's corpse marker. Only 0x8E
            // assign 0 unlinks. A link never changes the owner's own life.
            WorldEvent::Motion(ServerMotion::Corpse { assign, player_message, owner, corpse })
                if (*assign || (*player_message && super::corpse_reveal_link_on())) && *owner != super::NO_CORPSE_OWNER =>
            {
                if let Some(u) = self.units.get_mut(corpse) {
                    let pos = u.path.at(now as f64);
                    if self.local.as_ref().is_some_and(|(lid, _)| lid == owner) {
                        self.own_corpses.insert(*corpse, (pos, u.name.clone()));
                    }
                    if u.corpse_of != Some(*owner) {
                        u.corpse_of = Some(*owner);
                        u.enter_death(OtherLife::Dead);
                        Self::place(u, pos, now);
                        self.bump();
                    }
                }
            }
            WorldEvent::Motion(ServerMotion::Corpse { assign: false, player_message, corpse, .. })
                if !*player_message || !super::corpse_reveal_link_on() =>
            {
                if self.own_corpses.remove(corpse).is_some() {
                    self.bump();
                }
            }
            WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::UnitStat(m)) if u16::from(m.stat) == VELOCITY_PERCENT => {
                self.set_velocity_percent(m.unit_id, m.value);
            }
            WorldEvent::WideUnitStat { unit_id, stat: VELOCITY_PERCENT, value } => self.set_velocity_percent(*unit_id, *value),
            WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::UnitStat(m)) if matches!(u16::from(m.stat), ATTACK_RATE | OTHER_ANIM_RATE) => {
                if u16::from(m.stat) == ATTACK_RATE {
                    self.set_attack_rate_base(m.unit_id, m.value);
                } else if let Some(u) = self.units.get_mut(&m.unit_id).filter(|u| u.corpse_of.is_none()) {
                    if u.other_anim_rate_base != Some(m.value) {
                        u.other_anim_rate_base = Some(m.value);
                        self.bump();
                    }
                }
            }
            WorldEvent::WideUnitStat { unit_id, stat: ATTACK_RATE, value } => self.set_attack_rate_base(*unit_id, *value),
            WorldEvent::WideUnitStat { unit_id, stat: OTHER_ANIM_RATE, value } => {
                if let Some(u) = self.units.get_mut(unit_id).filter(|u| u.corpse_of.is_none()) {
                    if u.other_anim_rate_base != Some(*value) {
                        u.other_anim_rate_base = Some(*value);
                        self.bump();
                    }
                }
            }
            WorldEvent::Movement { unit_type: 0, id, origin, target, mode } => {
                let class = self.units.get(id).map(|u| u.class);
                if let Some(u) = self.units.get_mut(id).filter(|u| u.corpse_of.is_none()) {
                    Self::mode(u, *mode, now);
                    u.unit_move = None;
                    // the classic 0x0F handler first moves the unit to its server point (module note: 15 subtiles)
                    u.confirmed = *origin;
                    let origin = OtherUnit::point(*origin);
                    if within_classic_tolerance(u.path.at(now as f64), origin) {
                        self.tolerance_kept += 1;
                    } else {
                        self.tolerance_warps += 1;
                        Self::place(u, origin, now);
                    }
                    Self::travel(u, OtherUnit::point(*target), Locomotion::of_other(*mode, in_town), class.and_then(velocity), now);
                    self.bump();
                }
            }
            WorldEvent::Cast(CastPacket::ToTarget { unit_type: 0, unit_id, flags, target_type, target_id, x, y })
                if Some(*unit_id) != player =>
            {
                let target = UnitRef { unit_type: *target_type, id: ServerUnitId(*target_id) };
                let point = self.player_move_target(target, player);
                let Some(u) = self.units.get_mut(unit_id).filter(|u| u.corpse_of.is_none()) else { return };
                let here = u.at(now as f64);
                let mut from = here;
                if *x != 0 && *y != 0 {
                    u.confirmed = Position { x: *x, y: *y };
                    let origin = OtherUnit::point(u.confirmed);
                    if within_classic_tolerance(here, origin) {
                        self.tolerance_kept += 1;
                    } else {
                        self.tolerance_warps += 1;
                        from = origin;
                    }
                }
                Self::place(u, from, now);
                let mode = match *flags {
                    0x00 => Some(Locomotion::choose(true, false, in_town, false)),
                    0x18 => Some(Locomotion::Run),
                    _ => None,
                };
                if let Some(motion) = mode.and_then(|m| Self::speed(u, m, velocity(u.class))) {
                    if let Some(sample) = point {
                        if *target_id != *unit_id {
                            Self::start_unit_move(u, target, sample, motion, now);
                        }
                    } else if (1..=5).contains(target_type) {
                        self.pending_unit_move = Some(PendingUnitMove { mover: *unit_id, target, motion, at_ms: now });
                    }
                }
                self.bump();
            }
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, x, y, .. }) => {
                let class = self.units.get(unit_id).map(|u| u.class);
                if let Some(u) = self.units.get_mut(unit_id).filter(|u| u.corpse_of.is_none()) {
                    Self::mode(u, *hit_class, now);
                    u.unit_move = None;
                    u.confirmed = Position { x: *x, y: *y };
                    let to = [f32::from(*x), f32::from(*y)];
                    // A stop / hit point: the unit travels there in its mode code (walk / run), else stands there.
                    Self::travel(u, to, Locomotion::of_other(*hit_class, in_town), class.and_then(velocity), now);
                    self.bump();
                }
            }
            WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id, life: 0, .. }) => {
                if let Some(u) = self.units.get_mut(unit_id).filter(|u| u.corpse_of.is_none() && u.life == OtherLife::Alive) {
                    u.enter_death(OtherLife::Dying(now));
                    u.unit_move = None;
                    u.travel = None;
                    self.bump();
                }
            }
            WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id, skill, level, target_type, target_id, item_effect: 0 }) => {
                d2r_render::shapeshift::note_cast_level(*unit_id, u32::from(*skill), *level);
                let target = match (*target_type, *target_id) {
                    (0, t) if self.local.as_ref().is_some_and(|(l, _)| *l == t) || player == Some(t) => self.local_point,
                    (0, t) => self.units.get(&t).map(|u| u.at(now as f64)),
                    _ => None,
                };
                let unit = target.is_none().then_some((*target_type, *target_id));
                self.cast(*unit_id, u32::from(*skill), *level, target, unit, now);
            }
            WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 0, unit_id, skill, level, x, y, item_effect: 0 }) => {
                d2r_render::shapeshift::note_cast_level(*unit_id, *skill, *level);
                self.cast(*unit_id, *skill, *level, Some([f32::from(*x), f32::from(*y)]), None, now);
            }
            WorldEvent::Position { unit_type: 0, id, position } => {
                if let Some(u) = self.units.get_mut(id) {
                    u.confirmed = *position;
                    Self::place(u, OtherUnit::point(*position), now);
                    self.bump();
                }
            }
            WorldEvent::Motion(ServerMotion::UnitUpdates(list)) => {
                let mut changed = false;
                for e in list.iter().filter(|e| e.unit_type == 0) {
                    if let Some(u) = self.units.get_mut(&e.unit_id) {
                        // The server point now. Within the classic tolerance a travelling unit keeps its drawn path;
                        // beyond it the path to the target continues from the server point (the classic warp).
                        u.confirmed = e.position;
                        let at = OtherUnit::point(e.position);
                        let (to, travel) = (u.path.to, u.travel);
                        if travel.is_some() {
                            if within_classic_tolerance(u.path.at(now as f64), at) {
                                self.tolerance_kept += 1;
                                continue;
                            }
                            self.tolerance_warps += 1;
                        }
                        match travel {
                            Some(m) if (to[0] - at[0]).hypot(to[1] - at[1]) > 1e-3 => u.replace_path(PredictedPath { from: at, since_ms: now, to, speed: m.subtiles_per_second, ..PredictedPath::default() }),
                            _ => Self::place(u, at, now),
                        }
                        changed = true;
                    }
                }
                if changed {
                    self.bump();
                }
            }
            WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player }) => {
                let cached = self.worn_cache.remove(player).is_some();
                if self.units.remove(player).is_some() || cached {
                    self.bump();
                }
            }
            _ => {}
        }
    }

    fn player_move_target(&self, target: UnitRef, local: Option<u32>) -> Option<MoveTargetSample> {
        if target.unit_type != 0 {
            return None;
        }
        let id = target.id.0;
        if local == Some(id) || self.local.as_ref().is_some_and(|(player, _)| *player == id) {
            // The local GUID is fixed for the session, and act/unload retires the mover.
            let [x, y] = self.local_point?;
            return Some(MoveTargetSample { generation: 1, point: Position { x: x as u16, y: y as u16 } });
        }
        self.units.get(&id).map(|u| MoveTargetSample { generation: u.generation, point: u.confirmed })
    }

    fn start_unit_move(unit: &mut OtherUnit, target: UnitRef, sample: MoveTargetSample, motion: Motion, now: u64) {
        unit.life = OtherLife::Alive;
        unit.unit_move = Some(UnitMove { target, generation: sample.generation });
        Self::aim_unit_move(unit, sample.point, motion, now);
    }

    fn aim_unit_move(unit: &mut OtherUnit, target: Position, motion: Motion, now: u64) {
        unit.replace_path(PredictedPath {
            from: unit.at(now as f64), to: OtherUnit::point(target), since_ms: now,
            speed: motion.subtiles_per_second, ..PredictedPath::default()
        });
        unit.travel = Some(motion);
    }

    /// The world owner calls this after observe on the same event, using the
    /// authoritative registries for non-player units. A missing target fails
    /// that event, and later admission of the GUID does not start the old move.
    pub fn resolve_unit_move_targets(&mut self, now: u64, lookup: &dyn Fn(UnitRef) -> Option<MoveTargetSample>) {
        if let Some(p) = self.pending_unit_move.take().filter(|p| p.at_ms == now) {
            if let Some(sample) = lookup(p.target).filter(|sample| sample.generation != 0) {
                if let Some(u) = self.units.get_mut(&p.mover) {
                    Self::start_unit_move(u, p.target, sample, p.motion, now);
                    self.bump();
                }
            }
        }
        self.refresh_unit_moves(now, false, None, lookup);
    }

    fn refresh_unit_moves(&mut self, now: u64, players: bool, local: Option<u32>, lookup: &dyn Fn(UnitRef) -> Option<MoveTargetSample>) {
        let changes: Vec<_> = self.units.values().filter_map(|u| {
            let b = u.unit_move.filter(|b| (b.target.unit_type == 0) == players)?;
            let sample = if players { self.player_move_target(b.target, local) } else { lookup(b.target) };
            let point = sample.filter(|s| s.generation == b.generation).map(|s| s.point);
            point.is_none_or(|p| OtherUnit::point(p) != u.path.to).then_some((u.id, point, u.travel?))
        }).collect();
        for (id, point, motion) in changes {
            let u = self.units.get_mut(&id).expect("sampled mover");
            if let Some(point) = point {
                Self::aim_unit_move(u, point, motion, now);
            } else {
                Self::place(u, u.at(now as f64), now);
            }
            self.bump();
        }
    }

    /// A cast of unit `id` (module note of [`OtherCast`]): the unit stops at its drawn point and casts.
    fn cast(&mut self, id: u32, skill: u32, level: u8, target: Option<[f32; 2]>, target_unit: Option<(u8, u32)>, now: u64) {
        let Some(u) = self.units.get_mut(&id).filter(|u| u.corpse_of.is_none() && u.life == OtherLife::Alive) else { return };
        let serial = {
            let s = self.cast_serials.entry(id).or_insert(0);
            *s += 1;
            *s
        };
        Self::place(u, u.path.at(now as f64), now);
        u.holds_cast = true;
        u.cast_this_life = true;
        u.cast = Some(OtherCast { skill, level, serial, at_ms: now, target, target_unit });
        self.bump();
    }

    /// Fills the target point of casts on a unit the tracker does not hold (a monster): `point(type, id)` is the
    /// world's point of that unit in subtiles. Call after each event.
    pub fn resolve_cast_targets(&mut self, point: &dyn Fn(u8, u32) -> Option<[f32; 2]>) {
        let mut changed = false;
        for u in self.units.values_mut() {
            if let Some(c) = u.cast.as_mut().filter(|c| c.target.is_none()) {
                if let Some((t, id)) = c.target_unit {
                    if let Some(p) = point(t, id) {
                        c.target = Some(p);
                        c.target_unit = None;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.bump();
        }
    }

    /// The speed stats of every living unit (`speeds(unit id, class)`: its item and state stat totals and weapon
    /// speed, [`unit_speed`]), when the items (`revisions.0`), the other units' states (`revisions.1`) or the
    /// units changed since the last call. A travelling unit whose speed changed continues from its drawn point at the
    /// new speed (`velocity` the charstats row of a class).
    pub fn set_item_speeds(&mut self, revisions: (u64, u64), speeds: &dyn Fn(u32, u8) -> ItemSpeed, velocity: &dyn Fn(u8) -> Option<ClassVelocity>, now: u64) {
        if self.item_speeds_at == Some((revisions.0, revisions.1, self.revision)) {
            return;
        }
        let mut changed = false;
        for u in self.units.values_mut().filter(|u| u.corpse_of.is_none()) {
            let speed = speeds(u.id, u.class);
            if speed == u.item_speed {
                continue;
            }
            u.item_speed = speed;
            changed = true;
            // One line per change of another player's derived speed inputs (live evidence).
            let rates = speed.rates_with_bases(u.attack_rate_base, u.other_anim_rate_base);
            eprintln!(
                "others-rate: player {} class {} FCR {} IAS {} attackrate {:+} (base {:?}) weapon speed {:?} FRW {} velocity {:+} (base {:?}) -> {}",
                u.id, u.class, speed.faster_cast, speed.faster_attack, speed.attack_rate, u.attack_rate_base, speed.weapon_speed,
                speed.frw, speed.velocity, u.velocity_percent,
                rates.map_or_else(|| "rates unknown".to_owned(), |r| format!("cast FCR {} attack rate {}%", r.fcr, r.attack_rate_pct())),
            );
            if let Some(m) = u.travel.filter(|_| u.travelling(now as f64).is_some()) {
                let to = u.path.to;
                Self::travel(u, to, Some(m.locomotion), velocity(u.class), now);
            }
        }
        if changed {
            self.bump();
        }
        self.item_speeds_at = Some((revisions.0, revisions.1, self.revision));
    }

    /// The published view (one Arc per tracker and item revision).
    pub fn publish(&mut self, items: &LiveItems, in_town: bool) -> Arc<OthersView> {
        let key = (self.revision, items.revision(), in_town);
        if let Some((k, v)) = &self.published {
            if *k == key {
                return v.clone();
            }
        }
        let units = self.units.values().map(|u| (u.clone(), worn_of(items, u.id))).collect();
        let own_corpses = self.own_corpses.iter().map(|(&id, (p, n))| (id, *p, n.clone())).collect();
        let v = Arc::new(OthersView { units, decoys: Vec::new(), in_town, latch: self.cast_latch.clone(), own_corpses });
        self.published = Some((key, v.clone()));
        v
    }

    /// Publish other players PLUS live `dopplezon` decoys wearing their owner's
    /// equipped gear (resolved via `AssignBits::stored_owner`, falling back to `0x7A` pet owner).
    pub fn publish_with_world(&mut self, world: &crate::world::ClientWorld, in_town: bool) -> Arc<OthersView> {
        let items = &world.items;
        let key = (self.revision, items.revision(), world.monsters.revision(), world.pets.entries().len(), in_town);
        if let Some((k, v)) = &self.published_world {
            if *k == key {
                return v.clone();
            }
        }
        if let Some(local_id) = world.player_id {
            self.worn_cache.insert(local_id, worn_of(items, local_id));
        }
        let mut units = Vec::with_capacity(self.units.len());
        for u in self.units.values() {
            let worn = worn_of(items, u.id);
            // The fallback belongs only to a temporarily absent owner.
            if worn.is_empty() {
                self.worn_cache.remove(&u.id);
            } else {
                self.worn_cache.insert(u.id, worn.clone());
            }
            units.push((u.clone(), worn));
        }
        let decoys = collect_decoys(world, &self.units, &self.worn_cache);
        let own_corpses = self.own_corpses.iter().map(|(&id, (p, n))| (id, *p, n.clone())).collect();
        let v = Arc::new(OthersView { units, decoys, in_town, latch: self.cast_latch.clone(), own_corpses });
        self.published_world = Some((key, v.clone()));
        v
    }
}

/// A live player-clone summon monster
/// (`dopplezon` 356, `shadowwarrior` 417, `shadowmaster` 418) rendered through `Others` wearing its owner's gear.
#[derive(Clone, Debug, PartialEq)]
pub struct DecoyView {
    pub monster_id: u32,
    pub spawn: u32,
    pub class: u8,
    pub mode: u8,
    pub position: Position,
    pub owner_id: Option<u32>,
    pub worn: Vec<(String, String)>,
}

fn stored_owner_matches(player_id: u32, stored_owner: u32) -> bool {
    (player_id & 0x7FFF_FFFF) == (stored_owner & 0x7FFF_FFFF)
}

fn collect_decoys(
    world: &crate::world::ClientWorld,
    others: &BTreeMap<u32, OtherUnit>,
    worn_cache: &HashMap<u32, Vec<(String, String)>>,
) -> Vec<DecoyView> {
    let mut out = Vec::new();
    for u in world.monsters.rows() {
        let clone_class = if u.class.class.0 == 356 || u.class.id.as_deref() == Some("dopplezon") {
            Some(0u8) // Amazon
        } else if matches!(u.class.class.0, 417 | 418)
            || matches!(u.class.id.as_deref(), Some("shadowwarrior" | "shadowmaster"))
        {
            Some(6u8) // Assassin
        } else {
            None
        };
        let Some(class) = clone_class else { continue };
        if !u.alive() {
            continue;
        }
        let owner_id = u.stored_owner.and_then(|stored| {
            world.player_id.filter(|&pid| stored_owner_matches(pid, stored))
                .or_else(|| others.keys().copied().find(|&pid| stored_owner_matches(pid, stored)))
                .or_else(|| worn_cache.keys().copied().find(|&pid| stored_owner_matches(pid, stored)))
                .or_else(|| world.party.members().into_iter().map(|m| m.player).find(|&pid| stored_owner_matches(pid, stored)))
        }).or_else(|| {
            world.pets.entries().iter().find(|e| e.pet == u.id.0).map(|e| e.owner)
        });
        let worn = owner_id.map(|owner| {
            let live = worn_of(&world.items, owner);
            if !live.is_empty() || world.player_id == Some(owner) {
                live
            } else {
                worn_cache.get(&owner).cloned().unwrap_or_default()
            }
        }).unwrap_or_default();
        out.push(DecoyView {
            monster_id: u.id.0,
            spawn: u.spawn,
            class,
            mode: u.mode,
            position: u.position,
            owner_id,
            worn,
        });
    }
    out
}

/// The unit's equipped items with their wire body locations. Callers select the relevant slots
/// (including whether to consider the alternate weapon set).
/// Broken (`0`-durability) equipped items are suppressed from the 3D hero model
/// when `D2R_BROKEN_EQUIP` is enabled (matching retail D2R where broken armor/weapons do not render on the body).
pub fn worn_items(items: &LiveItems, id: u32) -> impl Iterator<Item = (u8, &crate::live_items::LiveItem)> {
    use d2_items::items::{ItemAction, ItemFlags};
    let holder = Holder::Unit { unit_type: 0, unit_id: id };
    let local_own = items.player_id() == Some(id);
    let hide_broken = crate::live_items::broken_equip_on();
    items
        .items()
        .filter(move |i| {
            (i.holder == holder || (local_own && i.holder == Holder::Own))
                && !matches!(i.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
                && !i.flags.is_some_and(|f| f.0 & (ItemFlags::DELETED | ItemFlags::NO_EQUIP) != 0)
                && !(hide_broken && items.is_item_broken(i))
        })
        .filter_map(|i| match i.place {
            Place::Equipped(b) => Some((b, i)),
            _ => None,
        })
}

/// The worn items of unit `id` (items.txt code, gfx body location), body location order.
pub fn worn_of(items: &LiveItems, id: u32) -> Vec<(String, String)> {
    let mut worn: Vec<(u8, String)> = worn_items(items, id)
        .filter(|(b, _)| WORN.iter().any(|(w, _)| w == b))
        .filter_map(|(b, i)| Some((b, i.code.as_ref()?.as_str().to_string())))
        .collect();
    worn.sort();
    worn.into_iter().filter_map(|(b, code)| WORN.iter().find(|(w, _)| *w == b).map(|(_, l)| (code, l.to_string()))).collect()
}

/// What the window draws of the other players (presentation only; evaluated per frame on the session clock).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OthersView {
    pub units: Vec<(OtherUnit, Vec<(String, String)>)>,
    /// Live `dopplezon` monsters drawn through `Others` with owner gear.
    pub decoys: Vec<DecoyView>,
    /// The local town state (the standing mode of other players, HYPOTHESIS).
    pub in_town: bool,
    /// The tracker's cast latch ([`CastLatch`]).
    pub latch: CastLatch,
    /// Persisted own corpses `(corpse_id, subtile, name)`.
    pub own_corpses: Vec<(u32, [f32; 2], Vec<u8>)>,
}

/// The pose of one unit at `now_ms`: the travel motion, the death clip, dead, or standing (`standing` mode).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OtherPose {
    Travel(Motion),
    Standing,
    /// The last cast, while no later move or placement came (the unit stands while and after it plays).
    Cast(OtherCast),
    Death,
    Dead,
}

/// The death clip plays this long before the unit holds dead (HOST POLICY: the clip's own end is the engine's; a
/// unit the server reports dead switches at once).
pub const DEATH_HOLD_MS: u64 = 4_000;

impl OthersView {
    /// Each unit's (id, generation, class, point in subtiles, pose, worn, corpse_of) at `now_ms`.
    pub fn at(&self, now_ms: f64) -> Vec<(u32, u32, u8, [f32; 2], OtherPose, &[(String, String)], Option<u32>)> {
        self.units
            .iter()
            .map(|(u, worn)| {
                let pose = match u.life {
                    OtherLife::Dead => OtherPose::Dead,
                    OtherLife::Dying(t) if now_ms - t as f64 >= DEATH_HOLD_MS as f64 => OtherPose::Dead,
                    OtherLife::Dying(_) => OtherPose::Death,
                    OtherLife::Alive => match (u.travelling(now_ms), u.cast) {
                        (Some(m), _) => OtherPose::Travel(m),
                        (None, Some(c)) if u.holds_cast => OtherPose::Cast(c),
                        (None, _) => OtherPose::Standing,
                    },
                };
                (u.id, u.generation, u.class, u.at(now_ms), pose, worn.as_slice(), u.corpse_of)
            })
            .collect()
    }

    /// The world frame's players at `now` (`session_start` = the lane clock's zero; act HD ground).
    #[cfg(feature = "world")]
    pub fn players(&self, session_start: std::time::Instant, now: std::time::Instant) -> Vec<d2r_render::world_frame::OtherPlayer> {
        use d2r_render::locomotion::{HeroMotion, Locomotion as L};
        use d2r_render::world_frame::{CastRates, OtherPlayer, OtherPlayerPose};
        let engine = |l: Locomotion| match l {
            Locomotion::Neutral => L::Neutral,
            Locomotion::TownNeutral => L::TownNeutral,
            Locomotion::Walk => L::Walk,
            Locomotion::TownWalk => L::TownWalk,
            Locomotion::Run => L::Run,
        };
        let now_ms = now.saturating_duration_since(session_start).as_secs_f64() * 1000.;
        let standing = Locomotion::choose(false, false, self.in_town, false);
        let mut sampled = self.latch.0.lock().unwrap_or_else(|p| p.into_inner());
        self.at(now_ms)
            .into_iter()
            .zip(&self.units)
            .map(|((id, generation, class, at, pose, worn, corpse_of), (u, _))| {
                // clientmove cast latch: a new cast serial is this frame's pose even if the unit moved on since
                let pose = match (pose, u.cast.filter(|_| u.cast_this_life)) {
                    (OtherPose::Travel(_) | OtherPose::Standing, Some(c)) if sampled.get(&id) != Some(&c.serial) && now_ms - (c.at_ms as f64) <= CAST_LATCH_MS => OtherPose::Cast(c),
                    (pose, _) => pose,
                };
                if let OtherPose::Cast(c) = pose {
                    sampled.insert(id, c.serial);
                }
                // The unit's derived cast and attack rates time its cast clip.
                let rates = u.item_speed.rates_with_bases(u.attack_rate_base, u.other_anim_rate_base).map(|r| CastRates {
                    fcr: r.fcr,
                    attack: d2r_render::attack::AttackRates { attack: r.attack_rate, other_anim: r.other_anim_rate },
                });
                (id, generation, class, at, pose, worn, corpse_of, rates)
            })
            .map(|(id, generation, class, at, pose, worn, corpse_of, rates)| OtherPlayer {
                id,
                generation,
                class,
                ground_hd: crate::world_feed::ground_hd(at),
                pose: match pose {
                    OtherPose::Travel(m) => OtherPlayerPose::Loco(HeroMotion { mode: engine(m.locomotion), rate: m.rate }),
                    OtherPose::Standing => OtherPlayerPose::Loco(HeroMotion { mode: engine(standing), rate: 1. }),
                    OtherPose::Cast(c) => OtherPlayerPose::Cast {
                        skill: c.skill,
                        serial: c.serial,
                        level: (c.level != 0).then_some(c.level),
                        target_hd: c.target.map(crate::world_feed::ground_hd),
                        stand: HeroMotion { mode: engine(standing), rate: 1. },
                        rates,
                    },
                    OtherPose::Death => OtherPlayerPose::Death,
                    OtherPose::Dead => OtherPlayerPose::Dead,
                },
                worn: worn.to_vec(),
                corpse_of,
            })
            .chain(self.decoys.iter().map(|d| {
                let loco = if d.class == 0 {
                    // Retail Decoy stands motionless in Neutral stance and never attacks or casts.
                    L::Neutral
                } else {
                    match d.mode {
                        d2_gs::monsters::mode::WALK => L::Walk,
                        d2_gs::monsters::mode::RUN => L::Run,
                        _ => L::Neutral,
                    }
                };
                OtherPlayer {
                    id: d2r_render::world_frame::unit_overlay::DECOY_OTHER_ID_BIT | d.monster_id,
                    generation: d.spawn,
                    class: d.class,
                    ground_hd: crate::world_feed::ground_hd([f32::from(d.position.x), f32::from(d.position.y)]),
                    pose: OtherPlayerPose::Loco(HeroMotion { mode: loco, rate: 1. }),
                    worn: d.worn.clone(),
                    corpse_of: None,
                }
            }))
            .collect()
    }
}

#[cfg(test)]
#[path = "others_tests.rs"]
mod tests;
