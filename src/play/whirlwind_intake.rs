use std::sync::atomic::{AtomicU64, Ordering};

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::movement::ServerMotion;
use d2_gs::monsters::MonsterPacket;
use d2_gs::party_roster::RosterPacket;
use d2_gs::skill_casts::{CastCommand, CastHand, CastRepeat, CastTarget};

use super::Network;
use super::movement::LifeState;
use super::owner_whirlwind::{Fact, OwnerScope, OwnerWhirlwind, ReassignKind, WrittenCast};
use super::whirlwind_sound::WhirlwindSound;
use crate::casts::CastGuard;
use crate::item_sounds::ItemSounds;
use crate::server_stats::ServerColumns;

pub(super) struct Intake {
    owner: OwnerWhirlwind,
    sound: WhirlwindSound,
    // ClientWorld can retain the local UID after its unit leaves.
    player_removed: bool,
    connection: u64,
    assignment: u64,
    ordinal: u64,
}

impl Intake {
    pub(super) fn new() -> Self {
        static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);
        Self {
            owner: OwnerWhirlwind::default(),
            sound: WhirlwindSound::default(),
            player_removed: false,
            connection: NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed),
            assignment: 0,
            ordinal: 0,
        }
    }

    fn deliver(
        &mut self, previous: Option<(OwnerScope, u64)>, receipt: Option<super::owner_whirlwind::Receipt>,
        now_ms: u64, sounds: &mut ItemSounds, feed: Option<&crate::casts::CastFeed>,
    ) {
        if let Some(r) = receipt {
            self.sound.observe(r, now_ms, sounds);
        }
        #[cfg(feature = "world")]
        if let Some(feed) = feed {
            use d2r_render::world_frame::whirlwind::Edge;
            let projected = receipt.and_then(|r| {
                let edge = match r.fact {
                    Fact::Admitted => Edge::Admit,
                    Fact::Retired | Fact::StateRemoved => Edge::Release,
                    _ => return None,
                };
                Some(((r.attempt.scope, r.attempt.written_at), r.ordinal, edge))
            });
            if let Some((write, at, edge)) = projected {
                feed.pose_edge(write, at, edge);
            } else if let Some(old) = previous.filter(|old| Some(*old) != self.owner.current_write()) {
                // Refusal or supersession can silently retire a pre-admission write.
                feed.pose_edge(old, self.ordinal, Edge::Release);
            }
        }
        #[cfg(not(feature = "world"))]
        let _ = (previous, feed);
    }

    fn bind(&mut self, scope: Option<OwnerScope>, now_ms: u64, sounds: &mut ItemSounds, feed: Option<&crate::casts::CastFeed>) {
        self.ordinal += 1;
        let previous = self.owner.current_write();
        #[cfg(feature = "world")]
        let previous_scope = self.owner.bound_scope();
        let receipt = self.owner.bind(self.ordinal, scope);
        self.deliver(previous, receipt, now_ms, sounds, feed);
        if scope.is_none() {
            self.sound.observe_state(false, now_ms, sounds);
        }
        #[cfg(feature = "world")]
        if previous_scope != self.owner.bound_scope() && let Some(feed) = feed {
            feed.set_pose_scope(self.owner.bound_scope());
        }
    }

    pub(super) fn observe_spin_state(&mut self, spinning: bool, now_ms: u64, sounds: &mut ItemSounds) {
        self.sound.observe_state(spinning, now_ms, sounds);
    }

    pub(super) fn observe_confirmed_stop(&mut self, sounds: &mut ItemSounds) {
        self.sound.observe_confirmed_stop(sounds);
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        self.whirlwind.bind(None, self.now_ms(), &mut self.sounds, self.cast_feed.as_ref());
    }
}

impl Network {
    fn whirlwind_scope(&self) -> Option<OwnerScope> {
        // Every class (including Chaos Runeword Assassin Whirlwind oskill 151), game type,
        // difficulty and rank (the earlier qualification held Classic Normal Barbarian only).
        if self.movement.ended || self.whirlwind.player_removed
            || self.movement.life != LifeState::Alive
            || !matches!(ServerColumns::from_env(), ServerColumns::Classic { .. })
        {
            return None;
        }
        let identity = self.pointer.identity()?;
        self.world.position?;
        self.world.hud.skill_owner?;
        Some(OwnerScope {
            connection: self.whirlwind.connection,
            world: u64::from(identity.seed) << 24 | u64::from(identity.area) << 8 | u64::from(identity.act),
            player: self.world.player_id?,
            assignment: self.whirlwind.assignment,
            placement: self.movement.placement_epoch,
        })
    }

    pub(super) fn whirlwind_written(&mut self, skill: u16, command: CastCommand) -> Option<(OwnerScope, u64)> {
        let now_ms = self.now_ms();
        let scope = self.whirlwind_scope();
        self.whirlwind.bind(scope, now_ms, &mut self.sounds, self.cast_feed.as_ref());
        let scope = scope?;
        let selected_hand = |hand: CastHand| match hand {
            CastHand::Left => self.world.hud.left_skill,
            CastHand::Right => self.world.hud.right_skill,
        };
        let cast = match (skill, command.hand, command.repeat, command.target, self.world.position) {
            // Either hand at any rank (oskills too); a held repeat during the spin is the same action.
            (skill, hand, repeat, CastTarget::Point { x, y }, Some(origin))
                if holds_spin(&self.casts, skill, selected_hand(hand)) =>
            {
                if repeat == CastRepeat::Held && self.whirlwind.owner.current_write().is_some() {
                    return self.whirlwind.owner.current_write().filter(|&(s, _)| s == scope);
                }
                WrittenCast::PointWhirlwind { skill, origin, aim: Position { x, y } }
            }
            // Aim at the monster's position. A target in melee reach gets a plain attack. Server state
            // still confirms the spin. `D2R_WHIRLWIND_UNIT=0` limits ownership to point casts.
            (skill, hand, repeat, CastTarget::Unit { unit_type: 1, unit_id }, Some(origin))
                if whirlwind_unit_on()
                    && holds_spin(&self.casts, skill, selected_hand(hand)) =>
            {
                if repeat == CastRepeat::Held && self.whirlwind.owner.current_write().is_some() {
                    return self.whirlwind.owner.current_write().filter(|&(s, _)| s == scope);
                }
                // The same rule as the drawn travel ([`Self::whirlwind_unit_aim`]).
                match self.whirlwind_unit_aim(unit_id, self.now_ms()) {
                    Some(aim) => WrittenCast::PointWhirlwind { skill, origin, aim },
                    None => WrittenCast::Other,
                }
            }
            _ => WrittenCast::Other,
        };
        self.whirlwind.ordinal += 1;
        #[cfg(all(test, windows, any(feature = "world", feature = "private-whirlwind-owner-fixture")))]
        if matches!(cast, WrittenCast::PointWhirlwind { .. }) {
            super::whirlwind_grouped::written(scope, self.whirlwind.ordinal);
        }
        let previous = self.whirlwind.owner.current_write();
        let receipt = self.whirlwind.owner.written(scope, self.whirlwind.ordinal, cast);
        self.whirlwind.deliver(previous, receipt, now_ms, &mut self.sounds, self.cast_feed.as_ref());
        self.whirlwind.owner.current_write().filter(|&key| key == (scope, self.whirlwind.ordinal))
    }

    // Called synchronously after world reduction, before this same event enters movement.
    pub(super) fn bind_whirlwind_event(&mut self, event: &WorldEvent) -> Option<OwnerScope> {
        let player = self.world.player_id;
        match event {
            WorldEvent::PlayerAssigned { id, name, .. } if Some(*id) == player => {
                let name = name.split(|&b| b == 0).next().unwrap_or_default();
                self.whirlwind.player_removed = !name.eq_ignore_ascii_case(self.world.character().as_bytes());
                if !self.whirlwind.player_removed {
                    self.whirlwind.assignment += 1;
                }
            }
            WorldEvent::Monster(MonsterPacket::Removed { unit })
                if unit.unit_type == 0 && Some(unit.id.0) == player => self.whirlwind.player_removed = true,
            WorldEvent::Roster(RosterPacket::Left { player: id })
                if Some(*id) == player => self.whirlwind.player_removed = true,
            _ => {}
        }
        let scope = match event {
            WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete |
            WorldEvent::Motion(ServerMotion::Terminated) => None,
            _ => self.whirlwind_scope(),
        };
        let now_ms = self.now_ms();
        self.whirlwind.bind(scope, now_ms, &mut self.sounds, self.cast_feed.as_ref());
        scope
    }

    // Movement and pointer reduction can invalidate an otherwise eligible event.
    pub(super) fn revalidate_whirlwind(&mut self, before: Option<OwnerScope>) {
        if before.is_some() && self.whirlwind_scope() != before {
            let now_ms = self.now_ms();
            self.whirlwind.bind(None, now_ms, &mut self.sounds, self.cast_feed.as_ref());
        }
    }

    pub(super) fn whirlwind_point(&mut self, scope: Option<OwnerScope>, event: &WorldEvent) -> Option<Position> {
        let local_confirmed_stop = confirms_local_stop(&self.casts, self.world.player_id, event);
        let Some(scope) = scope else {
            if local_confirmed_stop {
                self.whirlwind.observe_confirmed_stop(&mut self.sounds);
            }
            return None;
        };
        let now_ms = self.now_ms();
        self.whirlwind.ordinal += 1;
        let previous = self.whirlwind.owner.current_write();
        let receipt = self.whirlwind.owner.observe(
            scope, self.whirlwind.ordinal, event, self.world.position, ReassignKind::Unclassified,
            |stat| self.world.resistance.send_width(stat),
        );
        self.whirlwind.deliver(previous, receipt, now_ms, &mut self.sounds, self.cast_feed.as_ref());
        if local_confirmed_stop && receipt.is_none() && self.whirlwind.owner.current_write().is_none() {
            // Unowned / state-only spins have no active owner attempt, so retire their voice directly.
            self.whirlwind.observe_confirmed_stop(&mut self.sounds);
        }
        match receipt?.fact {
            Fact::ConfirmedPoint { point, changed: true } => Some(point),
            _ => None,
        }
    }
}

#[cfg(all(test, windows, any(feature = "world", feature = "private-whirlwind-owner-fixture")))]
impl Network {
    pub(super) fn replay_whirlwind_receipt_for_fixture(&mut self, r: super::owner_whirlwind::Receipt) {
        let now_ms = self.now_ms();
        self.whirlwind.sound.observe(r, now_ms, &mut self.sounds);
    }
}

impl Network {
    /// Where a Whirlwind written at the monster `unit_id` spins to, for the spin owner and for the
    /// drawn travel alike: the monster's sub-tile; None when the monster is in melee reach of the hero (the plain
    /// attack) or not known.
    ///
    /// - The hero is the drawn one (the lane's predicted point), else the last own point of the server: after a
    ///   walk that point is stale, the server sends no echo of own steps.
    /// - The monster is where the lane's server units have it now (a walk to a sent point followed), else the last
    ///   point the server sent. A chase without a destination point can still leave the estimate stale.
    /// - The reach is the equipped weapon's `rangeadder` + 1 ([`Self::melee_reach`]), else
    ///   `approach::MELEE_REACH`.
    pub(super) fn whirlwind_unit_aim(&self, unit_id: u32, now: u64) -> Option<Position> {
        let m = self.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id))?;
        let found = self.movement.units.find(unit_id, now);
        let unit = found.map_or(m.position, |(p, _)| Position { x: p[0], y: p[1] });
        let hero = self
            .movement
            .predicted(now)
            .map(|h| Position { x: h[0].round().clamp(0., 65_535.) as u16, y: h[1].round().clamp(0., 65_535.) as u16 })
            .or(self.world.position)?;
        let size = found.map(|(_, size)| size).or(m.class.size_x).unwrap_or(2);
        let reach = self.melee_reach().unwrap_or(super::approach::MELEE_REACH);
        // Check for a clear line with mask 0x804.
        let (dx, dy) = (i32::from(unit.x) - i32::from(hero.x), i32::from(unit.y) - i32::from(hero.y));
        let touches = crate::monster_motion::unit_range(dx, dy, size, super::approach::PLAYER_SIZE) <= 0;
        let in_reach = unit_in_melee_reach(hero, unit, size, reach)
            && (touches || self.movement.line_hit([hero.x, hero.y], [unit.x, unit.y], size, false, None).is_none());
        (!in_reach).then_some(unit)
    }
}

/// The pressed skill is a Whirlwind and the pressing hand has it selected.
fn holds_spin(casts: &CastGuard, skill: u16, selected: Option<u16>) -> bool {
    casts.is_whirlwind(skill) && selected == Some(skill)
}

/// The hero's death, or the server's stop of the hero's own Whirlwind.
fn confirms_local_stop(casts: &CastGuard, player: Option<u32>, event: &WorldEvent) -> bool {
    match event {
        WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::QueueSkillStop(stop)) => {
            stop.unit_type == 0 && Some(stop.unit_id) == player && casts.is_whirlwind(stop.skill)
        }
        WorldEvent::Vitals { life: 0, .. } => true,
        _ => false,
    }
}

/// `D2R_WHIRLWIND_UNIT=0` owns point Whirlwinds only, as before.
pub(super) fn whirlwind_unit_on() -> bool {
    std::env::var("D2R_WHIRLWIND_UNIT").map_or(true, |v| v.trim() != "0")
}

/// Default melee reach between the hero (size 2) and a monster of monstats2 `SizeX`.
pub(super) fn unit_in_melee(hero: Position, unit: Position, size: i32) -> bool {
    unit_in_melee_reach(hero, unit, size, super::approach::MELEE_REACH)
}

/// Compare unit distance with weapon `rangeadder` + 1. For a positive distance within reach,
/// the caller also checks for a clear line (mask 0x804).
pub(super) fn unit_in_melee_reach(hero: Position, unit: Position, size: i32, reach: i32) -> bool {
    let (dx, dy) = (i32::from(unit.x) - i32::from(hero.x), i32::from(unit.y) - i32::from(hero.y));
    crate::monster_motion::unit_range(dx, dy, size, super::approach::PLAYER_SIZE) <= reach
}

#[cfg(test)]
mod unit_whirlwind_tests {
    use super::*;

    #[test]
    fn a_unit_whirlwind_out_of_melee_range_is_owned() {
        let hero = Position { x: 100, y: 100 };
        // adjacent small and normal monsters: a plain attack, no spin owned
        assert!(unit_in_melee(hero, Position { x: 101, y: 100 }, 1));
        assert!(unit_in_melee(hero, Position { x: 102, y: 101 }, 2));
        // a monster six subtiles away: the spin goes to it
        assert!(!unit_in_melee(hero, Position { x: 106, y: 100 }, 2));
        assert!(!unit_in_melee(hero, Position { x: 100, y: 107 }, 3));
    }

    #[test]
    fn the_melee_reach_takes_the_weapon_range() {
        let hero = Position { x: 5271, y: 6069 };
        // At unit distance zero, expect a plain attack.
        assert!(unit_in_melee_reach(hero, Position { x: 5269, y: 6068 }, 2, 1));
        // The offset (4, 0) has the range 2: out of reach with `rangeadder` 0, in reach with 1.
        assert!(!unit_in_melee_reach(hero, Position { x: 5267, y: 6069 }, 2, 1));
        assert!(unit_in_melee_reach(hero, Position { x: 5267, y: 6069 }, 2, 2));
    }
}

#[cfg(test)]
mod data_driven_whirlwind_tests {
    use super::*;
    use crate::casts::SkillCosts;

    const CUSTOM_DO: u16 = 27;
    const CUSTOM_STOP: u16 = 724;

    fn guard() -> CastGuard {
        let mut t = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tsrvdofunc\tsrvstopfunc\n");
        for id in 0..=CUSTOM_STOP {
            let (do_func, stop_func) = match id { CUSTOM_DO => ("76", ""), CUSTOM_STOP => ("", "1"), _ => ("", "") };
            t.push_str(&format!("s{id}\t{id}\t1\t0\t0\t0\t0\t0\t0\t{do_func}\t{stop_func}\n"));
        }
        CastGuard::new(Some(SkillCosts::parse(&t).unwrap()))
    }

    fn stop(unit_type: u8, unit: u32, skill: u16) -> WorldEvent {
        let mut packet = vec![0xa5, unit_type];
        packet.extend(unit.to_le_bytes());
        packet.extend(skill.to_le_bytes());
        d2_gs::d2gs::decode_world_typed(&packet).unwrap().unwrap().0
    }

    #[test]
    fn a_custom_whirlwind_row_is_held_by_the_hand_that_selected_it() {
        let casts = guard();
        for skill in [CUSTOM_DO, CUSTOM_STOP] {
            assert!(holds_spin(&casts, skill, Some(skill)));
            assert!(!holds_spin(&casts, skill, Some(1)) && !holds_spin(&casts, skill, None));
        }
        assert!(!holds_spin(&casts, 151, Some(151)), "a repurposed row 151 is not a Whirlwind");
    }

    #[test]
    fn the_stop_of_a_custom_whirlwind_is_recognized_for_the_hero_only() {
        let casts = guard();
        for skill in [CUSTOM_DO, CUSTOM_STOP] {
            assert!(confirms_local_stop(&casts, Some(5), &stop(0, 5, skill)));
            assert!(!confirms_local_stop(&casts, Some(5), &stop(0, 6, skill)));
            assert!(!confirms_local_stop(&casts, Some(5), &stop(1, 5, skill)));
        }
        assert!(!confirms_local_stop(&casts, Some(5), &stop(0, 5, 151)));
    }
}
