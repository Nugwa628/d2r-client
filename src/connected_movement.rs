//! Local walk requests use the same placement that drives the world camera.

use crate::world::ClientWorld;
use crate::world_feed::WorldIdentity;
use d2_gs::d2gs::{Command, Position};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfirmedHero {
    pub world: WorldIdentity,
    pub player: u32,
    pub class: u8,
    pub position: Position,
    pub local_reassign: u64,
}

impl ConfirmedHero {
    pub fn read(world: &ClientWorld, identity: Option<WorldIdentity>) -> Option<Self> {
        Some(Self {
            world: identity?,
            player: world.player_id?,
            class: world.hud.class?,
            position: world.position?,
            local_reassign: world.local_reassign,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorldWalk {
    pub world: WorldIdentity,
    pub player: u32,
    pub destination: Position,
}

impl WorldWalk {
    pub fn from_ground(hero: ConfirmedHero, destination: Position) -> Self {
        Self { world: hero.world, player: hero.player, destination }
    }

    pub fn command(self, hero: Option<ConfirmedHero>) -> Option<Command> {
        let hero = hero?;
        (self.world == hero.world && self.player == hero.player && self.destination != hero.position)
            .then_some(Command::Walk(self.destination))
    }
}

/// Last local pose handed to this world. Only a server reassign that moves
/// the same actor breaks particle continuity. Walking and redraws do not.
#[derive(Default)]
pub struct HeroContinuity(Option<((u32, u64), u64, [f32; 2])>);

impl HeroContinuity {
    pub fn update(&mut self, owner: Option<(u32, u64)>, pose: Option<(u64, [f32; 2])>) -> bool {
        let previous = self.0;
        self.0 = owner.zip(pose).map(|(owner, (seq, at))| (owner, seq, at));
        matches!((previous, self.0), (Some((a, old, from)), Some((b, new, to)))
            if a == b && old != new && from != to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_local_reassignment_that_moves_the_drawn_owner_breaks_continuity() {
        use d2_gs::d2gs::WorldEvent;
        let mut world = ClientWorld::new("Armor");
        world.player_id = Some(5);
        world.hud.class = Some(1);
        let zone = Some(WorldIdentity { act: 0, area: 2, seed: 19 });
        let owner = Some((5, 1));
        let mut trail = HeroContinuity::default();
        let sample = |world: &ClientWorld, x| {
            let hero = ConfirmedHero::read(world, zone).unwrap();
            Some((hero.local_reassign, [x, 0.0]))
        };
        let place = |unit_type, id, x| WorldEvent::Position { unit_type, id, position: Position { x, y: 5010 } };
        world.apply(&place(0, 5, 5000));
        assert!(!trail.update(owner, sample(&world, 0.0)));
        world.apply(&place(0, 6, 5050));
        world.apply(&place(1, 5, 5050));
        assert!(!trail.update(owner, sample(&world, 1.0)), "ordinary movement");
        world.apply(&place(0, 5, 5000));
        assert!(!trail.update(owner, sample(&world, 1.0)), "stationary reassign");
        world.apply(&place(0, 5, 5010));
        world.apply(&place(0, 5, 5020));
        assert!(trail.update(owner, sample(&world, 86.0)), "coalesced jumps");
        assert!(!trail.update(owner, sample(&world, 87.0)), "already delivered");
        world.apply(&place(0, 5, 5030));
        assert!(!trail.update(Some((5, 2)), sample(&world, 99.0)), "new assignment");
        assert!(!trail.update(None, None));
        assert!(!trail.update(owner, sample(&world, 0.0)));
    }

    #[test]
    fn ground_walk_is_a_server_request_and_rechecks_the_local_player() {
        let hero = ConfirmedHero {
            local_reassign: 0,
            world: WorldIdentity { act: 0, area: 1, seed: 19 },
            player: 5,
            class: 1,
            position: Position { x: 4420, y: 5620 },
        };
        let dest = Position { x: 4537, y: 5657 };
        let walk = WorldWalk::from_ground(hero, dest);
        let mut wire = Vec::new();
        walk.command(Some(hero)).unwrap().write(&mut wire).unwrap();
        assert_eq!(wire, [0x01, 0xb9, 0x11, 0x19, 0x16]);
        assert_eq!(walk.command(None), None);
        assert_eq!(walk.command(Some(ConfirmedHero { player: 6, ..hero })), None);
        assert_eq!(walk.command(Some(ConfirmedHero { position: dest, ..hero })), None);
        let next_world = WorldIdentity { act: 1, area: 40, ..hero.world };
        assert_eq!(walk.command(Some(ConfirmedHero { world: next_world, ..hero })), None);
    }
}
