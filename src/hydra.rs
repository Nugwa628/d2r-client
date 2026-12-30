//! The server's hydra units (the pets of Hydra 62) for the world host's Hydra heads.
//!
//! Legacy behavior, with D2R parity unverified. Each of hydra1, hydra2 and hydra3 arrives in
//! a separate 0xAC. An attack targets a unit (0x4C) or a point (0x4D), with the hydra as unit type 1.
//! Draw the bolt from that attack because there is no separate missile packet. Death (0x69)
//! and removal (0x0A) end the unit's lifetime.
//!
//! The watcher runs after `World::apply` (play), reads the registry for the class and the position, and hands the
//! facts to the window ([`crate::casts::CastFeed::push_hydra`]) in act subtiles. The server owns the units; the
//! client only presents them.
//!
//! [`skill_event`] maps local player skill events (0xA3) to [`SkillFact`]. Thunder Storm
//! sends one per strike with the player as caster and the struck unit as target.

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{mode, MonsterPacket, ServerUnitId, UNIT_MONSTER};
use d2_gs::skill_casts::CastPacket;

/// One server fact about a hydra unit, positions in act subtiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HydraFact {
    Spawn { id: u32, species: u8, at: [f32; 2] },
    Attack { id: u32, aim: Option<[f32; 2]> },
    End { id: u32, death: bool },
}

/// What the watcher reads of a registry unit: monstats `Id`, position and mode.
#[derive(Clone, Copy, Debug)]
pub struct UnitFacts<'a> {
    pub monstats: Option<&'a str>,
    pub position: Position,
    pub mode: u8,
}

/// Species 0..2 of a monstats `Id` hydra1..hydra3 (skills.txt Hydra `summon` + i), else None.
pub fn species(monstats: Option<&str>) -> Option<u8> {
    match monstats?.trim().to_ascii_lowercase().as_str() {
        "hydra1" => Some(0),
        "hydra2" => Some(1),
        "hydra3" => Some(2),
        _ => None,
    }
}

fn sub(p: Position) -> [f32; 2] {
    [p.x as f32, p.y as f32]
}

#[derive(Debug, Default)]
pub struct HydraWatch {
    /// Watched hydra units, and whether their death was already reported.
    units: Vec<(u32, bool)>,
}

impl HydraWatch {
    /// One event after `World::apply`. `unit(id)` = the registry's facts of a monster; `player` = the local player id
    /// and its confirmed position (the target of a hydra attack on the player).
    pub fn observe<'a>(&mut self, event: &WorldEvent, unit: impl Fn(ServerUnitId) -> Option<UnitFacts<'a>>, player: (Option<u32>, Option<Position>)) -> Vec<HydraFact> {
        let mut out = Vec::new();
        match event {
            WorldEvent::ActLoaded { .. } => self.units.clear(),
            WorldEvent::Monster(MonsterPacket::Removed { unit: r }) if r.unit_type == UNIT_MONSTER => {
                if let Some(i) = self.units.iter().position(|u| u.0 == r.id.0) {
                    let (id, died) = self.units.remove(i);
                    if !died {
                        out.push(HydraFact::End { id, death: false });
                    }
                }
            }
            WorldEvent::Monster(p) => {
                let id = p.unit_id();
                if let Some(f) = unit(id) {
                    match self.units.iter_mut().find(|u| u.0 == id.0) {
                        None => {
                            if let Some(species) = species(f.monstats) {
                                if !matches!(f.mode, mode::DEATH | mode::DEAD) {
                                    self.units.push((id.0, false));
                                    out.push(HydraFact::Spawn { id: id.0, species, at: sub(f.position) });
                                }
                            }
                        }
                        Some(u) => {
                            if !u.1 && matches!(f.mode, mode::DEATH | mode::DEAD) {
                                u.1 = true;
                                out.push(HydraFact::End { id: id.0, death: true });
                            }
                        }
                    }
                }
            }
            WorldEvent::Cast(CastPacket::OnUnit { unit_type: UNIT_MONSTER, unit_id, target_type, target_id, .. }) if self.watched(*unit_id) => {
                let aim = match *target_type {
                    UNIT_MONSTER => unit(ServerUnitId(*target_id)).map(|f| sub(f.position)),
                    // A player target: the local player's confirmed position; another player's is not kept here.
                    0 if player.0 == Some(*target_id) => player.1.map(sub),
                    _ => None,
                };
                out.push(HydraFact::Attack { id: *unit_id, aim });
            }
            WorldEvent::Cast(CastPacket::AtPoint { unit_type: UNIT_MONSTER, unit_id, x, y, .. }) if self.watched(*unit_id) => {
                out.push(HydraFact::Attack { id: *unit_id, aim: Some([*x as f32, *y as f32]) });
            }
            _ => {}
        }
        out
    }

    fn watched(&self, id: u32) -> bool {
        self.units.iter().any(|u| u.0 == id && !u.1)
    }
}

/// One server skill event of a player, at its target in act subtiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkillFact {
    pub skill: u32,
    pub param: u8,
    /// Another player that caused it, with its place (None: the local player).
    pub caster: Option<(u32, [f32; 2])>,
    pub target: Option<u32>,
    pub at: Option<[f32; 2]>,
}

/// The no-target point form of 249 belongs to the named player. Visibility and
/// active-state membership are checked together by the cast feed.
pub fn armageddon_point(m: &d2_gs::d2gs_messages::s2c::QueueSkillEvent) -> Option<(u32, [f32; 2])> {
    armageddon_point_for(m, d2r_assets::skill_identity::retail(249))
}

/// [`armageddon_point`] with id 249's identity supplied: a reassigned id has no such form.
pub fn armageddon_point_for(m: &d2_gs::d2gs_messages::s2c::QueueSkillEvent, is_retail: bool) -> Option<(u32, [f32; 2])> {
    (is_retail && m.unit_type == 0 && m.skill == 249 && m.target_id == u32::MAX && (m.x != 0 || m.y != 0))
        .then_some((m.unit_id, [m.x as f32, m.y as f32]))
}

/// A `0xA3` of the local player (caster type 0, id `player.0`): its target's position (a monster from the registry,
/// the local player itself), else the event's point when it has one. Native Martial Arts releases
/// require a valid tier and a resolved monster target. Another player is a caster when `other` knows its place.
pub fn skill_event<'a>(
    m: &d2_gs::d2gs_messages::s2c::QueueSkillEvent,
    unit: impl Fn(ServerUnitId) -> Option<UnitFacts<'a>>,
    player: (Option<u32>, Option<Position>),
    other: impl Fn(u32) -> Option<Position>,
) -> Option<SkillFact> {
    skill_event_for_rules(m, unit, player, other, crate::ruleset::d2r())
}

fn skill_event_for_rules<'a>(
    m: &d2_gs::d2gs_messages::s2c::QueueSkillEvent,
    unit: impl Fn(ServerUnitId) -> Option<UnitFacts<'a>>,
    player: (Option<u32>, Option<Position>),
    other: impl Fn(u32) -> Option<Position>,
    native: bool,
) -> Option<SkillFact> {
    skill_event_for_rules_with(m, unit, player, other, native, d2r_assets::skill_identity::retail)
}

fn skill_event_for_rules_with<'a>(
    m: &d2_gs::d2gs_messages::s2c::QueueSkillEvent,
    unit: impl Fn(ServerUnitId) -> Option<UnitFacts<'a>>,
    player: (Option<u32>, Option<Position>),
    other: impl Fn(u32) -> Option<Position>,
    native: bool,
    retail: impl Fn(u32) -> bool,
) -> Option<SkillFact> {
    if (m.skill == 249 && retail(249)) || m.unit_type != 0 {
        return None;
    }
    let caster = if player.0 == Some(m.unit_id) { None } else { Some((m.unit_id, sub(other(m.unit_id)?))) };
    let target = (m.target_id != u32::MAX).then_some(m.target_id);
    if native && matches!(m.skill, 254 | 259 | 265 | 269 | 274 | 280) && retail(u32::from(m.skill)) {
        // Martial Arts uses the coordinate fields for the release roll.
        // Never infer the remaining charges from this event, even on repeated kicks.
        if !(1..=3).contains(&m.param) || m.target_type != UNIT_MONSTER {
            return None;
        }
        let at = sub(unit(ServerUnitId(target?))?.position);
        return Some(SkillFact { skill: u32::from(m.skill), param: m.param, caster, target, at: Some(at) });
    }
    let at = match (m.target_type, target) {
        (UNIT_MONSTER, Some(t)) => unit(ServerUnitId(t)).map(|f| sub(f.position)),
        (0, Some(t)) if player.0 == Some(t) => player.1.map(sub),
        (0, Some(t)) => other(t).map(sub),
        _ => None,
    }
    .or_else(|| (m.x != 0 || m.y != 0).then_some([m.x as f32, m.y as f32]));
    Some(SkillFact { skill: u32::from(m.skill), param: m.param, caster, target, at })
}

#[cfg(test)]
mod tests {
    //! Authored packets (no game data): three hydras 0x1001..0x1003 next to a cow 0x2000.
    use super::*;
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, UnitRef};
    use std::collections::HashMap;

    struct Reg(HashMap<u32, (Option<&'static str>, Position, u8)>);
    impl Reg {
        fn facts(&self) -> impl Fn(ServerUnitId) -> Option<UnitFacts<'static>> + '_ {
            |id| self.0.get(&id.0).map(|&(m, p, md)| UnitFacts { monstats: m, position: p, mode: md })
        }
    }
    fn at(x: u16, y: u16) -> Position {
        Position { x, y }
    }
    fn assign(id: u32) -> WorldEvent {
        WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign { id: ServerUnitId(id), class: MonsterClassId(351), position: at(0, 0), life: Life128(128), bits: Vec::new() }))
    }
    fn on_unit(unit: u32, target_type: u8, target: u32) -> WorldEvent {
        WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 1, unit_id: unit, skill: 337, level: 1, target_type, target_id: target, item_effect: 0 })
    }

    #[test]
    fn hydra_units_spawn_attack_and_end() {
        let mut reg = Reg(HashMap::new());
        reg.0.insert(0x1001, (Some("hydra1"), at(99, 99), mode::NEUTRAL));
        reg.0.insert(0x1002, (Some("Hydra2"), at(100, 100), mode::NEUTRAL));
        reg.0.insert(0x2000, (Some("cow"), at(110, 104), mode::NEUTRAL));
        let mut w = HydraWatch::default();
        let me = (Some(5), Some(at(90, 90)));
        assert_eq!(w.observe(&assign(0x1001), reg.facts(), me), vec![HydraFact::Spawn { id: 0x1001, species: 0, at: [99.0, 99.0] }]);
        assert_eq!(w.observe(&assign(0x1002), reg.facts(), me), vec![HydraFact::Spawn { id: 0x1002, species: 1, at: [100.0, 100.0] }]);
        assert!(w.observe(&assign(0x2000), reg.facts(), me).is_empty(), "not a hydra");
        assert!(w.observe(&assign(0x1001), reg.facts(), me).is_empty(), "a repeated 0xAC");
        // 0x4C on the cow, on the local player, on another player; 0x4D at a point; a cast of an unwatched unit.
        assert_eq!(w.observe(&on_unit(0x1001, 1, 0x2000), reg.facts(), me), vec![HydraFact::Attack { id: 0x1001, aim: Some([110.0, 104.0]) }]);
        assert_eq!(w.observe(&on_unit(0x1001, 0, 5), reg.facts(), me), vec![HydraFact::Attack { id: 0x1001, aim: Some([90.0, 90.0]) }]);
        assert_eq!(w.observe(&on_unit(0x1001, 0, 6), reg.facts(), me), vec![HydraFact::Attack { id: 0x1001, aim: None }]);
        let point = WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 1, unit_id: 0x1002, skill: 337, level: 1, x: 120, y: 80, item_effect: 0 });
        assert_eq!(w.observe(&point, reg.facts(), me), vec![HydraFact::Attack { id: 0x1002, aim: Some([120.0, 80.0]) }]);
        assert!(w.observe(&on_unit(0x2000, 1, 0x1001), reg.facts(), me).is_empty());
        // DEATH by a mode packet, then removal: one End each unit.
        reg.0.get_mut(&0x1001).unwrap().2 = mode::DEATH;
        let death = WorldEvent::Monster(MonsterPacket::UnitLife { unit: UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(0x1001) }, life: 0 });
        assert_eq!(w.observe(&death, reg.facts(), me), vec![HydraFact::End { id: 0x1001, death: true }]);
        assert!(w.observe(&death, reg.facts(), me).is_empty());
        assert!(w.observe(&on_unit(0x1001, 1, 0x2000), reg.facts(), me).is_empty(), "a dead hydra does not attack");
        let removed = |id: u32| WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(id) } });
        reg.0.remove(&0x1001);
        assert!(w.observe(&removed(0x1001), reg.facts(), me).is_empty(), "its death was reported");
        reg.0.remove(&0x1002);
        assert_eq!(w.observe(&removed(0x1002), reg.facts(), me), vec![HydraFact::End { id: 0x1002, death: false }]);
        // A new act forgets the units.
        reg.0.insert(0x1003, (Some("hydra3"), at(1, 1), mode::NEUTRAL));
        assert_eq!(w.observe(&assign(0x1003), reg.facts(), me).len(), 1);
        w.observe(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 0 }, reg.facts(), me);
        assert!(w.observe(&removed(0x1003), reg.facts(), me).is_empty());
        assert_eq!(species(Some("hydra4")), None);
    }

    #[test]
    fn druid_server_points_require_a_player_and_no_target() {
        use d2_gs::d2gs_messages::s2c::QueueSkillEvent;
        let point = QueueSkillEvent { skill: 249, unit_id: 6, target_id: u32::MAX, x: 21, y: 99, ..Default::default() };
        assert_eq!(armageddon_point(&point), Some((6, [21., 99.])));
        assert_eq!(skill_event(&point, |_| None, (Some(6), None), |_| None), None, "no duplicate local event");
        for invalid in [
            QueueSkillEvent { unit_type: 1, ..point.clone() },
            QueueSkillEvent { target_id: 5, ..point.clone() },
            QueueSkillEvent { skill: 250, ..point.clone() },
            QueueSkillEvent { x: 0, y: 0, ..point },
        ] {
            assert_eq!(armageddon_point(&invalid), None);
        }
    }

    #[test]
    fn a_reassigned_249_keeps_its_skill_events() {
        use d2_gs::d2gs_messages::s2c::QueueSkillEvent;
        let m = QueueSkillEvent { skill: 249, unit_id: 6, target_id: u32::MAX, x: 21, y: 99, ..Default::default() };
        assert_eq!(armageddon_point_for(&m, false), None);
        assert_eq!(armageddon_point_for(&m, true), Some((6, [21., 99.])));
        for native in [true, false] {
            let event = |retail: fn(u32) -> bool| skill_event_for_rules_with(&m, |_| None, (Some(6), None), |_| None, native, retail);
            assert_eq!(event(|id| id != 249), Some(SkillFact { skill: 249, param: 0, caster: None, target: None, at: Some([21., 99.]) }));
            assert_eq!(event(|_| true), None);
        }
    }

    #[test]
    fn a_reassigned_martial_arts_id_skips_the_release_check() {
        use d2_gs::d2gs_messages::s2c::QueueSkillEvent;
        let m = QueueSkillEvent { skill: 280, param: 0, unit_id: 5, target_id: u32::MAX, x: 8, y: 9, ..Default::default() };
        let event = |retail: fn(u32) -> bool| skill_event_for_rules_with(&m, |_| None, (Some(5), None), |_| None, true, retail);
        assert_eq!(event(|id| id != 280), Some(SkillFact { skill: 280, param: 0, caster: None, target: None, at: Some([8., 9.]) }));
        assert_eq!(event(|_| true), None);
    }

    #[test]
    fn mosaic_releases_use_the_reported_tier_and_target_on_every_kick() {
        use d2_gs::d2gs_messages::s2c::QueueSkillEvent;
        let mut reg = Reg(HashMap::new());
        reg.0.insert(7, (Some("cow"), at(110, 104), mode::NEUTRAL));
        let event = |m: &QueueSkillEvent, native| skill_event_for_rules(m, reg.facts(), (Some(5), None), |_| None, native);
        for skill in [254, 259, 265, 269, 274, 280] {
            let mut m = QueueSkillEvent {
                skill, unit_id: 5, target_type: 1, target_id: 7, x: 12345, ..Default::default()
            };
            for param in [3, 3, 2, 1] {
                m.param = param;
                let fact = SkillFact { skill: u32::from(skill), param, caster: None, target: Some(7), at: Some([110., 104.]) };
                assert_eq!(event(&m, true), Some(fact));
                assert_eq!(event(&m, false), Some(fact));
            }
            for param in [0, 4, u8::MAX] {
                m.param = param;
                assert_eq!(event(&m, true), None);
                assert_eq!(event(&m, false).unwrap().param, param);
            }
            m.param = 2;
            assert_eq!(event(&QueueSkillEvent { unit_id: 6, ..m.clone() }, true), None);
            assert_eq!(event(&QueueSkillEvent { target_type: 0, ..m.clone() }, true), None);
            for target_id in [8, u32::MAX] {
                m.target_id = target_id;
                assert_eq!(event(&m, true), None);
                assert_eq!(event(&m, false).unwrap().at, Some([12345., 0.]));
            }
        }
        let storm = QueueSkillEvent { skill: 57, unit_id: 5, target_id: u32::MAX, x: 8, y: 9, ..Default::default() };
        assert_eq!(event(&storm, true).unwrap().at, Some([8., 9.]));
    }

    #[test]
    fn thunder_storm_skill_events_find_their_target() {
        use d2_gs::d2gs_messages::s2c::QueueSkillEvent;
        let mut reg = Reg(HashMap::new());
        reg.0.insert(0x2000, (Some("cow"), at(110, 104), mode::NEUTRAL));
        let me = (Some(5), Some(at(90, 90)));
        let strike = QueueSkillEvent { param: 0, skill: 57, level: 1, unit_type: 0, unit_id: 5, target_type: 1, target_id: 0x2000, x: 0, y: 0 };
        assert_eq!(skill_event(&strike, reg.facts(), me, |_| None), Some(SkillFact { skill: 57, param: 0, caster: None, target: Some(0x2000), at: Some([110.0, 104.0]) }));
        let phoenix = QueueSkillEvent { param: 2, skill: 280, ..strike.clone() };
        assert_eq!(skill_event(&phoenix, reg.facts(), me, |_| None), Some(SkillFact { skill: 280, param: 2, caster: None, target: Some(0x2000), at: Some([110.0, 104.0]) }));
        // A target the registry does not know: no position (the strike is not drawn).
        let gone = QueueSkillEvent { target_id: 0x3000, ..strike.clone() };
        assert_eq!(skill_event(&gone, reg.facts(), me, |_| None), Some(SkillFact { skill: 57, param: 0, caster: None, target: Some(0x3000), at: None }));
        // No target (-1) with a point; another player's event; a monster's event.
        let point = QueueSkillEvent { target_id: u32::MAX, x: 120, y: 80, ..strike.clone() };
        assert_eq!(skill_event(&point, reg.facts(), me, |_| None), Some(SkillFact { skill: 57, param: 0, caster: None, target: None, at: Some([120.0, 80.0]) }));
        let theirs = QueueSkillEvent { unit_id: 6, ..strike.clone() };
        assert_eq!(skill_event(&theirs, reg.facts(), me, |_| None), None, "an unseen player");
        let seen = skill_event(&theirs, reg.facts(), me, |id| (id == 6).then(|| at(100, 80)));
        assert_eq!(seen, Some(SkillFact { skill: 57, param: 0, caster: Some((6, [100.0, 80.0])), target: Some(0x2000), at: Some([110.0, 104.0]) }));
        assert_eq!(skill_event(&QueueSkillEvent { unit_type: 1, ..strike }, reg.facts(), me, |_| None), None);
    }
}
