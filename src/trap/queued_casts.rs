use super::*;
use crate::play::movement::others::OthersTracker;
use d2_gs::monsters::UnitRef;

const CASTER: u32 = 81;
const TARGET: u32 = 82;
const PLAYER: (Option<u32>, Option<Position>) = (Some(1), Some(Position { x: 90, y: 120 }));

fn unit(id: ServerUnitId) -> Option<(Option<&'static str>, Position)> {
    match id.0 {
        CASTER => Some((Some("act3hire"), Position { x: 80, y: 100 })),
        TARGET => Some((Some("fallen1"), Position { x: 84, y: 103 })),
        _ => None,
    }
}

fn on(queued: bool, skill: u16, target_type: u8, target_id: u32) -> WorldEvent {
    WorldEvent::Cast(CastPacket::OnUnit {
        queued,
        unit_type: UNIT_MONSTER,
        unit_id: CASTER,
        skill,
        level: 2,
        target_type,
        target_id,
        item_effect: 0,
    })
}

fn at(queued: bool, skill: u16, x: u16, y: u16) -> WorldEvent {
    WorldEvent::Cast(CastPacket::AtPoint {
        queued,
        unit_type: UNIT_MONSTER,
        unit_id: CASTER,
        skill: u32::from(skill),
        level: 2,
        x,
        y,
        item_effect: 1,
    })
}

fn wolf(target: Option<u32>, aim_delta: Option<[f32; 2]>) -> Option<MonsterProjectileFact> {
    Some(MonsterProjectileFact {
        monster: CASTER,
        monstats: "act3hire".into(),
        kind: MonsterProjectileKind::SkillCast {
            skill: 47,
            level: 2,
        },
        target,
        aim_delta,
    })
}

fn assign_peer(others: &mut OthersTracker, position: Position) {
    let event = WorldEvent::PlayerAssigned {
        id: TARGET,
        class: 1,
        name: b"Peer".to_vec(),
        position,
    };
    others.observe(&event, PLAYER.0, false, &|_| None, 0);
}

#[test]
fn item_effects_use_the_confirmed_peer_point_in_the_player_namespace() {
    let mut others = OthersTracker::default();
    assign_peer(&mut others, Position { x: 82, y: 102 });
    let movement = WorldEvent::Movement {
        unit_type: 0,
        id: TARGET,
        origin: Position { x: 85, y: 99 },
        target: Position { x: 120, y: 140 },
        mode: 1,
    };
    others.observe(&movement, PLAYER.0, false, &|_| None, 1);
    // With no class velocity the drawn unit is already at the destination.
    assert_eq!(others.units[&TARGET].at(1.0), [120.0, 140.0]);
    let projectile = |event| {
        monster_projectile_fact(&event, unit, projectile_player(&event, PLAYER, &others))
    };
    assert_eq!(
        projectile(on(true, 47, 0, TARGET)),
        wolf(None, Some([5.0, -1.0]))
    );
    assert_eq!(
        projectile(on(true, 47, 0, 1)),
        wolf(None, Some([10.0, 20.0]))
    );
    assert_eq!(
        projectile(on(true, 47, UNIT_MONSTER, TARGET)),
        wolf(Some(TARGET), Some([4.0, 3.0]))
    );
    assert_eq!(projectile(on(true, 47, 2, TARGET)), None);
    assert_eq!(projectile(on(false, 47, 0, TARGET)), wolf(None, None));
    assert_eq!(projectile(at(true, 47, 0, 99)), None);

    let event = on(true, 306, 0, TARGET);
    let sentry = |id| {
        (id == ServerUnitId(CASTER))
            .then_some((Some("chargeboltsentry"), Position { x: 80, y: 100 }))
    };
    let player = projectile_player(&event, PLAYER, &others);
    let fact = trap_fact(&event, sentry, player).unwrap();
    assert_eq!((fact.target, fact.aim_delta), (None, Some([5.0, -1.0])));
    assert_eq!(monster_cast_overlay_fact(&event), None);
}

#[test]
fn peer_removal_and_new_generation_only_affect_subsequent_item_effects() {
    let mut others = OthersTracker::default();
    let event = on(true, 47, 0, TARGET);
    let projectile = |others: &OthersTracker| {
        monster_projectile_fact(&event, unit, projectile_player(&event, PLAYER, others))
    };
    assert_eq!(projectile(&others), None);
    assign_peer(&mut others, Position { x: 81, y: 102 });
    let first = projectile(&others);
    let generation = others.units[&TARGET].generation;
    let removal = |unit_type| {
        WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef {
                unit_type,
                id: ServerUnitId(TARGET),
            },
        })
    };
    others.observe(&removal(UNIT_MONSTER), PLAYER.0, false, &|_| None, 1);
    assert_eq!(projectile(&others), first);
    others.observe(&removal(0), PLAYER.0, false, &|_| None, 2);
    assert_eq!(projectile(&others), None);
    assign_peer(&mut others, Position { x: 75, y: 104 });
    assert_ne!(others.units[&TARGET].generation, generation);
    assert_eq!(projectile(&others), wolf(None, Some([-5.0, 4.0])));
    assert_eq!(first, wolf(None, Some([1.0, 2.0])));
    let left = WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player: TARGET });
    others.observe(&left, PLAYER.0, false, &|_| None, 3);
    assert_eq!(projectile(&others), None);
    assign_peer(&mut others, Position { x: 90, y: 121 });
    others.observe(&WorldEvent::UnloadComplete, PLAYER.0, false, &|_| None, 4);
    assert_eq!(projectile(&others), None);
}

#[test]
fn remote_hireling_item_effects_and_following_ordinary_casts_are_independent() {
    // The observer knows the hireling body, with no owner or equipment records.
    for queued in [true, false] {
        let targeted = on(queued, 47, UNIT_MONSTER, TARGET);
        let point = at(queued, 47, 95, 98);
        assert_eq!(
            monster_projectile_fact(&targeted, unit, PLAYER),
            wolf(Some(TARGET), Some([4.0, 3.0]))
        );
        assert_eq!(
            monster_projectile_fact(&point, unit, PLAYER),
            wolf(None, Some([15.0, -2.0]))
        );
        for event in [targeted, point] {
            assert_eq!(
                monster_cast_overlay_fact(&event),
                (!queued).then_some((CASTER, 47))
            );
            assert_eq!(trap_fact(&event, unit, PLAYER), None);
        }
    }
}

#[test]
fn unresolved_item_targets_cannot_launch_along_facing_or_block_an_ordinary_cast() {
    let projectile =
        |queued, kind, id| monster_projectile_fact(&on(queued, 47, kind, id), unit, PLAYER);
    let missing = TARGET + 1;
    assert_eq!(projectile(true, UNIT_MONSTER, missing), None);
    assert_eq!(
        projectile(false, UNIT_MONSTER, missing),
        wolf(Some(missing), None)
    );
    assert_eq!(
        projectile(false, UNIT_MONSTER, TARGET),
        wolf(Some(TARGET), Some([4.0, 3.0]))
    );
    assert_eq!(projectile(true, 0, 1), wolf(None, Some([10.0, 20.0])));
    assert_eq!(
        monster_projectile_fact(&on(true, 47, 0, 1), unit, (Some(1), None)),
        None
    );
    // A player with a matching numeric monster ID cannot resolve through the monster registry.
    assert_eq!(projectile(true, 0, TARGET), None);
    assert_eq!(projectile(false, 0, TARGET), wolf(None, None));
}

#[test]
fn only_item_casts_require_both_point_coordinates() {
    for (x, y) in [(0, 95), (80, 0)] {
        assert_eq!(
            monster_projectile_fact(&at(true, 47, x, y), unit, PLAYER),
            None
        );
        let delta = [f32::from(x) - 80.0, f32::from(y) - 100.0];
        assert_eq!(
            monster_projectile_fact(&at(false, 47, x, y), unit, PLAYER),
            wolf(None, Some(delta))
        );
    }
    assert_eq!(
        monster_projectile_fact(&at(true, 47, 0, 0), unit, PLAYER),
        None
    );
    assert_eq!(
        monster_projectile_fact(&at(false, 47, 0, 0), unit, PLAYER),
        wolf(None, None)
    );
    assert_eq!(
        monster_projectile_fact(&at(false, 47, 80, 95), unit, PLAYER),
        wolf(None, Some([0.0, -5.0]))
    );
}

#[test]
fn sentry_and_skeleton_mage_use_the_same_item_target_checks() {
    for (class, skill) in [("chargeboltsentry", 306), ("necromage", 338)] {
        let lookup = |id| {
            if id == ServerUnitId(CASTER) {
                Some((Some(class), Position { x: 80, y: 100 }))
            } else {
                unit(id)
            }
        };
        let fact = |event| {
            assert_eq!(monster_projectile_fact(&event, lookup, PLAYER), None);
            trap_fact(&event, lookup, PLAYER)
        };
        assert_eq!(fact(on(true, skill, UNIT_MONSTER, TARGET + 1)), None);
        assert_eq!(fact(at(true, skill, 100, 0)), None);
        for queued in [true, false] {
            assert_eq!(
                fact(on(queued, skill, UNIT_MONSTER, TARGET))
                    .unwrap()
                    .target,
                Some(TARGET)
            );
            assert_eq!(
                fact(at(queued, skill, 95, 98)).unwrap().aim_delta,
                Some([15.0, -2.0])
            );
        }
    }
}

#[test]
fn player_casts_never_borrow_a_hireling_with_the_same_id() {
    for queued in [true, false] {
        for mut event in [on(queued, 47, UNIT_MONSTER, TARGET), at(queued, 47, 95, 98)] {
            match &mut event {
                WorldEvent::Cast(
                    CastPacket::OnUnit { unit_type, .. } | CastPacket::AtPoint { unit_type, .. },
                ) => *unit_type = 0,
                _ => unreachable!(),
            }
            assert_eq!(monster_projectile_fact(&event, unit, PLAYER), None);
            assert_eq!(trap_fact(&event, unit, PLAYER), None);
        }
    }
}
