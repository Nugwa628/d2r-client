//! Player item-effect casts (`0x99` / `0x9A`, `item_effect != 0`) for `WorldFrameHost::item_cast`.
use super::CastFeed;
use crate::play::movement::{MovementLane, others::OtherLife};
use d2_gs::d2gs::WorldEvent;
use d2_gs::skill_casts::CastPacket;
use d2r_render::world_frame::ItemCast;
use d2r_render::world_frame::unit_overlay::StagedOverlayOwner;

/// `player(id)`: a shown player's owner and act subtile; `monster(id)`: a monster's act subtile.
/// None for ordinary casts, monster casters, and a caster or unit target that is not known.
fn item_cast(
    event: &WorldEvent,
    player: impl Fn(u32) -> Option<(StagedOverlayOwner, [f32; 2])>,
    monster: impl Fn(u32) -> Option<[f32; 2]>,
) -> Option<ItemCast> {
    let WorldEvent::Cast(packet) = event else { return None };
    let (unit_id, skill, level, target) = match *packet {
        CastPacket::OnUnit { unit_type: 0, unit_id, skill, level, target_type, target_id, item_effect, .. } if item_effect != 0 => {
            let at = match target_type {
                0 => player(target_id)?.1,
                1 => monster(target_id)?,
                _ => return None,
            };
            (unit_id, u32::from(skill), level, Some(at))
        }
        CastPacket::AtPoint { unit_type: 0, unit_id, skill, level, x, y, item_effect, .. } if item_effect != 0 => {
            (unit_id, skill, level, (x != 0 || y != 0).then(|| [f32::from(x), f32::from(y)]))
        }
        _ => return None,
    };
    let (caster, origin) = player(unit_id)?;
    Some(ItemCast {
        caster,
        skill,
        level: u32::from(level),
        origin_xz: crate::world_feed::ground_hd(origin),
        target_xz: crate::world_feed::ground_hd(target.unwrap_or(origin)),
    })
}

impl CastFeed {
    pub fn observe_item_cast(&self, event: &WorldEvent, world: &crate::world::ClientWorld, movement: &MovementLane, now: u64) {
        let point = |p: d2_gs::d2gs::Position| [f32::from(p.x), f32::from(p.y)];
        let player = |id| {
            if world.player_id == Some(id) {
                let at = movement.predicted(now).or_else(|| world.position.map(point))?;
                return Some((StagedOverlayOwner::Local(id), at));
            }
            let u = movement.players.units.get(&id).filter(|u| u.corpse_of.is_none() && u.life != OtherLife::Dead)?;
            Some((StagedOverlayOwner::Other { id, generation: u.generation }, u.at(now as f64)))
        };
        let monster = |id| {
            movement.units.find(id, now).map(|([x, y], _)| [f32::from(x), f32::from(y)])
                .or_else(|| world.monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|m| point(m.position)))
        };
        if let Some(cast) = item_cast(event, player, monster) {
            self.lock().item_casts.push(cast);
        }
    }

    /// Window: hands each queued item-effect cast to `present`, oldest first.
    pub fn drain_item_casts(&self, present: impl FnMut(ItemCast)) {
        let casts = std::mem::take(&mut self.lock().item_casts);
        casts.into_iter().for_each(present);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_feed::ground_hd;

    const ME: u32 = 1;
    const PEER: u32 = 2;
    const OTHER: StagedOverlayOwner = StagedOverlayOwner::Other { id: PEER, generation: 3 };

    fn player(id: u32) -> Option<(StagedOverlayOwner, [f32; 2])> {
        match id {
            ME => Some((StagedOverlayOwner::Local(ME), [10., 20.])),
            PEER => Some((OTHER, [30., 40.])),
            _ => None,
        }
    }

    fn route(event: CastPacket) -> Option<ItemCast> {
        item_cast(&WorldEvent::Cast(event), player, |id| (id == 9).then_some([50., 60.]))
    }

    fn on(queued: bool, unit_type: u8, unit_id: u32, target_type: u8, target_id: u32, item_effect: u16) -> CastPacket {
        CastPacket::OnUnit { queued, unit_type, unit_id, skill: 44, level: 7, target_type, target_id, item_effect }
    }

    fn at(queued: bool, unit_id: u32, x: u16, y: u16, item_effect: u16) -> CastPacket {
        CastPacket::AtPoint { queued, unit_type: 0, unit_id, skill: 48, level: 5, x, y, item_effect }
    }

    fn cast(caster: StagedOverlayOwner, skill: u32, level: u32, origin: [f32; 2], target: [f32; 2]) -> Option<ItemCast> {
        Some(ItemCast { caster, skill, level, origin_xz: ground_hd(origin), target_xz: ground_hd(target) })
    }

    #[test]
    fn local_item_effects_route_to_item_cast() {
        let me = StagedOverlayOwner::Local(ME);
        assert_eq!(route(on(true, 0, ME, 1, 9, 1)), cast(me, 44, 7, [10., 20.], [50., 60.]));
        assert_eq!(route(on(true, 0, ME, 0, ME, 1)), cast(me, 44, 7, [10., 20.], [10., 20.]));
        assert_eq!(route(at(true, ME, 70, 80, 1)), cast(me, 48, 5, [10., 20.], [70., 80.]));
        assert_eq!(route(at(true, ME, 0, 0, 1)), cast(me, 48, 5, [10., 20.], [10., 20.]));
    }

    #[test]
    fn remote_item_effects_route_to_item_cast() {
        assert_eq!(route(on(true, 0, PEER, 0, ME, 1)), cast(OTHER, 44, 7, [30., 40.], [10., 20.]));
        assert_eq!(route(at(true, PEER, 70, 80, 1)), cast(OTHER, 48, 5, [30., 40.], [70., 80.]));
        assert_eq!(route(at(false, PEER, 70, 80, 1)), cast(OTHER, 48, 5, [30., 40.], [70., 80.]));
    }

    #[test]
    fn ordinary_monster_and_unresolved_casts_stay_off_the_item_path() {
        for queued in [false, true] {
            assert_eq!(route(on(queued, 0, ME, 1, 9, 0)), None);
            assert_eq!(route(at(queued, PEER, 70, 80, 0)), None);
        }
        assert_eq!(route(on(true, 1, 9, 0, ME, 1)), None, "a monster caster");
        assert_eq!(route(on(true, 0, 99, 1, 9, 1)), None, "an unknown caster");
        assert_eq!(route(on(true, 0, ME, 1, 99, 1)), None, "an unknown target");
        assert_eq!(route(on(true, 0, ME, 2, 9, 1)), None, "an object target");
    }

    #[test]
    fn the_feed_takes_local_and_remote_item_casts_once() {
        let feed = CastFeed::default();
        let mut world = crate::world::ClientWorld::new("Hero");
        world.player_id = Some(ME);
        world.position = Some(d2_gs::d2gs::Position { x: 10, y: 20 });
        let mut movement = MovementLane::new(None, false, false);
        movement.players.observe(
            &WorldEvent::PlayerAssigned { id: PEER, class: 1, name: b"Peer".to_vec(), position: d2_gs::d2gs::Position { x: 30, y: 40 } },
            Some(ME), false, &|_| None, 0,
        );
        for packet in [at(true, ME, 70, 80, 1), at(true, PEER, 70, 80, 1), at(true, ME, 70, 80, 0)] {
            feed.observe_item_cast(&WorldEvent::Cast(packet), &world, &movement, 0);
        }
        let mut seen = Vec::new();
        feed.drain_item_casts(|c| seen.push((c.caster, c.origin_xz, c.target_xz)));
        let generation = movement.players.units[&PEER].generation;
        assert_eq!(seen, [
            (StagedOverlayOwner::Local(ME), ground_hd([10., 20.]), ground_hd([70., 80.])),
            (StagedOverlayOwner::Other { id: PEER, generation }, ground_hd([30., 40.]), ground_hd([70., 80.])),
        ]);
        assert!(feed.take().1.is_empty(), "no ordinary cast was queued");
        feed.drain_item_casts(|c| panic!("presented twice: {c:?}"));
    }
}
