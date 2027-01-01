//! One-shot native Warlock presentation from ordered server events.
use std::time::Instant;

use d2_gs::skill_packets::HardRank;
use d2_gs::unit_states::StateMessage;
use d2r_render::world_frame::{
    server_key,
    warcry_recipients::{Recipient, WarlockAction, WarlockCommand},
};

use crate::wire::native::WarlockSuccess;
use crate::world::ClientWorld;

pub(crate) fn enabled() -> bool {
    super::warlock_capable(crate::ruleset::negotiated_caps())
}

#[derive(Default)]
pub(crate) struct Feed {
    last_success: u32,
    pending: Vec<WarlockCommand>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        // A transport failure can drop the receive owner without a final
        // world event. Revoke claims still held by queued presentation frames.
        self.clear();
    }
}

// E2 can retain a removed monster's coordinates for other skills. Blood Boil
// is attached only to a still-live summon, never the cached point or a reused id.
fn boil_target(world: &ClientWorld, owner: u32, target: u64) -> bool {
    let Some((id, spawn)) = d2r_render::world_frame::server_unit(target) else {
        return false;
    };
    let Some(unit) = world.monsters.get(d2_gs::monsters::ServerUnitId(id)) else {
        return false;
    };
    let class = unit.class.class.0;
    unit.spawn == spawn
        && unit.alive()
        && matches!(class, 742..=744)
        // The confirmation may precede the pet assignment. A current assignment
        // must agree with the confirmed caster and the monster on screen.
        && (world.pets.assignment(id).is_none()
            || world.pets.entries().iter().any(|pet| {
                pet.pet == id && pet.owner == owner && pet.pet_type == 20 && pet.monster_class == class
            }))
}

impl Feed {
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        // The success serial belongs to the session, even across act changes.
        self.retain(|_| false);
    }

    pub(crate) fn retain(&mut self, current: impl Fn(Recipient) -> bool) {
        self.retain_commands(|event| current(event.owner));
    }

    pub(crate) fn retain_live(&mut self, world: &ClientWorld, current: impl Fn(Recipient) -> bool) {
        self.retain_commands(|event| {
            current(event.owner) && match event.action {
                WarlockAction::BloodBoil { target } => boil_target(world, event.owner.unit().1, target),
                _ => true,
            }
        });
    }

    fn retain_commands(&mut self, current: impl Fn(&WarlockCommand) -> bool) {
        self.pending.retain(|event| {
            if !current(event) {
                event.take();
                return false;
            }
            // Keep the active receipt until removal or a lifetime edge. A scene
            // can retire that layer without replaying the already claimed start.
            event.pending() || event.action.applied_state().is_some()
        });
    }

    pub(crate) fn snapshot(&self, current: impl Fn(Recipient) -> bool) -> Vec<WarlockCommand> {
        self.pending.iter().filter(|e| current(e.owner)).cloned().collect()
    }

    fn push(&mut self, owner: Recipient, action: WarlockAction, received: Instant) {
        // A claimed application still identifies a live layer. Evicting it
        // would tell the renderer the state ended even without an Off.
        if self.pending.len() == 256 {
            let Some(oldest) = self.pending.iter().position(|e| e.action.applied_state().is_none()) else {
                return;
            };
            self.pending.remove(oldest).take();
        }
        self.pending.push(WarlockCommand::new(owner, action, received));
    }

    pub(crate) fn success(&mut self, success: WarlockSuccess, owner: Option<Recipient>, world: &ClientWorld) {
        if success.serial <= self.last_success {
            return;
        }
        self.last_success = success.serial;
        if success.target_id == u32::MAX || success.target_position.is_none() {
            return;
        }
        let Some(owner) = owner.filter(|o| o.unit() == (0, success.owner_id)) else {
            return;
        };
        let Some(target) = success
            .target_spawn
            .and_then(|spawn| server_key(spawn, success.target_id))
        else {
            return;
        };
        let action = match success.skill_id {
            380 if boil_target(world, success.owner_id, target) => WarlockAction::BloodBoil { target },
            382 => WarlockAction::BindOpened { target },
            _ => return,
        };
        self.push(owner, action, success.received);
    }

    pub(crate) fn state(&mut self, message: &StateMessage, owner: Recipient, world: &ClientWorld) {
        if owner.unit().0 != 0 || message.unit() != owner.unit() {
            return;
        }
        // Ward, Hex and Consume keep their current presentation across
        // repeated state/stat updates. Off and a replacing baseline revoke even
        // claims in older, undrawn snapshots. An All never creates a claim.
        match message {
            StateMessage::On { state, .. } | StateMessage::Set { state, .. } => {
                let action = match *state {
                    206 => Some(WarlockAction::WardApplied),
                    208 => Some(WarlockAction::ConsumeApplied),
                    198 | 200 | 202 => Some(WarlockAction::HexApplied { state: *state }),
                    _ => None,
                };
                if let Some(action) = action {
                    if !self.pending.iter().any(|e| e.owner == owner && e.action == action) {
                        self.push(owner, action, Instant::now());
                    }
                    return;
                }
            }
            StateMessage::Off { .. } | StateMessage::All { .. } => {
                self.pending.retain(|e| {
                    let Some(state) = e.action.applied_state() else { return true };
                    if e.owner != owner || state == 221 {
                        return true;
                    }
                    let remove = match message {
                        StateMessage::Off { state: off, .. } => *off == state,
                        StateMessage::All { states, .. } => !states.iter().any(|(s, _)| *s == state),
                        _ => false,
                    };
                    if remove {
                        e.take();
                    }
                    !remove
                });
            }
        }
        let is_application = |e: &WarlockCommand| {
            e.owner == owner && matches!(e.action, WarlockAction::BlastApplied { .. })
        };
        let action = match message {
            // A full baseline can disprove a previous application. Presence alone
            // cannot start it again or change the rank captured at activation.
            StateMessage::All { states, .. }
                if !states.iter().any(|(state, _)| *state == 221)
                    && self.pending.iter().any(is_application) =>
            {
                WarlockAction::BlastRemoved
            }
            StateMessage::On { state: 221, .. } | StateMessage::Set { state: 221, .. } => {
                let psychic_ward_blvl = match owner {
                    Recipient::Local { id, .. } if world.skills.player_id() == Some(id) => {
                        // A complete learned set proves zero points for an absent skill.
                        // A present but ambiguous or unpublished rank is still unknown.
                        match world.skills.skill(387).map(|s| &s.hard) {
                            Some(HardRank::Known(rank)) => Some(*rank),
                            None if world.skills.list_received() => Some(0),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                WarlockAction::BlastApplied { psychic_ward_blvl }
            }
            StateMessage::Off { state: 221, .. } => WarlockAction::BlastRemoved,
            _ => return,
        };
        // Supersede any previous application for this exact holder, including
        // stale snapshots which never reached a drawable frame.
        self.pending.retain(|e| {
            if is_application(e) {
                e.take();
                return false;
            }
            true
        });
        self.push(owner, action, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::skill_packets::{SkillEntry, SkillPacket};

    const ME: Recipient = Recipient::Local { id: 8, assignment: 1 };

    fn success(serial: u32) -> WarlockSuccess {
        WarlockSuccess {
            owner_id: 8,
            skill_id: 382,
            serial,
            target_id: 22,
            target_position: Some(Position { x: 261, y: 272 }),
            target_spawn: Some(3),
            received: Instant::now(),
        }
    }

    #[test]
    fn native_warlock_success_is_session_scoped_and_spawn_specific() {
        let world = ClientWorld::new("Test");
        let mut feed = Feed::default();
        for invalid in [
            WarlockSuccess {
                skill_id: 381,
                ..success(1)
            },
            WarlockSuccess {
                target_id: u32::MAX,
                ..success(2)
            },
            WarlockSuccess {
                target_position: None,
                ..success(3)
            },
            WarlockSuccess {
                target_spawn: None,
                ..success(4)
            },
            WarlockSuccess {
                target_spawn: Some(1 << 30),
                ..success(5)
            },
            WarlockSuccess {
                owner_id: 7,
                ..success(6)
            },
        ] {
            feed.success(invalid, Some(ME), &world);
        }
        feed.success(success(7), None, &world);
        feed.success(success(7), Some(ME), &world);
        assert!(feed.is_empty());
        feed.success(success(9), Some(ME), &world);
        feed.success(success(9), Some(ME), &world);
        let snapshot = feed.snapshot(|_| true);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(
            snapshot[0].action,
            WarlockAction::BindOpened {
                target: server_key(3, 22).unwrap()
            }
        );
        let other_frame = feed.snapshot(|_| true);
        assert!(snapshot[0].take());
        assert!(!other_frame[0].take());
        feed.clear();
        feed.success(success(8), Some(ME), &world);
        assert!(feed.is_empty());
        feed.success(success(10), Some(ME), &world);
        let stale = feed.snapshot(|_| true);
        feed.retain(|_| false);
        assert!(!stale[0].take());
    }

    fn baseline(id: u32, states: &[u16]) -> StateMessage {
        StateMessage::All {
            unit_type: 0,
            unit_id: id,
            states: states.iter().map(|&state| (state, None)).collect(),
        }
    }

    fn apply_layers(feed: &mut Feed, owner: Recipient, world: &ClientWorld) {
        for state in [198, 200, 202, 206, 208, 221] {
            let on = StateMessage::On { unit_type: 0, unit_id: owner.unit().1, state };
            feed.state(&on, owner, world);
        }
    }

    #[test]
    fn native_warlock_receive_drop_revokes_queued_frames_before_session_reuse() {
        let world = ClientWorld::new("Test");
        let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
        let mut feed = Feed::default();
        apply_layers(&mut feed, ME, &world);
        apply_layers(&mut feed, peer, &world);
        let third = Recipient::OtherPlayer { id: 10, generation: 1 };
        let off = StateMessage::Off { unit_type: 0, unit_id: 10, state: 221 };
        feed.state(&off, third, &world);
        let queued = feed.snapshot(|_| true);
        assert_eq!(queued.len(), 13);
        assert_eq!(queued[12].action, WarlockAction::BlastRemoved);
        assert!(queued.iter().all(|e| e.pending()));
        // No Off, UnloadComplete or final world snapshot on this path.
        drop(feed);

        let mut next = Feed::default();
        apply_layers(&mut next, ME, &world);
        apply_layers(&mut next, peer, &world);
        assert!(queued.iter().all(|e| !e.take()));
        let current = next.snapshot(|_| true);
        assert_eq!(current.len(), 12);
        assert!(current.iter().all(|e| e.take()));
    }

    #[test]
    fn native_warlock_full_application_queue_never_displaces_a_holder() {
        let world = ClientWorld::new("Test");
        let mut feed = Feed::default();
        for id in 10..266 {
            let owner = Recipient::OtherPlayer { id, generation: 1 };
            feed.push(owner, WarlockAction::WardApplied, Instant::now());
        }
        let queued = feed.snapshot(|_| true);
        assert_eq!(queued.len(), 256);
        feed.success(success(1), Some(ME), &world);
        assert_eq!(feed.snapshot(|_| true), queued);
        feed.clear();
        assert!(queued.iter().all(|e| !e.take()));
    }

    #[test]
    fn native_warlock_backlog_preserves_live_layers_until_confirmed_retirement() {
        let world = ClientWorld::new("Test");
        let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
        for drawn in [false, true] {
            let mut feed = Feed::default();
            apply_layers(&mut feed, peer, &world);
            let layers = feed.snapshot(|_| true);
            assert_eq!(layers.len(), 6);
            if drawn {
                assert!(layers.iter().all(|e| e.take()));
            }
            // No accepting frame while unrelated one-shot commands accumulate.
            feed.success(success(1), Some(ME), &world);
            let oldest = feed.snapshot(|o| o == ME);
            for serial in 2..=257 {
                feed.retain(|_| true);
                feed.success(success(serial), Some(ME), &world);
            }
            assert_eq!(feed.snapshot(|_| true).len(), 256);
            assert!(!oldest[0].take());
            assert_eq!(feed.snapshot(|o| o == peer), layers);
            assert!(layers.iter().all(|e| e.pending() != drawn));

            feed.state(&baseline(9, &[]), peer, &world);
            assert!(layers.iter().all(|e| !e.take()));
            let remaining = feed.snapshot(|o| o == peer);
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].action, WarlockAction::BlastRemoved);
            assert!(remaining[0].take());
            feed.retain(|_| true);
            assert!(feed.snapshot(|o| o == peer).is_empty());
        }
    }

    #[test]
    fn native_warlock_layers_require_live_edges_and_coalesce_stat_updates() {
        let world = ClientWorld::new("Test");
        for state in [198, 200, 202, 206, 208] {
            let on = StateMessage::On { unit_type: 0, unit_id: 8, state };
            let set = StateMessage::Set { unit_type: 0, unit_id: 8, state, stats: vec![] };
            let off = StateMessage::Off { unit_type: 0, unit_id: 8, state };
            for drawn in [false, true] {
                let mut feed = Feed::default();
                feed.state(&baseline(8, &[state]), ME, &world);
                feed.state(&baseline(8, &[]), ME, &world);
                feed.state(&StateMessage::On { unit_type: 1, unit_id: 8, state }, ME, &world);
                feed.state(&StateMessage::On { unit_type: 0, unit_id: 7, state }, ME, &world);
                assert!(feed.is_empty());

                feed.state(&on, ME, &world);
                let old = feed.snapshot(|_| true);
                assert_eq!(old.len(), 1);
                assert_eq!(old[0].action.applied_state(), Some(state));
                if drawn {
                    assert!(old[0].take());
                }
                feed.retain(|_| true);
                feed.state(&set, ME, &world);
                feed.state(&on, ME, &world);
                feed.state(&baseline(8, &[state]), ME, &world);
                assert_eq!(feed.snapshot(|_| true), old);
                assert_eq!(old[0].pending(), !drawn);

                feed.state(&off, ME, &world);
                assert!(!old[0].take());
                assert!(feed.is_empty());
                feed.state(&set, ME, &world);
                let next = feed.snapshot(|_| true);
                assert_ne!(old, next);
                assert!(next[0].pending());
                feed.state(&baseline(8, &[221]), ME, &world);
                assert!(feed.is_empty());
                assert!(!next[0].take());
            }
        }
    }

    #[test]
    fn native_warlock_consume_follows_the_player_even_without_a_target() {
        let world = ClientWorld::new("Test");
        let mut feed = Feed::default();
        let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
        let apply = |unit_type, unit_id| StateMessage::Set {
            unit_type,
            unit_id,
            state: 208,
            stats: vec![],
        };
        feed.success(WarlockSuccess { skill_id: 381, ..success(1) }, Some(ME), &world);
        feed.state(&apply(1, 22), Recipient::Monster { id: 22, spawn: 3 }, &world);
        feed.state(&baseline(8, &[208]), ME, &world);
        assert!(feed.is_empty());

        feed.state(&apply(0, 8), ME, &world);
        feed.state(&apply(0, 9), peer, &world);
        let claims = feed.snapshot(|_| true);
        assert_eq!(claims.len(), 2);
        assert!(claims.iter().all(|c| c.action == WarlockAction::ConsumeApplied));
        assert!(claims[0].take());
        feed.success(WarlockSuccess { skill_id: 381, target_spawn: None, ..success(2) }, Some(ME), &world);
        feed.state(&apply(0, 8), ME, &world);
        assert_eq!(feed.snapshot(|_| true), claims);

        feed.state(&baseline(8, &[206, 198]), ME, &world);
        assert_eq!(feed.snapshot(|_| true), claims[1..]);
        feed.retain(|owner| owner != peer);
        assert!(!claims[1].take());
        feed.state(&baseline(9, &[208]), Recipient::OtherPlayer { id: 9, generation: 2 }, &world);
        assert!(feed.is_empty());
    }

    #[test]
    fn native_warlock_layers_revoke_only_the_missing_owner_and_state() {
        let world = ClientWorld::new("Test");
        let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
        let next = Recipient::OtherPlayer { id: 9, generation: 2 };
        let mut feed = Feed::default();
        for owner in [ME, peer] {
            for state in [206, 198, 221] {
                feed.state(&StateMessage::On { unit_type: 0, unit_id: owner.unit().1, state }, owner, &world);
            }
        }
        let old = feed.snapshot(|_| true);
        assert_eq!(old.len(), 6);
        feed.state(&baseline(8, &[221, 198]), ME, &world);
        assert_eq!(feed.snapshot(|_| true), old[1..]);
        assert!(!old[0].take());
        feed.retain(|owner| owner != peer);
        assert!(old[3..].iter().all(|e| !e.take()));
        feed.state(&baseline(9, &[206, 198]), next, &world);
        assert_eq!(feed.snapshot(|_| true), old[1..3]);
        feed.state(&StateMessage::On { unit_type: 0, unit_id: 9, state: 206 }, next, &world);
        feed.state(&baseline(9, &[]), peer, &world);
        let fresh = feed.snapshot(|owner| owner == next);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].action, WarlockAction::WardApplied);
        feed.clear();
        assert!(!fresh[0].take());
        assert!(feed.is_empty());
    }

    #[test]
    fn native_warlock_baseline_retires_pending_and_claimed_starts_once() {
        let world = ClientWorld::new("Test");
        let on = StateMessage::On {
            unit_type: 0,
            unit_id: 8,
            state: 221,
        };
        let present = baseline(8, &[220, 221]);
        for drawn in [false, true] {
            let mut feed = Feed::default();
            feed.state(&present, ME, &world);
            feed.state(&baseline(8, &[]), ME, &world);
            assert!(feed.is_empty());

            feed.state(&on, ME, &world);
            let first_frame = feed.snapshot(|_| true);
            assert_eq!(first_frame.len(), 1);
            if drawn {
                assert!(first_frame[0].take());
            }
            feed.retain(|_| true);
            feed.state(&present, ME, &world);
            // Command equality requires the same shared claim, even after a draw.
            assert_eq!(feed.snapshot(|_| true), first_frame);
            assert_eq!(first_frame[0].pending(), !drawn);

            feed.state(&baseline(8, &[220]), ME, &world);
            assert!(!first_frame[0].take());
            let removal = feed.snapshot(|_| true);
            assert_eq!(removal.len(), 1);
            assert_eq!(removal[0].action, WarlockAction::BlastRemoved);
            feed.state(&baseline(8, &[]), ME, &world);
            feed.state(&present, ME, &world);
            assert_eq!(feed.snapshot(|_| true), removal);
            // A new edge can arrive before the removal reaches the renderer.
            feed.state(&on, ME, &world);
            let next_frame = feed.snapshot(|_| true);
            assert_eq!(next_frame.len(), 2);
            assert_eq!(next_frame[0], removal[0]);
            assert!(matches!(
                next_frame[1].action,
                WarlockAction::BlastApplied { .. }
            ));
            assert!(removal[0].take());
            assert!(!next_frame[0].take());
            assert!(next_frame[1].take());
            feed.retain(|_| true);
            assert_eq!(feed.snapshot(|_| true), next_frame[1..]);
            feed.state(&baseline(8, &[]), ME, &world);
            let final_frame = feed.snapshot(|_| true);
            assert_eq!(final_frame.len(), 1);
            assert_eq!(final_frame[0].action, WarlockAction::BlastRemoved);
            assert!(final_frame[0].take());
            feed.retain(|_| true);
            assert!(feed.is_empty());
        }
    }

    #[test]
    fn native_warlock_baseline_respects_owner_reuse_and_unrelated_commands() {
        let world = ClientWorld::new("Test");
        let set = StateMessage::Set {
            unit_type: 0,
            unit_id: 8,
            state: 221,
            stats: vec![],
        };
        for (old, next) in [
            (
                ME,
                Recipient::Local {
                    id: 8,
                    assignment: 2,
                },
            ),
            (
                Recipient::OtherPlayer {
                    id: 8,
                    generation: 1,
                },
                Recipient::OtherPlayer {
                    id: 8,
                    generation: 2,
                },
            ),
        ] {
            let mut feed = Feed::default();
            feed.state(&set, old, &world);
            let previous = feed.snapshot(|_| true);
            feed.retain(|o| o == next);
            assert!(!previous[0].take());
            feed.state(&baseline(8, &[221]), next, &world);
            assert!(feed.is_empty());

            feed.state(&set, next, &world);
            feed.success(success(1), Some(next), &world);
            let current = feed.snapshot(|_| true);
            feed.state(&baseline(8, &[]), old, &world);
            feed.state(&baseline(9, &[]), next, &world);
            assert_eq!(feed.snapshot(|_| true), current);
            feed.state(&baseline(8, &[]), next, &world);
            let retired = feed.snapshot(|_| true);
            assert_eq!(retired.len(), 2);
            assert_eq!(retired[0], current[1]);
            assert!(matches!(
                retired[0].action,
                WarlockAction::BindOpened { .. }
            ));
            assert_eq!(retired[1].owner, next);
            assert_eq!(retired[1].action, WarlockAction::BlastRemoved);
            assert!(!current[0].take());
            assert!(current[1].take());
            feed.retain(|_| false);
            assert!(feed.is_empty());
            assert!(!retired[1].take());
        }
    }

    #[test]
    fn native_warlock_blast_distinguishes_absent_ward_from_unknown_rank() {
        let on = StateMessage::On { unit_type: 0, unit_id: 8, state: 221 };
        let applied = |rank| WarlockAction::BlastApplied { psychic_ward_blvl: rank };
        let update = |skill, hard, bonus, remove| {
            WorldEvent::Skill(SkillPacket::Update { unit_type: 0, unit_id: 8, skill, hard, bonus, remove })
        };
        for new_character in [false, true] {
            let mut world = ClientWorld::new("Test");
            world.apply(&WorldEvent::PlayerAssigned {
                id: 8,
                class: 7,
                name: b"Test".to_vec(),
                position: Position { x: 20, y: 30 },
            });
            let mut feed = Feed::default();
            world.apply(&WorldEvent::Skill(SkillPacket::List { unit_id: 9, entries: vec![] }));
            feed.state(&on, ME, &world);
            assert_eq!(feed.pending[0].action, applied(None));

            if new_character {
                world.apply(&WorldEvent::LoadComplete);
            } else {
                world.apply(&WorldEvent::Skill(SkillPacket::List {
                    unit_id: 8,
                    entries: vec![SkillEntry { skill: 0, hard: 1 }],
                }));
            }
            assert!(world.skills.list_received());
            assert_eq!(world.skills.new_character(), new_character);
            // Blast's bonus says nothing about Ward. A baseline cannot rerank a prior application.
            world.apply(&update(384, 0, 2, false));
            feed.state(&baseline(8, &[221]), ME, &world);
            assert_eq!(feed.pending[0].action, applied(None));
            feed.state(&on, ME, &world);
            assert_eq!(feed.pending[0].action, applied(Some(0)));

            world.apply(&update(387, 3, 5, false));
            assert_eq!(feed.pending[0].action, applied(Some(0)));
            feed.state(&on, ME, &world);
            assert_eq!(feed.pending[0].action, applied(Some(3)));
            world.apply(&update(387, 0, 0, true));
            assert!(world.skills.skill(387).is_none());
            feed.state(&on, ME, &world);
            assert_eq!(feed.pending[0].action, applied(Some(0)));
        }
    }

    #[test]
    fn native_warlock_strict_self_edges_take_only_the_owners_known_hard_rank() {
        let mut world = ClientWorld::new("Test");
        world.apply(&WorldEvent::PlayerAssigned {
            id: 8,
            class: 7,
            name: b"Test".to_vec(),
            position: Position { x: 20, y: 30 },
        });
        let mut feed = Feed::default();
        for message in [
            StateMessage::All {
                unit_type: 0,
                unit_id: 8,
                states: vec![(221, None)],
            },
            StateMessage::On {
                unit_type: 1,
                unit_id: 8,
                state: 221,
            },
            StateMessage::On {
                unit_type: 0,
                unit_id: 7,
                state: 221,
            },
            StateMessage::On {
                unit_type: 0,
                unit_id: 8,
                state: 220,
            },
        ] {
            feed.state(&message, ME, &world);
        }
        assert!(feed.is_empty());
        let on = StateMessage::On {
            unit_type: 0,
            unit_id: 8,
            state: 221,
        };
        let applied = |r| WarlockAction::BlastApplied { psychic_ward_blvl: r };
        feed.state(&on, ME, &world);
        assert_eq!(feed.pending[0].action, applied(None));
        let entry = SkillEntry { skill: 387, hard: 4 };
        world.apply(&WorldEvent::Skill(SkillPacket::List {
            unit_id: 8,
            entries: vec![entry, entry],
        }));
        feed.state(&on, ME, &world);
        assert_eq!(feed.pending[0].action, applied(None));
        world.apply(&WorldEvent::Skill(SkillPacket::Update {
            unit_type: 0,
            unit_id: 8,
            skill: 387,
            hard: 4,
            bonus: 9,
            remove: false,
        }));
        let set = StateMessage::Set {
            unit_type: 0,
            unit_id: 8,
            state: 221,
            stats: vec![],
        };
        feed.state(&set, ME, &world);
        let receipt = feed.snapshot(|_| true);
        assert_eq!(receipt[0].action, applied(Some(4)));
        assert!(receipt[0].take());
        feed.retain(|_| true);
        assert_eq!(feed.snapshot(|_| true), receipt);
        assert!(!feed.pending[0].take());
        let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
        feed.state(
            &StateMessage::On {
                unit_type: 0,
                unit_id: 9,
                state: 221,
            },
            peer,
            &world,
        );
        assert_eq!(feed.pending[1].action, applied(None));
        feed.state(
            &StateMessage::Off {
                unit_type: 0,
                unit_id: 8,
                state: 221,
            },
            ME,
            &world,
        );
        assert_eq!(feed.snapshot(|o| o == ME)[0].action, WarlockAction::BlastRemoved);
        feed.state(&on, ME, &world);
        assert_eq!(feed.snapshot(|o| o == ME)[1].action, applied(Some(4)));
        world.apply(&WorldEvent::Skill(SkillPacket::List {
            unit_id: 8,
            entries: vec![SkillEntry { skill: 387, hard: 0 }],
        }));
        feed.state(&on, ME, &world);
        assert_eq!(feed.snapshot(|o| o == ME)[1].action, applied(Some(0)));
        feed.clear();
        assert!(feed.is_empty());
    }
}
