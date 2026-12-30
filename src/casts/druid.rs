//! One activation per visible player and skill. Keep state and points under the
//! same feed lock so removal cannot race a later drain of an old assignment.
use super::CastFeed;
use crate::play::movement::{LifeState, MovementLane, others::OtherLife};
use d2_gs::d2gs::WorldEvent;
use crate::native_profile::decode_state_message;
use d2_gs::unit_states::StateMessage;
use d2r_render::world_frame::DruidState;
use std::collections::BTreeMap;

const STATES: [(u16, u32); 2] = [(145, 249), (144, 250)];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Assignment {
    Local(u64),
    Remote(u32),
}

#[derive(Debug)]
struct Active {
    owner: Assignment,
    activation: u64,
    off_since: Option<u64>,
    points: Vec<[f32; 2]>,
}

#[derive(Debug, Default)]
pub(super) struct Watch {
    next: u64,
    active: BTreeMap<(u32, u32), Active>,
}

impl Watch {
    fn retire(&mut self, player: u32) {
        self.active.retain(|&(id, _), _| id != player);
    }

    fn settle(&mut self, now: u64) {
        self.active.retain(|_, a| a.off_since.is_none_or(|t| now.saturating_sub(t) < crate::state_fx::SETTLE_MS));
    }

    fn observe(
        &mut self,
        event: &WorldEvent,
        owner: impl Fn(u32) -> Option<Assignment>,
        now: u64,
        width: impl Fn(u16) -> Option<d2_gs::unit_states::SendWidth>,
    ) {
        use d2_gs::d2gs_messages::ServerMessage;
        use d2_gs::monsters::MonsterPacket;
        self.active.retain(|&(id, _), a| owner(id) == Some(a.owner));
        match event {
            WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete | WorldEvent::Motion(d2_gs::movement::ServerMotion::Terminated) => self.active.clear(),
            WorldEvent::PlayerAssigned { id, .. } => self.retire(*id),
            WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 0 => self.retire(unit.id.0),
            WorldEvent::UnitState(bytes) => {
                let Some(h) = crate::wire::state_header::state_header(bytes).filter(|h| h.unit_type == 0) else { return };
                let Some(assignment) = owner(h.unit_id) else { return };
                if h.state.is_some_and(|s| !matches!(s, 144 | 145)) {
                    return;
                }
                // Validate stat lists with the same installed widths as the resistance feed.
                // A stale pre-removal snapshot cannot reassert either state on an unrelated delta.
                match decode_state_message(bytes, width) {
                    Ok((msg, len)) if len == bytes.len() => self.state(assignment, &msg, now),
                    _ => self.retire(h.unit_id),
                }
            }
            WorldEvent::Message(ServerMessage::QueueSkillEvent(m)) => {
                if let Some((id, at)) = crate::hydra::armageddon_point(m)
                    && let Some(a) = self.active.get_mut(&(id, 249))
                    && a.off_since.is_none()
                {
                    a.points.push(crate::world_feed::ground_hd(at));
                }
            }
            _ => {}
        }
    }

    fn state(&mut self, owner: Assignment, msg: &StateMessage, now: u64) {
        self.state_with(owner, msg, now, crate::play::cast_missile_sounds::druid_state_is_retail);
    }

    fn state_with(&mut self, owner: Assignment, msg: &StateMessage, now: u64, retail: impl Fn(u16) -> bool) {
        use StateMessage::*;
        let (kind, player) = msg.unit();
        if kind != 0 {
            return;
        }
        // A congested network batch can span an entire local settle window.
        self.settle(now);
        for (row, skill) in STATES.into_iter().filter(|&(row, _)| retail(row)) {
            let up = match msg {
                All { states, .. } => states.iter().any(|(s, _)| *s == row),
                On { state, .. } | Set { state, .. } if *state == row => true,
                Off { state, .. } if *state == row => false,
                _ => continue,
            };
            let key = (player, skill);
            if up {
                let a = self.active.entry(key).or_insert_with(|| {
                    self.next += 1;
                    Active { owner, activation: self.next, off_since: None, points: Vec::new() }
                });
                a.off_since = None;
            } else if let Some(a) = self.active.get_mut(&key) {
                if matches!(owner, Assignment::Local(_)) {
                    // Preserve the local state watch's short off/on recast window.
                    a.off_since.get_or_insert(now);
                    a.points.clear();
                } else {
                    self.active.remove(&key);
                }
            }
        }
    }

    fn take(&mut self, local: Option<(u32, u64)>) -> Vec<DruidState> {
        self.active
            .iter_mut()
            .filter_map(|(&(player, skill), a)| {
                let meteors_xz = std::mem::take(&mut a.points);
                let remote_generation = match a.owner {
                    Assignment::Local(g) if Some((player, g)) == local => None,
                    Assignment::Local(_) => return None,
                    Assignment::Remote(g) => Some(g),
                };
                Some(DruidState { player, skill, remote_generation, activation: a.activation, meteors_xz })
            })
            .collect()
    }
}

impl CastFeed {
    pub fn observe_druid(&self, event: &WorldEvent, world: &crate::world::ClientWorld, movement: &MovementLane, now: u64) {
        let owner = |id| {
            if world.player_id == Some(id) {
                let generation = world.hud.skill_owner?.generation_for(id)?;
                return (movement.life == LifeState::Alive).then_some(Assignment::Local(generation));
            }
            let p = movement.players.units.get(&id)?;
            (p.life == OtherLife::Alive && p.corpse_of.is_none()).then_some(Assignment::Remote(p.generation))
        };
        self.lock().druid.observe(event, owner, now, |stat| world.resistance.send_width(stat));
    }

    pub fn settle_druid(&self, now: u64) {
        self.lock().druid.settle(now);
    }

    pub fn take_druid(&self, local: Option<(u32, u64)>) -> Vec<DruidState> {
        self.lock().druid.take(local)
    }

    pub fn clear_druid(&self) {
        self.lock().druid.active.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs_messages::{ServerMessage, s2c::QueueSkillEvent};
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};

    fn meteor(player: u32, x: u32) -> WorldEvent {
        WorldEvent::Message(ServerMessage::QueueSkillEvent(QueueSkillEvent {
            skill: 249,
            unit_id: player,
            target_id: u32::MAX,
            x,
            y: 30,
            ..Default::default()
        }))
    }

    fn snapshot(player: u32, states: &[u16]) -> StateMessage {
        StateMessage::All { unit_type: 0, unit_id: player, states: states.iter().map(|&s| (s, None)).collect() }
    }

    fn owner(player: u32) -> Option<Assignment> {
        match player {
            1 => Some(Assignment::Local(5)),
            2 => Some(Assignment::Remote(1)),
            _ => None,
        }
    }

    #[test]
    fn druid_two_casters_recast_refusal_and_local_settle() {
        let feed = CastFeed::default();
        let local = Some((1, 5));
        {
            let mut guard = feed.lock();
            let w = &mut guard.druid;
            // A delay marker and an unbound event cannot confirm a refused cast.
            w.state(Assignment::Local(5), &snapshot(1, &[121]), 0);
            w.observe(&meteor(1, 9), owner, 1, |_| None);
            assert!(w.take(local).is_empty());
            for id in [1, 2] {
                w.state(owner(id).unwrap(), &snapshot(id, &[144, 145]), 2);
            }
            w.observe(&meteor(2, 15), owner, 3, |_| None);
            w.observe(&meteor(1, 16), owner, 4, |_| None);
            let first = w.active[&(2, 249)].activation;
            w.state(Assignment::Remote(1), &StateMessage::Set { unit_type: 0, unit_id: 2, state: 145, stats: vec![] }, 5);
            w.state(Assignment::Remote(1), &StateMessage::Off { unit_type: 0, unit_id: 2, state: 121 }, 6);
            w.observe(&meteor(2, 15), owner, 7, |_| None);
            w.observe(&meteor(2, 11), owner, 8, |_| None);
            assert_eq!(w.active[&(2, 249)].activation, first);
            w.state(Assignment::Local(5), &StateMessage::Off { unit_type: 0, unit_id: 1, state: 145 }, 10);
            w.state(Assignment::Remote(1), &StateMessage::Off { unit_type: 0, unit_id: 2, state: 144 }, 11);
        }
        feed.settle_druid(10 + crate::state_fx::SETTLE_MS - 1);
        let frame = feed.take_druid(local);
        assert_eq!(frame.len(), 3);
        assert!(frame[0].meteors_xz.is_empty());
        assert_eq!(frame[2].meteors_xz, [15., 15., 11.].map(|x| crate::world_feed::ground_hd([x, 30.])));
        feed.settle_druid(10 + crate::state_fx::SETTLE_MS);
        let frame = feed.take_druid(local);
        assert_eq!(frame.iter().map(|a| (a.player, a.skill)).collect::<Vec<_>>(), [(1, 250), (2, 249)]);
        assert!(frame.iter().all(|a| a.meteors_xz.is_empty()));
    }

    #[test]
    fn druid_local_refresh_has_one_activation_and_no_stale_assignment() {
        let mut w = Watch::default();
        let local = Assignment::Local(5);
        let on = StateMessage::On { unit_type: 0, unit_id: 1, state: 144 };
        let off = StateMessage::Off { unit_type: 0, unit_id: 1, state: 144 };
        w.state(local, &on, 1);
        let first = w.active[&(1, 250)].activation;
        w.state(local, &off, 2);
        w.state(local, &on, 3);
        assert_eq!(w.active[&(1, 250)].activation, first);
        w.state(local, &off, 4);
        w.state(local, &on, 4 + crate::state_fx::SETTLE_MS);
        assert_ne!(w.active[&(1, 250)].activation, first);
        assert!(w.take(Some((1, 6))).is_empty());
        w.observe(&meteor(1, 12), |_| Some(Assignment::Local(6)), 150, |_| None);
        assert!(w.active.is_empty());
    }

    #[test]
    fn druid_reveal_without_cast_only_twelve_new_points() {
        let mut w = Watch::default();
        let active = snapshot(2, &[105, 121, 144, 145]);
        w.state(Assignment::Remote(1), &active, 1);
        w.observe(&meteor(2, 7), owner, 2, |_| None);
        let first = w.active[&(2, 249)].activation;
        let removed = WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 0, id: ServerUnitId(2) } });
        w.observe(&removed, owner, 3, |_| None);
        w.observe(&meteor(2, 8), |_| None, 4, |_| None);
        assert!(w.take(None).is_empty());
        let next = |_| Some(Assignment::Remote(2));
        w.state(Assignment::Remote(2), &active, 5);
        for x in 20..32 {
            w.observe(&meteor(2, x), next, 6, |_| None);
        }
        let frame = w.take(None);
        assert_eq!(frame.len(), 2);
        assert_ne!(frame[0].activation, first);
        assert_eq!(frame[0].remote_generation, Some(2));
        assert_eq!(frame[0].meteors_xz, (20..32).map(|x| crate::world_feed::ground_hd([x as f32, 30.])).collect::<Vec<_>>());
        assert_eq!(frame[1].skill, 250);
        assert!(w.take(None)[0].meteors_xz.is_empty());
        w.observe(&meteor(2, 33), |_| Some(Assignment::Remote(3)), 7, |_| None);
        assert!(w.take(None).is_empty(), "changed assignment");
        w.state(Assignment::Remote(3), &active, 8);
        w.state(Assignment::Remote(3), &snapshot(2, &[105]), 9);
        assert!(w.take(None).is_empty(), "expired snapshot");
        for event in
            [WorldEvent::UnloadComplete, WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 }, WorldEvent::Motion(d2_gs::movement::ServerMotion::Terminated)]
        {
            w.state(Assignment::Remote(1), &active, 10);
            w.observe(&event, owner, 11, |_| None);
            assert!(w.take(None).is_empty());
        }
    }

    #[test]
    fn repurposed_druid_state_rows_start_no_presentation() {
        let mut watch = Watch::default();
        watch.state_with(Assignment::Remote(1), &snapshot(2, &[144, 145]), 0, |_| false);
        assert!(watch.active.is_empty());
        watch.state_with(Assignment::Remote(1), &snapshot(2, &[144, 145]), 1, |state| state == 145);
        assert_eq!(watch.active.keys().copied().collect::<Vec<_>>(), [(2, 249)]);
    }
}
