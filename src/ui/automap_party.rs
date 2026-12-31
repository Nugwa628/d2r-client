//! Presentation input for already confirmed party automap points.

use super::am::{PARTY_FRAME_COUNT, PartyIcon};
use crate::party_feed::PartyView;
use crate::play::movement::others::{OtherLife, OthersView};
use crate::wire::automap_party::ConfirmedView;
use crate::world_feed::WorldIdentity;
use std::collections::BTreeMap;

/// Draw other players (party green, hostile red, neutral white) and the local player's own
/// corpse (yellow) on the automap using the verified installed `data/hd/global/ui/automap/units.sprite` frames
/// (`D2R_AUTOMAP_OTHERS=0` restores the previous withheld state).
pub fn automap_others_on() -> bool {
    std::env::var("D2R_AUTOMAP_OTHERS").map_or(true, |v| v.trim() != "0")
}

/// Verified `data/hd/global/ui/automap/units.sprite` frame indices (68x36 crosses):
/// 0 = local blue (drawn by `automap_draw`), 1 = party green, 2 = own corpse purple/magenta (RGB 253,1,253),
/// 5 = hostile red, 6 = neutral white, 7 = yellow.
pub const FRAME_PARTY: u8 = 1;
pub const FRAME_CORPSE: u8 = 2;
pub const FRAME_HOSTILE: u8 = 5;
pub const FRAME_NEUTRAL: u8 = 6;

/// A point publication's world, loaded plan, explicit level and roster revision.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub world: WorldIdentity,
    /// Borrow the active list returned by `generated::plan_levels` at publication.
    /// An equal list from another world open has a different identity.
    pub plan: &'a [(String, [i64; 4])],
    pub level: u16,
    pub local_player: u32,
    pub roster_revision: u64,
}

impl Scope<'_> {
    fn matches(self, other: Self) -> bool {
        !self.plan.is_empty()
            && std::ptr::eq(self.plan, other.plan)
            && self.world == other.world
            && self.level != 0
            && self.level == other.level
            && self.local_player == other.local_player
            && self.roster_revision == other.roster_revision
    }
}

pub struct ConfirmedPoint {
    /// Explicit paired level from the point's owner.
    pub level: u16,
    /// Act subtiles. The owner has already retired old player incarnations and points.
    pub act_subtiles: [u32; 2],
    /// An installed `units.sprite` frame qualified for this marker by the caller.
    pub hd_frame: Option<u8>,
}

/// A frame-local contribution. The point map is keyed by typed roster player GUID.
pub struct Frame<'a> {
    pub scope: Scope<'a>,
    /// Current Show Party Members setting, supplied by the presentation owner.
    pub show: bool,
    pub points: &'a BTreeMap<u32, ConfirmedPoint>,
    /// Players handled by the actor path on this frame, including deliberately hidden markers.
    pub primary_players: &'a [u32],
}

/// The retained retail profile encodes Show Party Members as `AutoMap Party: 1` (default on when absent).
pub(super) fn show_from_profile(data: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) else {
        return automap_others_on();
    };
    match v.get("AutoMap Party").and_then(serde_json::Value::as_u64) {
        Some(n) => n == 1,
        None => automap_others_on(),
    }
}

/// A point publication can contribute only to the roster and world it was built for.
pub(super) fn bind_view<'a>(
    view: &ConfirmedView,
    world: WorldIdentity,
    level: u16,
    roster: &PartyView,
    plan: &'a [(String, [i64; 4])],
) -> Option<(Scope<'a>, BTreeMap<u32, ConfirmedPoint>)> {
    if plan.is_empty() || view.world != world || level == 0 || view.level != level
        || view.local != roster.local || view.roster_revision != roster.revision
        || Some(view.party) != roster.local_party
    {
        return None;
    }
    let scope = Scope { world, plan, level, local_player: roster.local, roster_revision: roster.revision };
    let frame = automap_others_on().then_some(FRAME_PARTY);
    let points = view.points.iter().map(|(&player, &(level, act_subtiles))| {
        (player, ConfirmedPoint { level, act_subtiles, hd_frame: frame })
    }).collect();
    Some((scope, points))
}

// Pickup (0x8E) retires the marker before room removal (0x0A) retires the actor.
// The current act's marker list also survives ordinary room unloads.
fn active_own_corpse(others: &OthersView, local: Option<u32>, owner: u32, id: u32) -> bool {
    local == Some(owner) && others.own_corpses.iter().any(|(corpse, _, _)| *corpse == id)
}

/// Automap icons for live in-view other players and the local player's own corpse from
/// `OthersView`. Returns `(icons, primary_player_ids)` so out-of-view `party_automap` does not draw a duplicate cross.
#[cfg(test)]
pub(super) fn live_other_icons(
    others: &OthersView,
    now_ms: f64,
    local_player: Option<u32>,
    roster: Option<&PartyView>,
    project_to_plan: impl Fn([f32; 2]) -> [f32; 2],
) -> (Vec<PartyIcon>, Vec<u32>) {
    live_other_icons_with_show(others, now_ms, local_player, roster, true, project_to_plan)
}

/// [`live_other_icons`] respecting the `Show Party Members` (`AutoMap Party`) setting for allied
/// party crosses while keeping hostile and own-corpse crosses visible.
pub(super) fn live_other_icons_with_show(
    others: &OthersView,
    now_ms: f64,
    local_player: Option<u32>,
    roster: Option<&PartyView>,
    show_party: bool,
    project_to_plan: impl Fn([f32; 2]) -> [f32; 2],
) -> (Vec<PartyIcon>, Vec<u32>) {
    if !automap_others_on() {
        return (Vec::new(), Vec::new());
    }
    let local = local_player.or_else(|| roster.map(|r| r.local));
    let local_party = roster.and_then(|r| r.local_party);
    let mut icons = Vec::new();
    let mut primary = Vec::new();
    let mut seen_corpses = Vec::new();
    for (unit, _) in &others.units {
        let frame = if let Some(owner) = unit.corpse_of {
            if active_own_corpse(others, local, owner, unit.id) {
                seen_corpses.push(unit.id);
                FRAME_CORPSE
            } else {
                continue;
            }
        } else if unit.life == OtherLife::Dead {
            // A dead player still in view has no live cross or name. Do not
            // restore either from the last off-screen roster position.
            primary.push(unit.id);
            continue;
        } else {
            let member = roster.and_then(|r| r.members.iter().find(|m| m.player == unit.id));
            let hostile = member.is_some_and(|m| m.hostile() == Some(true) || m.hostile_to_you() == Some(true));
            let allied = !hostile && local_party.is_some() && member.is_some_and(|m| m.party == local_party);
            if hostile {
                FRAME_HOSTILE
            } else if allied {
                if !show_party {
                    primary.push(unit.id);
                    continue;
                }
                FRAME_PARTY
            } else {
                FRAME_NEUTRAL
            }
        };
        let plan_hd = project_to_plan(unit.at(now_ms));
        if plan_hd.iter().all(|v| v.is_finite()) {
            icons.push(PartyIcon { plan_hd, frame });
            if unit.corpse_of.is_none() {
                primary.push(unit.id);
            }
        }
    }
    for (cid, pos, _) in &others.own_corpses {
        if seen_corpses.contains(cid) {
            continue;
        }
        let plan_hd = project_to_plan(*pos);
        if plan_hd.iter().all(|v| v.is_finite()) {
            icons.push(PartyIcon { plan_hd, frame: FRAME_CORPSE });
        }
    }
    (icons, primary)
}

/// Player label kind for in-view and party automap markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlayerLabelKind {
    Party,
    Hostile,
}

/// Return `(plan_hd, name, kind)` for in-view living party members (when `show_party`) and
/// hostile players so the automap displays their name above their cross.
pub(super) fn other_player_plan_labels(
    others: &OthersView,
    now_ms: f64,
    roster: Option<&PartyView>,
    show_party: bool,
    project_to_plan: impl Fn([f32; 2]) -> [f32; 2],
) -> Vec<([f32; 2], String, PlayerLabelKind)> {
    if !automap_others_on() {
        return Vec::new();
    }
    let local_party = roster.and_then(|r| r.local_party);
    let mut out = Vec::new();
    for (unit, _) in &others.units {
        if unit.corpse_of.is_some() || unit.life == OtherLife::Dead {
            continue;
        }
        let member = roster.and_then(|r| r.members.iter().find(|m| m.player == unit.id));
        let hostile = member.is_some_and(|m| m.hostile() == Some(true) || m.hostile_to_you() == Some(true));
        let allied = !hostile && local_party.is_some() && member.is_some_and(|m| m.party == local_party);
        let kind = if hostile {
            PlayerLabelKind::Hostile
        } else if allied && show_party {
            PlayerLabelKind::Party
        } else {
            continue;
        };
        let plan_hd = project_to_plan(unit.at(now_ms));
        if !plan_hd.iter().all(|v| v.is_finite()) {
            continue;
        }
        let raw_name = String::from_utf8_lossy(unit.name.split(|&b| b == 0).next().unwrap_or_default());
        let name = if !raw_name.trim().is_empty() {
            raw_name.trim().to_owned()
        } else if let Some(m) = member.filter(|m| !m.name.trim().is_empty()) {
            m.name.trim().to_owned()
        } else {
            continue;
        };
        out.push((plan_hd, name, kind));
    }
    out
}

/// Return `(plan_hd, player_name)` for EACH own corpse in view
/// or persisted in the current act, so the overlay draws the red player name centered directly above every
/// purple/magenta own-corpse cross.
pub(super) fn own_corpse_plan_labels(
    others: &OthersView,
    now_ms: f64,
    local_player: Option<u32>,
    roster: Option<&PartyView>,
    fallback_name: &str,
    project_to_plan: impl Fn([f32; 2]) -> [f32; 2],
) -> Vec<([f32; 2], String)> {
    if !automap_others_on() {
        return Vec::new();
    }
    let local = local_player.or_else(|| roster.map(|r| r.local));
    let mut labels = Vec::new();
    let mut seen_corpses = Vec::new();
    for (unit, _) in &others.units {
        let Some(owner) = unit.corpse_of else { continue };
        if !active_own_corpse(others, local, owner, unit.id) {
            continue;
        }
        seen_corpses.push(unit.id);
        let plan_hd = project_to_plan(unit.at(now_ms));
        if !plan_hd.iter().all(|v| v.is_finite()) {
            continue;
        }
        let unit_name = String::from_utf8_lossy(unit.name.split(|&b| b == 0).next().unwrap_or_default());
        let name = if !unit_name.trim().is_empty() {
            unit_name.trim().to_owned()
        } else {
            fallback_name.to_owned()
        };
        if !name.is_empty() {
            labels.push((plan_hd, name));
        }
    }
    for (cid, pos, raw_name) in &others.own_corpses {
        if seen_corpses.contains(cid) {
            continue;
        }
        let plan_hd = project_to_plan(*pos);
        if !plan_hd.iter().all(|v| v.is_finite()) {
            continue;
        }
        let unit_name = String::from_utf8_lossy(raw_name.split(|&b| b == 0).next().unwrap_or_default());
        let name = if !unit_name.trim().is_empty() {
            unit_name.trim().to_owned()
        } else {
            fallback_name.to_owned()
        };
        if !name.is_empty() {
            labels.push((plan_hd, name));
        }
    }
    labels
}

/// Project a roster point once for both the cross and its name. The active map must
/// confirm the point's own room and any shared layer across a level boundary.
pub(super) fn project(
    active: Scope<'_>,
    frame: &Frame<'_>,
    roster: &PartyView,
    project_to_plan: impl Fn([f32; 2]) -> [f32; 2],
    room_contains: impl Fn(u16, [f32; 2]) -> bool,
) -> (Vec<PartyIcon>, Vec<([f32; 2], String)>) {
    if !frame.show
        || !active.matches(frame.scope)
        || roster.local != active.local_player
        || roster.revision != active.roster_revision
    {
        return (Vec::new(), Vec::new());
    }
    let Some(party) = roster.local_party else { return (Vec::new(), Vec::new()) };
    let mut icons = Vec::new();
    let mut labels = Vec::new();
    for (&player, point) in frame.points {
        let Some(index) = point.hd_frame.filter(|&index| index < PARTY_FRAME_COUNT) else { continue };
        if point.level == 0 || player == active.local_player || frame.primary_players.contains(&player) {
            continue;
        }
        let Some(member) = roster.members.iter().find(|m| m.player == player && m.party == Some(party)) else { continue };
        // A hostile relation can arrive before the party ID changes. A fallback
        // point must not restore a friendly marker or name that live actors reject.
        if member.hostile() == Some(true) || member.hostile_to_you() == Some(true)
            || member.area.is_some_and(|id| id != point.level)
        {
            continue;
        }
        let plan_hd = project_to_plan(point.act_subtiles.map(|n| n as f32));
        if !plan_hd.iter().all(|v| v.is_finite()) || !room_contains(point.level, plan_hd) {
            continue;
        }
        icons.push(PartyIcon { plan_hd, frame: index });
        let name = member.name.trim();
        if !name.is_empty() {
            labels.push((plan_hd, name.to_owned()));
        }
    }
    (icons, labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::party_feed::PartyMemberView;
    use crate::play::movement::others::OthersTracker;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::movement::ServerMotion;
    use d2_gs::party_roster::relation;

    #[test]
    fn party_fallback_preserves_remote_area_and_rejects_stale_or_primary_points() {
        let world = WorldIdentity { act: 0, area: 1, seed: 7 };
        let mut roster = PartyView {
            local: 1, local_party: Some(3), revision: 5, hardcore: None,
            members: vec![PartyMemberView {
                player: 2, class: 3, name: "Ally".into(), level: 99, party: Some(3), state: None,
                flags: None, flags_to_you: None, area: Some(27),
            }],
        };
        let plan = [("left".into(), [0, 0, 8, 8]), ("right".into(), [8, 0, 8, 8])];
        let reopened = plan.clone();
        let rooms = [(26, 800, 1000), (27, 808, 1000)];
        let level = crate::casts::hero_level_of(&rooms, Some((4039, 5010)), None).unwrap();
        assert_eq!(level, 26);
        assert_eq!(crate::casts::hero_level_of(&rooms, None, None), None);
        let view = ConfirmedView {
            world, level, local: 1, party: 3, roster_revision: 5,
            points: BTreeMap::from([(2, (27, [4040, 5010]))]),
        };
        assert!(bind_view(&view, world, 27, &roster, &plan).is_none());
        assert!(bind_view(&view, world, level, &roster, &[]).is_none());
        let (scope, points) = bind_view(&view, world, level, &roster, &plan).unwrap();
        assert_eq!(points[&2].level, 27);
        let frame = Frame { scope, show: true, points: &points, primary_players: &[] };
        let to_plan = |p| super::super::plan_ground_hd(crate::world_feed::ground_hd(p), [800, 1000]);
        let visible = |id, hd| id == 27 && hd == [80., 20.];
        let (icons, labels) = project(scope, &frame, &roster, to_plan, visible);
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].frame, FRAME_PARTY);
        assert_eq!(labels, [(icons[0].plan_hd, "Ally".to_string())]);
        let empty = |active, f: &Frame<'_>, roster: &PartyView| {
            let (icons, labels) = project(active, f, roster, to_plan, visible);
            assert!(icons.is_empty() && labels.is_empty());
        };
        empty(Scope { plan: &reopened, ..scope }, &frame, &roster);
        empty(Scope { level: 27, ..scope }, &frame, &roster);
        empty(Scope { world: WorldIdentity { seed: 8, ..world }, ..scope }, &frame, &roster);
        empty(scope, &Frame { show: false, ..frame }, &roster);
        empty(scope, &Frame { primary_players: &[2], ..frame }, &roster);
        // A live player can leave view between two confirmed roster updates.
        // The current point may return immediately, but never survive a revision.
        assert_eq!(project(scope, &frame, &roster, to_plan, visible).1, labels);
        roster.revision += 1;
        empty(scope, &frame, &roster);
        roster.revision -= 1;
        roster.members[0].area = Some(28);
        empty(scope, &frame, &roster);
        roster.members.clear();
        empty(scope, &frame, &roster);
    }

    #[test]
    fn live_other_icons_classify_party_hostile_neutral_and_own_corpse() {
        let mut t = OthersTracker::default();
        let at = |x, y| Position { x, y };
        t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"Local".to_vec(), class: 1, position: at(100, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Ally".to_vec(), class: 3, position: at(110, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 3, name: b"Foe".to_vec(), class: 4, position: at(120, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 4, name: b"Neutral".to_vec(), class: 0, position: at(130, 100) }, Some(1), true, &|_| None, 0);
        // Local corpses (ids 5 & 7 — multiple corpses supported!) + peer corpse (id 6)
        t.observe(&WorldEvent::PlayerAssigned { id: 5, name: b"Local".to_vec(), class: 1, position: at(105, 105) }, Some(1), true, &|_| None, 10);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 1, corpse: 5 }), Some(1), true, &|_| None, 10);
        t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"Local".to_vec(), class: 1, position: at(108, 109) }, Some(1), true, &|_| None, 12);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 1, corpse: 7 }), Some(1), true, &|_| None, 12);
        t.observe(&WorldEvent::PlayerAssigned { id: 6, name: b"Ally".to_vec(), class: 3, position: at(115, 105) }, Some(1), true, &|_| None, 10);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 2, corpse: 6 }), Some(1), true, &|_| None, 10);

        let view = t.publish(&crate::live_items::LiveItems::new(None), true);
        let roster = PartyView {
            revision: 1,
            local: 1,
            local_party: Some(1),
            members: vec![
                PartyMemberView { player: 2, class: 3, name: "Ally".into(), level: 99, party: Some(1), state: None, flags: Some(0), flags_to_you: Some(0), area: None },
                PartyMemberView { player: 3, class: 4, name: "Foe".into(), level: 99, party: None, state: None, flags: Some(relation::HOSTILE), flags_to_you: Some(0), area: None },
                PartyMemberView { player: 4, class: 0, name: "Neutral".into(), level: 99, party: None, state: None, flags: Some(0), flags_to_you: Some(0), area: None },
            ],
            hardcore: Some(false),
        };
        assert_eq!(FRAME_CORPSE, 2, "units.sprite frame 2 is pure purple/magenta own-corpse cross");
        let (icons, primary) = live_other_icons(&view, 20., Some(1), Some(&roster), |p| p);
        let frames: Vec<(f32, u8)> = icons.iter().map(|i| (i.plan_hd[0], i.frame)).collect();
        assert_eq!(frames, vec![
            (110., FRAME_PARTY),
            (120., FRAME_HOSTILE),
            (130., FRAME_NEUTRAL),
            (105., FRAME_CORPSE),
            (108., FRAME_CORPSE),
        ]);
        let corpse_labels = own_corpse_plan_labels(&view, 20., Some(1), Some(&roster), "Fallback", |p| p);
        assert_eq!(corpse_labels, vec![([105., 105.], "Local".to_owned()), ([108., 109.], "Local".to_owned())]);
        // Persisted across 0x0A room unload (resurrect in town), cleared only on the 0x8E assign=false pickup.
        t.observe(&WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed {
            unit: d2_gs::monsters::UnitRef { unit_type: 0, id: d2_gs::monsters::ServerUnitId(5) },
        }), Some(1), true, &|_| None, 25);
        let after_unload = t.publish(&crate::live_items::LiveItems::new(None), true);
        let labels_after_unload = own_corpse_plan_labels(&after_unload, 30., Some(1), Some(&roster), "Fallback", |p| p);
        assert_eq!(labels_after_unload.len(), 2, "own corpse stays on automap after 0x0A room unload");
        // Walking back reveals the old body again (0x59, then 0x74 assign 0): the marker stays.
        t.observe(&WorldEvent::PlayerAssigned { id: 5, name: b"Local".to_vec(), class: 1, position: at(105, 105) }, Some(1), true, &|_| None, 31);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: false, owner: 1, corpse: 5 }), Some(1), true, &|_| None, 32);
        t.observe(&WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed {
            unit: d2_gs::monsters::UnitRef { unit_type: 0, id: d2_gs::monsters::ServerUnitId(5) },
        }), Some(1), true, &|_| None, 33);
        let after_reveal = t.publish(&crate::live_items::LiveItems::new(None), true);
        assert_eq!(own_corpse_plan_labels(&after_reveal, 34., Some(1), Some(&roster), "Fallback", |p| p).len(), 2,
            "a 0x74 assign 0 body reveal is no pickup: the own corpse stays on the automap after it leaves view again");
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: false, assign: false, owner: 1, corpse: 5 }), Some(1), true, &|_| None, 35);
        let after_pickup = t.publish(&crate::live_items::LiveItems::new(None), true);
        let labels_after_pickup = own_corpse_plan_labels(&after_pickup, 40., Some(1), Some(&roster), "Fallback", |p| p);
        assert_eq!(labels_after_pickup, vec![([108., 109.], "Local".to_owned())], "picked-up corpse is removed");
        assert_eq!(primary, vec![2, 3, 4], "corpse is not a living primary player");
        assert!(show_from_profile(br#"{}"#), "absent AutoMap Party defaults to on");
        assert!(!show_from_profile(br#"{"AutoMap Party": 0}"#), "explicit 0 hides party");
        assert!(show_from_profile(br#"{"AutoMap Party": 1}"#));

        // Disabling Show Party Members hides allied party crosses and party labels while keeping
        // hostile and own-corpse markers visible.
        let (hidden_icons, hidden_primary) = live_other_icons_with_show(&view, 20., Some(1), Some(&roster), false, |p| p);
        assert!(hidden_icons.iter().all(|i| i.frame != FRAME_PARTY));
        assert!(hidden_icons.iter().any(|i| i.frame == FRAME_HOSTILE));
        assert!(hidden_icons.iter().any(|i| i.plan_hd == [130., 100.] && i.frame == FRAME_NEUTRAL));
        assert!(hidden_icons.iter().any(|i| i.frame == FRAME_CORPSE));
        assert!(hidden_primary.contains(&2), "suppressed ally stays in primary set so 0x90 does not duplicate it");
        let (unclassified, live) = live_other_icons_with_show(&view, 20., Some(1), None, false, |p| p);
        assert_eq!(live, [2, 3, 4]);
        assert_eq!(unclassified.iter().filter(|i| i.frame == FRAME_NEUTRAL).count(), live.len());
        assert!(unclassified.iter().all(|i| matches!(i.frame, FRAME_NEUTRAL | FRAME_CORPSE)));

        let player_labels = other_player_plan_labels(&view, 20., Some(&roster), true, |p| p);
        assert_eq!(player_labels, vec![
            ([110., 100.], "Ally".to_owned(), PlayerLabelKind::Party),
            ([120., 100.], "Foe".to_owned(), PlayerLabelKind::Hostile),
        ]);
        let hidden_labels = other_player_plan_labels(&view, 20., Some(&roster), false, |p| p);
        assert_eq!(hidden_labels, vec![([120., 100.], "Foe".to_owned(), PlayerLabelKind::Hostile)]);
    }
}
