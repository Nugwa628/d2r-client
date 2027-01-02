use super::*;
use d2_gs::d2gs::decode_world_typed;
use d2_gs::d2gs_messages::ServerMessage;
use d2_gs::party_roster::RosterPacket;

const SORC: ClassVelocity = ClassVelocity { walk: 6, run: 9 };

fn sorc(_: u8) -> Option<ClassVelocity> {
    Some(SORC)
}

#[cfg(feature = "world")]
#[test]
fn bind_demon_pending_aim_ends_with_the_target_assignment() {
    use d2_gs::monsters::{MonsterPacket, UNIT_MONSTER};
    use d2r_render::world_frame::OtherPlayerPose;

    let mut t = OthersTracker::default();
    let observe =
        |t: &mut OthersTracker, event, ms| t.observe(&event, Some(8), false, &|_| None, ms);
    for (id, name) in [(8, "Local"), (9, "Other")] {
        observe(
            &mut t,
            WorldEvent::PlayerAssigned {
                id,
                name: name.as_bytes().to_vec(),
                class: 7,
                position: at(12, 36),
            },
            0,
        );
    }
    let bind = |unit_id, queued| {
        WorldEvent::Cast(CastPacket::OnUnit {
            queued,
            unit_type: 0,
            unit_id,
            skill: 382,
            level: 1,
            target_type: UNIT_MONSTER,
            target_id: 77,
            item_effect: 0,
        })
    };
    let remove = |unit_type, id| {
        WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef {
                unit_type,
                id: ServerUnitId(id),
            },
        })
    };
    let start = std::time::Instant::now();
    let items = LiveItems::new(None);
    let sample = |t: &mut OthersTracker, ms| {
        let v = t.publish(&items, false);
        let players = v.players(start, start + std::time::Duration::from_millis(ms));
        assert_eq!(players.len(), 1);
        assert_eq!((players[0].id, players[0].class), (9, 7));
        players[0].pose
    };
    observe(&mut t, bind(8, false), 1);
    observe(&mut t, bind(9, true), 2);
    assert!(matches!(sample(&mut t, 3), OtherPlayerPose::Loco(_)));

    observe(&mut t, bind(9, false), 4);
    t.resolve_cast_targets(&|_, _| None);
    assert_eq!(
        t.units[&9].cast.unwrap().target_unit,
        Some((UNIT_MONSTER, 77))
    );
    observe(&mut t, remove(0, 77), 5);
    observe(&mut t, remove(UNIT_MONSTER, 78), 6);
    assert_eq!(
        t.units[&9].cast.unwrap().target_unit,
        Some((UNIT_MONSTER, 77))
    );
    observe(&mut t, remove(UNIT_MONSTER, 77), 7);
    let replacement = [18., 34.];
    let lookup = |kind, id| (kind == UNIT_MONSTER && id == 77).then_some(replacement);
    t.resolve_cast_targets(&lookup);
    assert!(
        matches!(
            sample(&mut t, 8),
            OtherPlayerPose::Cast {
                skill: 382,
                serial: 1,
                target_hd: None,
                ..
            }
        ),
        "an old Bind Demon cast acquired a removed target's replacement"
    );
    assert_eq!(t.units[&9].cast.unwrap().target_unit, None);

    // A new cast may use that ID. Removing it later cannot rewrite an observed aim.
    observe(&mut t, bind(9, false), 9);
    t.resolve_cast_targets(&lookup);
    observe(&mut t, remove(UNIT_MONSTER, 77), 10);
    t.resolve_cast_targets(&|_, _| Some([20., 38.]));
    assert!(matches!(sample(&mut t, 11), OtherPlayerPose::Cast {
        skill: 382, serial: 2, target_hd: Some(p), ..
    } if p==crate::world_feed::ground_hd(replacement)));
    observe(
        &mut t,
        WorldEvent::Position {
            unit_type: 0,
            id: 9,
            position: at(12, 36),
        },
        12,
    );
    assert!(matches!(sample(&mut t, 13), OtherPlayerPose::Loco(_)));
    observe(&mut t, remove(0, 9), 14);
    observe(&mut t, bind(9, false), 15);
    assert!(t.publish(&items, false).at(16.).is_empty());
}

#[cfg(feature = "world")]
#[test]
fn peer_abyss_and_chains_missing_aim_is_distinct_from_a_cast_point() {
    use d2_gs::monsters::{MonsterPacket, UNIT_MONSTER};
    use d2r_render::world_frame::OtherPlayerPose;

    for skill in [399, 402] {
        let mut t = OthersTracker::default();
        let observe = |t: &mut OthersTracker, event, ms| {
            t.observe(&event, Some(8), false, &|_| None, ms);
        };
        observe(&mut t, WorldEvent::PlayerAssigned {
            id: 9, name: b"Other".to_vec(), class: 7, position: at(12, 36),
        }, 0);
        let cast = || WorldEvent::Cast(CastPacket::OnUnit {
            queued: false, unit_type: 0, unit_id: 9, skill, level: 1,
            target_type: UNIT_MONSTER, target_id: 77, item_effect: 0,
        });
        let start = std::time::Instant::now();
        let items = crate::live_items::LiveItems::new(None);
        let pose = |t: &mut OthersTracker, ms| {
            let frame = t.publish(&items, false);
            let players = frame.players(start, start + std::time::Duration::from_millis(ms));
            assert_eq!(players.len(), 1);
            let OtherPlayerPose::Cast { skill: observed, serial, target_hd, .. } = players[0].pose
                else { panic!("missing cast pose") };
            assert_eq!(observed, u32::from(skill));
            (serial, target_hd)
        };
        observe(&mut t, cast(), 1);
        t.resolve_cast_targets(&|_, _| None);
        assert_eq!(pose(&mut t, 2), (1, None));
        observe(&mut t, WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(77) },
        }), 3);
        let lookup = |kind, id| (kind == UNIT_MONSTER && id == 77).then_some([17., 38.]);
        t.resolve_cast_targets(&lookup);
        assert_eq!(pose(&mut t, 4), (1, None));
        observe(&mut t, cast(), 5);
        t.resolve_cast_targets(&lookup);
        assert_eq!(pose(&mut t, 6), (2, Some(crate::world_feed::ground_hd([17., 38.]))));
    }
}

fn at(x: u16, y: u16) -> Position {
    Position { x, y }
}

/// Decode the selected session's frames as typed events.
fn session(name: &str) -> Vec<(u64, WorldEvent)> {
    let text = d2_gs::fixtures::D2GS_LIVE_PLAYER_STATS;
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            (f.next()? == name).then_some(())?;
            let tick: u64 = f.next()?.parse().ok()?;
            let hex = f.next()?;
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            let (event, len) = decode_world_typed(&bytes).unwrap().unwrap();
            assert_eq!(len, bytes.len(), "{l}");
            Some((tick, event))
        })
        .collect()
}

/// These sessions have one player handshake (0x0B) and one roster join (0x5B) for its id.
/// Read both before replay because the initial assignment (0x59) precedes the handshake.
fn fixture_local_name(events: &[(u64, WorldEvent)]) -> Option<&[u8]> {
    let mut handshakes = events.iter().filter_map(|(_, event)| match event {
        WorldEvent::Message(ServerMessage::GameHandshake(m)) if m.unit_type == 0 => Some(m.unit_id),
        _ => None,
    });
    let id = handshakes.next()?;
    if handshakes.next().is_some() {
        return None;
    }
    let mut joins = events.iter().filter_map(|(_, event)| match event {
        WorldEvent::Roster(RosterPacket::Join(join)) => Some(join),
        _ => None,
    });
    let mut local = joins.clone().filter(|join| join.player == id);
    let name = local.next()?.name.as_slice();
    if name.is_empty() || local.next().is_some() || joins.any(|join| join.player != id && join.name.eq_ignore_ascii_case(name)) {
        return None;
    }
    Some(name)
}

#[test]
fn fixture_local_name_rejects_ambiguous_roles() {
    let mut events = session("duoB15");
    events.extend(session("duoA15").into_iter().filter(|(_, e)| matches!(e, WorldEvent::Message(ServerMessage::GameHandshake(_)))));
    assert!(fixture_local_name(&events).is_none());

    let mut events = session("duoB15");
    let mut joins = events.iter_mut().filter_map(|(_, event)| match event {
        WorldEvent::Roster(RosterPacket::Join(join)) => Some(join),
        _ => None,
    });
    joins.next().unwrap().name = b"Same".to_vec();
    joins.next().unwrap().name = b"SAME".to_vec();
    assert!(fixture_local_name(&events).is_none());
}

/// Feeds a session as the network loop does: `player` follows the world's rule (any 0x59 of the local name sets it).
fn feed(name: &str) -> OthersTracker {
    let events = session(name);
    let local = fixture_local_name(&events).unwrap_or_else(|| panic!("{name}: missing or ambiguous local player"));
    let mut t = OthersTracker::default();
    let mut player = None;
    for (tick, e) in &events {
        if let WorldEvent::PlayerAssigned { id, name, .. } = e {
            if trimmed(name).eq_ignore_ascii_case(local) {
                player = Some(*id);
            }
        }
        t.observe(e, player, false, &sorc, *tick);
    }
    t
}

#[test]
fn the_live_duo_tracks_the_other_player_and_its_corpse() {
    let a = feed("duoA15");
    assert_eq!(a.units.keys().copied().collect::<Vec<_>>(), [2, 3], "A sees B (2) and B's corpse (3), not itself");
    let b = &a.units[&2];
    assert_eq!((b.class, b.generation, b.life, b.corpse_of, b.velocity_percent), (3, 2, OtherLife::Alive, None, Some(100)));
    assert_eq!(b.path.to, [f32::from(0x1330u16), f32::from(0x1380u16)], "the second 0x59 places B");
    let c = &a.units[&3];
    assert_eq!((c.class, c.life, c.corpse_of, c.velocity_percent), (3, OtherLife::Dead, Some(2), None));
    assert_eq!(c.path.from, b.path.from, "the corpse lies at B's point");
    // B's client: A (1) and B's own corpse (3; the local corpse rule), never B itself.
    let b_side = feed("duoB15");
    assert_eq!(b_side.units.keys().copied().collect::<Vec<_>>(), [1, 3]);
    assert_eq!(b_side.units[&3].corpse_of, Some(2));
    assert_eq!(b_side.units[&1].velocity_percent, Some(100));
    // The 0x20 base attackrate (stat 68) of the other player, kept like its velocity
    assert_eq!((b.attack_rate_base, c.attack_rate_base, b_side.units[&1].attack_rate_base), (Some(100), None, Some(100)));
}

#[test]
fn the_local_player_corpses_are_corpses_even_when_the_world_id_moves() {
    // uber22: one player dying four times; each corpse 0x59 has the local name and a new id.
    let t = feed("uber22");
    assert_eq!(t.units.keys().copied().collect::<Vec<_>>(), [2, 3, 4]);
    assert!(t.units.values().all(|u| u.corpse_of == Some(1) && u.life == OtherLife::Dead));
    assert_eq!(t.units[&2].generation, 2, "the resent 0x59 of corpse 2 is a new generation");
}

#[test]
fn paths_travel_at_the_class_speed_and_stop_at_the_server_target() {
    let mut t = OthersTracker::default();
    let me = 1;
    t.observe(&WorldEvent::PlayerAssigned { id: me, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(me), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Other".to_vec(), class: 1, position: at(100, 100) }, Some(me), false, &sorc, 0);
    assert!(!t.units.contains_key(&me));
    let r0 = t.revision;
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(110, 100), mode: 0x01 }, Some(me), false, &sorc, 1000);
    assert!(t.revision > r0);
    let u = t.units[&2].clone();
    let walk = u.travel.unwrap();
    assert_eq!(walk.locomotion, Locomotion::Walk);
    assert!((walk.subtiles_per_second - 6. * 256. / 4096. * 25.).abs() < 1e-4);
    let view = OthersView { units: vec![(u.clone(), vec![])], in_town: false, ..Default::default() };
    // half way after 10 / 2 / 9.375 s; never past the target; standing once there
    let half = 1000. + 5. / walk.subtiles_per_second as f64 * 1000.;
    let p = view.at(half)[0].3;
    assert!((p[0] - 105.).abs() < 1e-2 && p[1] == 100.);
    assert!(matches!(view.at(half)[0].4, OtherPose::Travel(m) if m.locomotion == Locomotion::Walk && m.rate == 1.));
    let end = view.at(1e7)[0];
    assert_eq!((end.3, end.4), ([110., 100.], OtherPose::Standing));
    // a run is faster; in town a walk is TownWalk
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(120, 100), mode: 0x17 }, Some(me), true, &sorc, 2000);
    let run = t.units[&2].travel.unwrap();
    assert_eq!(run.locomotion, Locomotion::Run);
    assert!(run.subtiles_per_second > walk.subtiles_per_second);
    assert!(t.units[&2].path.from[0] > 100. && t.units[&2].path.from[0] < 110., "continues from the drawn point");
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(90, 100), mode: 0x01 }, Some(me), true, &sorc, 2000);
    assert_eq!(t.units[&2].travel.unwrap().locomotion, Locomotion::TownWalk);
    // an 0x16 point within the classic 15 keeps the drawn path; beyond it the path continues from the server point
    let before = t.units[&2].path;
    t.observe(&WorldEvent::Motion(ServerMotion::UnitUpdates(vec![d2_gs::movement::UnitUpdate { unit_type: 0, unit_id: 2, position: at(95, 100) }])), Some(me), true, &sorc, 2500);
    assert_eq!(t.units[&2].path, before, "drawn 104.7, server 95: within 15");
    t.observe(&WorldEvent::Motion(ServerMotion::UnitUpdates(vec![d2_gs::movement::UnitUpdate { unit_type: 0, unit_id: 2, position: at(120, 100) }])), Some(me), true, &sorc, 2500);
    assert_eq!((t.units[&2].path.from, t.units[&2].path.to), ([120., 100.], [90., 100.]), "beyond 15: from the server point");
    // a 0x0F origin far from the drawn point puts the unit there first
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(140, 100), target: at(150, 100), mode: 0x01 }, Some(me), true, &sorc, 2500);
    assert_eq!(t.units[&2].path.from, [140., 100.]);
    // 0x15 places at once; 0x0A removes
    t.observe(&WorldEvent::Position { unit_type: 0, id: 2, position: at(50, 60) }, Some(me), true, &sorc, 2600);
    assert_eq!((t.units[&2].path.from, t.units[&2].path.to, t.units[&2].travel), ([50., 60.], [50., 60.], None));
    t.observe(&WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit: d2_gs::monsters::UnitRef { unit_type: 0, id: d2_gs::monsters::ServerUnitId(2) } }), Some(me), true, &sorc, 2700);
    assert!(t.units.is_empty());
}

#[cfg(feature = "world")]
#[test]
fn bind_demon_unsampled_cast_cannot_survive_the_casters_death() {
    use d2_gs::monsters::UNIT_MONSTER;
    use d2r_render::world_frame::OtherPlayerPose;

    let mode = |hit_class| CastPacket::PlayerHit {
        unit_type: 0, unit_id: 9, hit_class, x: 100, y: 120, hit_type: 0,
        life: if hit_class == 7 { 100 } else { 0 },
    };
    let bind = || CastPacket::OnUnit {
        queued: false, unit_type: 0, unit_id: 9, skill: 382, level: 1,
        target_type: UNIT_MONSTER, target_id: 77, item_effect: 0,
    };
    let start = std::time::Instant::now();
    let items = crate::live_items::LiveItems::new(None);
    let sample = |t: &mut OthersTracker, ms| {
        let v = t.publish(&items, false);
        let players = v.players(start, start + std::time::Duration::from_millis(ms));
        assert_eq!(players.len(), 1);
        players[0].pose
    };
    let lookup = |kind, id| (kind == UNIT_MONSTER && id == 77).then_some([103., 121.]);
    let observe = |t: &mut OthersTracker, packet, ms| {
        t.observe(&WorldEvent::Cast(packet), Some(8), false, &sorc, ms);
    };
    for edge in [
        mode(8), mode(9),
        CastPacket::UnitHit { unit_type: 0, unit_id: 9, message: 0, hit_class: 0, life: 0 },
    ] {
        let mut t = OthersTracker::default();
        t.observe(&WorldEvent::PlayerAssigned {
            id: 9, name: b"Peer".to_vec(), class: 7, position: at(100, 120),
        }, Some(8), false, &sorc, 0);
        observe(&mut t, bind(), 10);
        t.resolve_cast_targets(&|_, _| None);
        observe(&mut t, edge, 100);
        assert!(matches!(sample(&mut t, 110), OtherPlayerPose::Death | OtherPlayerPose::Dead));

        // A position now available cannot belong to a pending cast from the previous life.
        t.resolve_cast_targets(&lookup);
        observe(&mut t, mode(7), 1200);
        assert!(matches!(sample(&mut t, 1201), OtherPlayerPose::Loco(_)),
                "pre-death Bind Demon was replayed on the live peer");
        assert!(t.units[&9].cast.is_none());

        // Preserve the short-cast latch when only a neutral stop follows a new cast.
        observe(&mut t, bind(), 1300);
        t.resolve_cast_targets(&lookup);
        observe(&mut t, mode(7), 1300);
        assert!(matches!(sample(&mut t, 1400), OtherPlayerPose::Cast {
            skill: 382, serial: 2, target_hd: Some(p), ..
        } if p == crate::world_feed::ground_hd([103., 121.])));
        assert!(matches!(sample(&mut t, 1401), OtherPlayerPose::Loco(_)));
    }
}

#[cfg(feature = "world")]
#[test]
fn peer_cast_history_outlives_the_pose_and_pending_aim() {
    use d2_gs::monsters::UNIT_MONSTER;
    use d2r_render::world_frame::OtherPlayerPose;

    let start = std::time::Instant::now();
    let items = crate::live_items::LiveItems::new(None);
    let sample = |t: &mut OthersTracker, ms| {
        t.publish(&items, false).players(start, start + std::time::Duration::from_millis(ms))[0].pose
    };
    let observe = |t: &mut OthersTracker, packet, ms| {
        t.observe(&WorldEvent::Cast(packet), Some(8), false, &sorc, ms);
    };
    let neutral = || CastPacket::PlayerHit {
        unit_type: 0, unit_id: 9, hit_class: 7, x: 100, y: 120, hit_type: 0, life: 100,
    };
    for (class, skill) in [(7, 390u16), (7, 399), (7, 402), (1, 36)] {
        for pending in [false, true] {
            let mut t = OthersTracker::default();
            t.observe(&WorldEvent::PlayerAssigned {
                id: 9, name: b"Peer".to_vec(), class, position: at(100, 120),
            }, Some(8), false, &sorc, 0);
            let point = |queued| CastPacket::AtPoint {
                queued, unit_type: 0, unit_id: 9, skill: u32::from(skill), level: 1,
                x: 103, y: 121, item_effect: 0,
            };
            let cast = if pending {
                CastPacket::OnUnit {
                    queued: false, unit_type: 0, unit_id: 9, skill, level: 1,
                    target_type: UNIT_MONSTER, target_id: 77, item_effect: 0,
                }
            } else {
                point(false)
            };
            observe(&mut t, cast, 10);
            // No frame sampled this serial before death.
            observe(&mut t, CastPacket::UnitHit {
                unit_type: 0, unit_id: 9, message: 0, hit_class: 0, life: 0,
            }, 100);
            assert!(matches!(sample(&mut t, 110), OtherPlayerPose::Death));
            observe(&mut t, point(true), 120);
            t.resolve_cast_targets(&|_, _| panic!("sampled a previous life's pending aim"));
            observe(&mut t, neutral(), 1200);
            t.resolve_cast_targets(&|_, _| panic!("rebound a previous life's pending aim"));
            let history = t.units[&9].cast.unwrap();
            assert_eq!((history.serial, history.skill), (1, u32::from(skill)));
            assert_eq!(history.target, (!pending).then_some([103., 121.]));
            assert!(history.target_unit.is_none());
            assert!(matches!(sample(&mut t, 1201), OtherPlayerPose::Loco(_)), "replayed skill {skill}");
            observe(&mut t, point(false), 1300);
            observe(&mut t, neutral(), 1300);
            assert!(matches!(sample(&mut t, 1400), OtherPlayerPose::Cast { serial: 2, .. }));
            assert!(matches!(sample(&mut t, 1401), OtherPlayerPose::Loco(_)));
        }
    }
}

#[test]
fn death_plays_then_holds_dead_and_a_new_mode_revives() {
    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Other".to_vec(), class: 1, position: at(10, 10) }, Some(1), false, &sorc, 0);
    let hit = |code| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 2, hit_class: code, x: 10, y: 10, hit_type: 0, life: 0 });
    t.observe(&hit(0x08), Some(1), false, &sorc, 1000);
    let v = OthersView { units: vec![(t.units[&2].clone(), vec![])], in_town: false, ..Default::default() };
    assert_eq!(v.at(1500.)[0].4, OtherPose::Death);
    assert_eq!(v.at(1000. + DEATH_HOLD_MS as f64)[0].4, OtherPose::Dead);
    t.observe(&hit(0x09), Some(1), false, &sorc, 1200);
    assert_eq!(t.units[&2].life, OtherLife::Dead);
    t.observe(&hit(0x07), Some(1), false, &sorc, 9000);
    assert_eq!(t.units[&2].life, OtherLife::Alive);
    // a 0x74 assign makes a unit a corpse; a corpse ignores mode codes
    t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"Third".to_vec(), class: 2, position: at(5, 5) }, Some(1), false, &sorc, 9000);
    t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: false, assign: true, owner: 2, corpse: 7 }), Some(1), false, &sorc, 9000);
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 7, origin: at(5, 5), target: at(9, 9), mode: 0x01 }, Some(1), false, &sorc, 9100);
    assert_eq!((t.units[&7].corpse_of, t.units[&7].life, t.units[&7].travel), (Some(2), OtherLife::Dead, None));
}

#[test]
fn publish_is_one_arc_per_change() {
    let mut t = OthersTracker::default();
    let items = LiveItems::new(None);
    let a = t.publish(&items, false);
    assert!(Arc::ptr_eq(&a, &t.publish(&items, false)));
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Other".to_vec(), class: 1, position: at(10, 10) }, None, false, &sorc, 0);
    let b = t.publish(&items, false);
    assert!(!Arc::ptr_eq(&a, &b) && b.units.len() == 1);
    assert!(!Arc::ptr_eq(&b, &t.publish(&items, true)));
}

#[test]
fn worn_item_frw_speeds_up_another_player_from_its_drawn_point() {
    use crate::live_items::LiveItems;
    use crate::resistance_feed::ResistanceFeed;
    use crate::world::ClientWorld;
    use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMSTATCOST, ITEMTYPES, ItemCatalog};
    use d2_gs::d2gs::decode_world;
    use d2_items::items::{ItemAction, ItemFlags};

    // Synthetic frame using the durability fixture's layout. A magic Cap worn by unit
    // (0, 7) with item_fastermovevelocity 20; installed itemstatcost columns.
    struct Tables;
    impl CatalogFiles for Tables {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            let data = match path {
                ARMOR => "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tnodurability\tdurability\nCap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t12\n",
                ITEMTYPES => "Code\tEquiv1\tEquiv2\nhelm\tarmo\t\narmo\t\t\n",
                ITEMSTATCOST => "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
                    armorclass\t31\t11\t10\t\t0\t\t\t\t\n\
                    durability\t72\t9\t0\t\t0\t\t\t\t\n\
                    maxdurability\t73\t8\t0\t\t0\t\t\t\t\n\
                    item_fastermovevelocity\t96\t7\t0\t\t0\t\t\t\t\n\
                    item_indesctructible\t152\t1\t0\t\t0\t\t\t\t\n\
                    item_numsockets\t194\t4\t0\t\t0\t\t\t\t\n",
                _ => return Err(path.to_owned()),
            };
            Ok(data.as_bytes().to_vec())
        }
        fn contains(&self, _: &str) -> bool {
            false
        }
    }
    const ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                       velocitypercent\t67\t1\t10\t\t0\t\t\t\t\t\t\n\
                       item_fastermovevelocity\t96\t0\t7\t\t0\t\t\t\t\t\t\n";
    fn pack(fields: &[(u32, usize)]) -> Vec<u8> {
        let bits: Vec<bool> = fields.iter().flat_map(|&(v, n)| (0..n).map(move |i| v >> i & 1 == 1)).collect();
        let mut stream = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            stream[i / 8] |= u8::from(*b) << (i % 8);
        }
        stream
    }
    const ITEM: u32 = 45;
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    let bits = pack(&[
        (flags, 32), (101, 10), (1, 3), (1, 4), (0, 4), (0, 4), (0, 3),
        (u32::from_le_bytes(*b"cap "), 32), (0, 3), (25, 7), (4, 4), (0, 1), (0, 1),
        (0, 22), (13, 11), (12, 8), (12, 9), (96, 9), (20, 7), (511, 9),
    ]);
    let mut frame = vec![0x9d, ItemAction::Equip.raw(), (13 + bits.len()) as u8, 0];
    frame.extend(ITEM.to_le_bytes());
    frame.push(0);
    frame.extend(7u32.to_le_bytes());
    frame.extend(bits);

    let mut world = ClientWorld::new("fixture");
    // The synthetic frame is written with the authored columns; the session's 1.14d overlay
    // (`ServerColumns::from_env`, derived from the host's classic archives) does not apply to it.
    world.items = LiveItems::with_server_columns(Some(Arc::new(ItemCatalog::load(&Tables, "enUS"))), &crate::server_stats::ServerColumns::Installed);
    world.items.set_player(5);
    let feed = ResistanceFeed::parse(ISC).unwrap();
    assert!(feed.unit_item_totals(&world.items, 7).is_empty(), "nothing worn yet");

    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 5, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(5), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"Other".to_vec(), class: 1, position: at(100, 100) }, Some(5), false, &sorc, 0);
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 7, origin: at(100, 100), target: at(140, 100), mode: 0x17 }, Some(5), false, &sorc, 0);
    let base = t.units[&7].travel.unwrap();
    let speeds = |world: &ClientWorld, t: &mut OthersTracker, now| {
        t.set_item_speeds((world.items.revision(), 0), &|id, _| ItemSpeed::of(&feed.unit_item_totals(&world.items, id)), &sorc, now)
    };
    speeds(&world, &mut t, 500);
    assert_eq!(t.units[&7].item_speed, ItemSpeed::default());
    assert_eq!(t.units[&7].travel, Some(base), "no items: the base run");

    let (event, consumed) = decode_world(&frame).unwrap().unwrap();
    assert_eq!(consumed, frame.len());
    world.apply(&event);
    assert_eq!(feed.unit_item_totals(&world.items, 7), vec![(96, 20)]);
    assert!(feed.unit_item_totals(&world.items, 5).is_empty(), "the local player wears none of it");
    let before = t.units[&7].at(1000.);
    let r = t.revision;
    speeds(&world, &mut t, 1000);
    let u = t.units[&7].clone();
    assert_eq!(u.item_speed, ItemSpeed { frw: 20, ..ItemSpeed::default() });
    assert!(t.revision > r);
    let fast = u.travel.unwrap();
    assert_eq!(fast.locomotion, Locomotion::Run);
    // FRW' = 150 * 20 / (150 + 20) = 17 on top of the run's velocity percent (100 + the run bonus)
    assert_eq!(base.velocity_percent, 150);
    assert_eq!(fast.velocity_percent, 167);
    assert!((fast.subtiles_per_second / base.subtiles_per_second - 167. / 150.).abs() < 1e-3);
    assert_eq!((u.path.from, u.path.since_ms, u.path.to), (before, 1000, [140., 100.]), "continues from the drawn point");
    // unchanged items and units: no recompute, no bump
    let r = t.revision;
    speeds(&world, &mut t, 1500);
    assert_eq!(t.revision, r);
}

/// 0x4D at a point and 0x4C on a unit (another player, the local player, a monster the world resolves): the unit
/// stops at its drawn point and holds the cast pose (a new serial per cast) until a later move; queued 0x99 is not a
/// cast pose; a corpse never casts.
#[test]
fn other_players_casts_stop_the_unit_and_hold_the_cast_pose() {
    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Other".to_vec(), class: 1, position: at(100, 100) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 3, name: b"Third".to_vec(), class: 3, position: at(130, 100) }, Some(1), false, &sorc, 0);
    t.local_point = Some([90., 95.]);
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(120, 100), mode: 0x17 }, Some(1), false, &sorc, 1000);
    let at_point = |skill: u32, queued: bool| WorldEvent::Cast(CastPacket::AtPoint { queued, unit_type: 0, unit_id: 2, skill, level: 1, x: 110, y: 130, item_effect: 0 });
    t.observe(&at_point(36, false), Some(1), false, &sorc, 1500);
    let u = &t.units[&2];
    let drawn = u.path.from;
    assert!(drawn[0] > 100. && drawn[0] < 120. && u.path.to == drawn && u.travel.is_none(), "stopped at the drawn point {drawn:?}");
    let c = u.cast.unwrap();
    assert_eq!((c.skill, c.serial, c.target, c.target_unit), (36, 1, Some([110., 130.]), None));
    let view = |t: &OthersTracker| OthersView { units: vec![(t.units[&2].clone(), vec![])], in_town: false, ..Default::default() };
    assert_eq!(view(&t).at(2000.)[0].4, OtherPose::Cast(c), "the pose holds after the packet");
    // on a unit: another player, the local player, a monster resolved by the world
    let on = |target_type: u8, target_id: u32| WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id: 2, skill: 38, level: 1, target_type, target_id, item_effect: 0 });
    t.observe(&on(0, 3), Some(1), false, &sorc, 2100);
    assert_eq!(t.units[&2].cast.map(|c| (c.serial, c.target)), Some((2, Some([130., 100.]))));
    t.observe(&on(0, 1), Some(1), false, &sorc, 2200);
    assert_eq!(t.units[&2].cast.map(|c| (c.serial, c.target)), Some((3, Some([90., 95.]))), "the local player's point");
    t.observe(&on(1, 77), Some(1), false, &sorc, 2300);
    assert_eq!(t.units[&2].cast.map(|c| (c.target, c.target_unit)), Some((None, Some((1, 77)))));
    t.resolve_cast_targets(&|kind, id| (kind == 1 && id == 77).then_some([140., 140.]));
    assert_eq!(t.units[&2].cast.map(|c| (c.serial, c.target, c.target_unit)), Some((4, Some([140., 140.]), None)));
    // queued 0x9A: no new cast
    t.observe(&at_point(36, true), Some(1), false, &sorc, 2400);
    assert_eq!(t.units[&2].cast.unwrap().serial, 4);
    // a later move ends the cast pose
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(110, 100), target: at(120, 100), mode: 0x17 }, Some(1), false, &sorc, 3000);
    assert!(matches!(view(&t).at(3100.)[0].4, OtherPose::Travel(_)));
    assert!(matches!(view(&t).at(60_000.)[0].4, OtherPose::Standing), "after the move: standing, not the old cast");
    // a dead unit does not cast
    let hit = WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 2, hit_class: 0x08, x: 120, y: 100, hit_type: 0, life: 0 });
    t.observe(&hit, Some(1), false, &sorc, 61_000);
    t.observe(&at_point(36, false), Some(1), false, &sorc, 61_100);
    assert_eq!(t.units[&2].cast.unwrap().serial, 4);
}

#[cfg(feature = "world")]
#[test]
fn mirrored_peer_can_publish_before_its_monster_point() {
    use d2r_render::world_frame::OtherPlayerPose;
    let mut t = OthersTracker::default();
    let observe = |t: &mut OthersTracker, event, ms| t.observe(&event, Some(8), false, &|_| None, ms);
    observe(&mut t, WorldEvent::PlayerAssigned {
        id: 9, name: b"Peer".to_vec(), class: 7, position: at(12, 36),
    }, 0);
    observe(&mut t, WorldEvent::Cast(CastPacket::OnUnit {
        queued: false, unit_type: 0, unit_id: 9, skill: 392, level: 15,
        target_type: 1, target_id: 77, item_effect: 0,
    }), 10);
    let items = crate::live_items::LiveItems::new(None);
    let start = std::time::Instant::now();
    let aim = |t: &mut OthersTracker, ms| {
        let view = t.publish(&items, false);
        let players = view.players(start, start + std::time::Duration::from_millis(ms));
        let [peer] = players.as_slice() else { panic!("expected one peer") };
        assert_eq!((peer.id, peer.generation), (9, 1));
        let OtherPlayerPose::Cast { skill: 392, serial: 1, level: Some(15), target_hd, .. } = peer.pose
            else { panic!("lost cast identity") };
        target_hd
    };
    t.resolve_cast_targets(&|_, _| None);
    assert_eq!(aim(&mut t, 20), None);
    t.resolve_cast_targets(&|kind, id| (kind == 1 && id == 77).then_some([14., 40.]));
    assert_eq!(aim(&mut t, 60), Some(crate::world_feed::ground_hd([14., 40.])));
}

#[cfg(feature = "world")]
#[test]
fn mirrored_blades_level_stays_with_its_peer_assignment_and_cast() {
    use d2r_render::world_frame::OtherPlayerPose;
    let mut t = OthersTracker::default();
    let observe = |t: &mut OthersTracker, event, ms| t.observe(&event, Some(8), false, &|_| None, ms);
    let assign = || WorldEvent::PlayerAssigned {
        id: 9, name: b"Peer".to_vec(), class: 7, position: at(12, 36),
    };
    let packet = |cast: CastPacket| {
        let bytes = cast.encode();
        let (parsed, used) = d2_gs::skill_casts::parse_cast(&bytes).unwrap();
        assert_eq!(used, bytes.len());
        WorldEvent::Cast(parsed)
    };
    let point = |queued, level| packet(CastPacket::AtPoint {
        queued, unit_type: 0, unit_id: 9, skill: 392, level, x: 40, y: 36, item_effect: 0,
    });
    let items = crate::live_items::LiveItems::new(None);
    let start = std::time::Instant::now();
    let cast = |view: &OthersView| {
        let drawn = view.players(start, start + std::time::Duration::from_millis(80));
        let [peer] = drawn.as_slice() else { panic!("expected one peer") };
        assert_eq!(peer.id, 9);
        match peer.pose {
            OtherPlayerPose::Cast { skill: 392, serial, level, .. } => Some((peer.generation, serial, level)),
            _ => None,
        }
    };
    observe(&mut t, assign(), 0);
    observe(&mut t, point(false, 5), 10);
    let first = t.publish(&items, false);
    observe(&mut t, point(true, 20), 20);
    assert_eq!(cast(&t.publish(&items, false)), Some((1, 1, Some(5))));
    observe(&mut t, packet(CastPacket::OnUnit {
        queued: false, unit_type: 0, unit_id: 9, skill: 392, level: 15,
        target_type: 1, target_id: 77, item_effect: 0,
    }), 30);
    t.resolve_cast_targets(&|kind, id| (kind == 1 && id == 77).then_some([14., 40.]));
    assert_eq!(cast(&t.publish(&items, false)), Some((1, 2, Some(15))));
    assert_eq!(cast(&first), Some((1, 1, Some(5))));
    observe(&mut t, assign(), 40);
    assert_eq!(cast(&t.publish(&items, false)), None);
    observe(&mut t, point(false, 0), 50);
    assert_eq!(cast(&t.publish(&items, false)), Some((2, 3, None)));
}

#[cfg(feature = "world")]
#[test]
fn echo_peer_point_and_unit_pose_preserve_owner() {
    use d2r_render::world_frame::OtherPlayerPose;
    let mut t = OthersTracker::default();
    let observe =
        |t: &mut OthersTracker, event, ms| t.observe(&event, Some(8), false, &|_| None, ms);
    observe(
        &mut t,
        WorldEvent::PlayerAssigned {
            id: 8,
            name: b"Local".to_vec(),
            class: 7,
            position: at(40, 36),
        },
        0,
    );
    observe(
        &mut t,
        WorldEvent::PlayerAssigned {
            id: 9,
            name: b"Other".to_vec(),
            class: 7,
            position: at(12, 36),
        },
        0,
    );
    t.local_point = Some([40., 36.]);
    let start = std::time::Instant::now();
    let items = crate::live_items::LiveItems::new(None);
    let sample = |t: &mut OthersTracker, ms| {
        let v = t.publish(&items, false);
        let players = v.players(start, start + std::time::Duration::from_millis(ms));
        assert_eq!(players.len(), 1);
        assert_eq!((players[0].id, players[0].class), (9, 7));
        players[0].pose
    };
    let point = |unit_id, queued| {
        WorldEvent::Cast(CastPacket::AtPoint {
            queued,
            unit_type: 0,
            unit_id,
            skill: 388,
            level: 1,
            x: 40,
            y: 36,
            item_effect: 0,
        })
    };
    observe(&mut t, point(9, true), 10);
    observe(&mut t, point(8, false), 20);
    assert!(matches!(sample(&mut t, 21), OtherPlayerPose::Loco(_)));
    observe(&mut t, point(9, false), 30);
    let OtherPlayerPose::Cast {
        skill: 388,
        serial: 1,
        target_hd: Some(target),
        ..
    } = sample(&mut t, 31)
    else {
        panic!("missing Echoing Strike point pose")
    };
    assert_eq!(target, crate::world_feed::ground_hd([40., 36.]));
    observe(
        &mut t,
        WorldEvent::Cast(CastPacket::OnUnit {
            queued: false,
            unit_type: 0,
            unit_id: 9,
            skill: 388,
            level: 1,
            target_type: 0,
            target_id: 8,
            item_effect: 0,
        }),
        40,
    );
    assert!(
        matches!(sample(&mut t,41),OtherPlayerPose::Cast{skill:388,serial:2,target_hd:Some(p),..} if p==target)
    );
}

#[cfg(feature = "world")]
#[test]
fn same_ms_peer_cast_and_stop_follow_receipt_order_without_losing_a_short_cast() {
    use d2r_render::world_frame::OtherPlayerPose;
    let mut t = OthersTracker::default();
    let observe = |t: &mut OthersTracker, e: &WorldEvent, ms| t.observe(e, Some(1), false, &sorc, ms);
    observe(&mut t, &WorldEvent::PlayerAssigned { id: 2, name: b"Peer".to_vec(), class: 1, position: at(100, 100) }, 0);
    let cast = WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 0, unit_id: 2, skill: 0, level: 1, x: 110, y: 100, item_effect: 0 });
    let stop = WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 2, hit_class: 7, x: 100, y: 100, hit_type: 0, life: 100 });
    let start = std::time::Instant::now();
    let items = crate::live_items::LiveItems::new(None);
    let sample = |t: &mut OthersTracker, ms| {
        let v = t.publish(&items, false);
        v.players(start, start + std::time::Duration::from_millis(ms))[0].pose
    };

    // Both messages before the first frame. Keep the one-shot latch, then stand.
    observe(&mut t, &cast, 100);
    observe(&mut t, &stop, 100);
    assert!(matches!(sample(&mut t, 1500), OtherPlayerPose::Cast { serial: 1, .. }));
    assert!(matches!(sample(&mut t, 1501), OtherPlayerPose::Loco(_)));

    // Reverse order. The new cast owns the pose, including after the latch window.
    observe(&mut t, &stop, 2000);
    observe(&mut t, &cast, 2000);
    assert!(matches!(sample(&mut t, 2100), OtherPlayerPose::Cast { serial: 2, .. }));
    assert!(matches!(sample(&mut t, 8000), OtherPlayerPose::Cast { serial: 2, .. }));

    // A render between the receipts consumes the latch before the stop.
    observe(&mut t, &cast, 9000);
    assert!(matches!(sample(&mut t, 9000), OtherPlayerPose::Cast { serial: 3, .. }));
    observe(&mut t, &stop, 9000);
    assert!(matches!(sample(&mut t, 9001), OtherPlayerPose::Loco(_)));

    // A stopped, never sampled attack remains subject to the original expiry.
    observe(&mut t, &cast, 10_000);
    observe(&mut t, &stop, 10_000);
    assert!(matches!(sample(&mut t, 10_001 + CAST_LATCH_MS as u64), OtherPlayerPose::Loco(_)));
}

#[test]
fn same_ms_peer_cast_cannot_resume_after_a_path_or_lose_to_an_older_move() {
    let mut t = OthersTracker::default();
    let observe = |t: &mut OthersTracker, e: &WorldEvent, ms| t.observe(e, Some(1), false, &sorc, ms);
    observe(&mut t, &WorldEvent::PlayerAssigned { id: 2, name: b"Peer".to_vec(), class: 1, position: at(100, 100) }, 0);
    let cast = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id: 2, skill: 0, level: 1, target_type: 1, target_id: 77, item_effect: 0 });
    let walk = WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(110, 100), mode: 0x17 };
    let point = WorldEvent::Position { unit_type: 0, id: 2, position: at(110, 100) };
    let items = crate::live_items::LiveItems::new(None);
    let pose = |t: &mut OthersTracker, ms| t.publish(&items, false).at(ms)[0].4;

    observe(&mut t, &cast, 100);
    observe(&mut t, &walk, 100);
    assert!(matches!(pose(&mut t, 101.), OtherPose::Travel(_)));
    assert_eq!(pose(&mut t, 10_000.), OtherPose::Standing);

    observe(&mut t, &walk, 11_000);
    observe(&mut t, &cast, 11_000);
    assert!(matches!(pose(&mut t, 11_000.), OtherPose::Cast(c) if c.serial == 2));
    observe(&mut t, &point, 11_000);
    t.resolve_cast_targets(&|_, _| Some([105., 100.]));
    assert_eq!(pose(&mut t, 11_001.), OtherPose::Standing);

    // Non-player 0x10 has a deferred lookup. A newer cast invalidates that move
    // even if its target becomes available in the same millisecond.
    let chase = WorldEvent::Cast(CastPacket::ToTarget { unit_type: 0, unit_id: 2, flags: 0x18, target_type: 1, target_id: 77, x: 110, y: 100 });
    observe(&mut t, &chase, 12_000);
    assert!(t.pending_unit_move.is_some());
    observe(&mut t, &cast, 12_000);
    t.resolve_unit_move_targets(12_000, &|_| Some(MoveTargetSample { generation: 1, point: at(140, 100) }));
    assert!(matches!(pose(&mut t, 12_001.), OtherPose::Cast(c) if c.serial == 3));
    assert!(matches!(pose(&mut t, 22_000.), OtherPose::Cast(c) if c.serial == 3));
}

/// clientmove cast latch (clientsorc duo 33, a window at about 1 FPS): one 1.5 s frame step across a short
/// cast (0x4C, then a move 300 ms later) gives exactly one cast sample; the next frame and a frame at the same serial
/// do not restart it; a new serial is sampled once more; a cast older than the latch window is not replayed.
#[cfg(feature = "world")]
#[test]
fn a_slow_frame_samples_a_short_cast_exactly_once() {
    use d2r_render::world_frame::OtherPlayerPose;
    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Other".to_vec(), class: 1, position: at(100, 100) }, Some(1), false, &sorc, 0);
    let start = std::time::Instant::now();
    let frame = |t: &mut OthersTracker, ms: u64| {
        let v = t.publish(&crate::live_items::LiveItems::new(None), false);
        v.players(start, start + std::time::Duration::from_millis(ms))[0].pose
    };
    let casts = |poses: &[OtherPlayerPose]| poses.iter().filter_map(|p| if let OtherPlayerPose::Cast { serial, .. } = p { Some(*serial) } else { None }).collect::<Vec<_>>();
    let on = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id: 2, skill: 36, level: 1, target_type: 0, target_id: 1, item_effect: 0 });
    let mut poses = vec![frame(&mut t, 0)];
    t.observe(&on, Some(1), false, &sorc, 200);
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(100, 100), target: at(106, 100), mode: 0x17 }, Some(1), false, &sorc, 500);
    // without the latch the frame at 1500 sees the unit travel
    let v = t.publish(&crate::live_items::LiveItems::new(None), false);
    assert!(!matches!(v.at(1500.)[0].4, OtherPose::Cast(_)), "the cast pose ended between the frames");
    poses.push(frame(&mut t, 1500));
    poses.push(frame(&mut t, 3000));
    assert_eq!(casts(&poses), vec![1], "exactly one cast sample: {poses:?}");
    assert!(matches!(poses[2], OtherPlayerPose::Loco(_)), "then the move: {:?}", poses[2]);
    // a held cast pose (no later move) stays a cast at the same serial: the engine does not restart it
    t.observe(&WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 0, unit_id: 2, skill: 51, level: 1, x: 150, y: 100, item_effect: 0 }), Some(1), false, &sorc, 3200);
    let held = [frame(&mut t, 4500), frame(&mut t, 6000)];
    assert_eq!(casts(&held), vec![2, 2], "{held:?}");
    // a cast older than the latch window when the first frame comes is not replayed
    t.observe(&WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 0, unit_id: 2, skill: 51, level: 1, x: 150, y: 100, item_effect: 0 }), Some(1), false, &sorc, 7000);
    t.observe(&WorldEvent::Movement { unit_type: 0, id: 2, origin: at(106, 100), target: at(110, 100), mode: 0x17 }, Some(1), false, &sorc, 7100);
    assert!(matches!(frame(&mut t, 7000 + CAST_LATCH_MS as u64 + 1), OtherPlayerPose::Loco(_)));
}

#[test]
fn worn_of_filters_auto_unequip_and_decoy_resolves_stored_owner_for_local_and_remote() {
    use crate::live_items::Holder;
    use crate::world::ClientWorld;
    use d2_gs::hirelings::PetPacket;
    use d2_items::items::{ItemAction, ItemFlags};
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId};

    let mut world = ClientWorld::new("LocalAma");
    world.apply(&WorldEvent::PlayerAssigned { id: 10, class: 0, name: b"LocalAma".to_vec(), position: at(50, 50) });
    // Local Amazon wears bow (Holder::Own) + helm, plus a stale AutoUnequip sword that must be ignored.
    world.items.test_insert_equipped(1, Holder::Own, 4, "sbw", ItemFlags(0), ItemAction::Equip, None);
    world.items.test_insert_equipped(2, Holder::Own, 1, "cap", ItemFlags(0), ItemAction::Equip, None);
    world.items.test_insert_equipped(3, Holder::Own, 5, "ssd", ItemFlags(0), ItemAction::AutoUnequip, None);
    world.items.test_insert_equipped(4, Holder::Unit { unit_type: 0, unit_id: 22 }, 4, "jav", ItemFlags(0), ItemAction::Equip, None);
    world.items.test_insert_equipped(5, Holder::Unit { unit_type: 0, unit_id: 22 }, 3, "plt", ItemFlags(ItemFlags::NO_EQUIP), ItemAction::Equip, None);

    assert_eq!(
        worn_of(&world.items, 10),
        vec![("cap".into(), "head".into()), ("sbw".into(), "rarm".into())],
        "Holder::Own included and AutoUnequip excluded"
    );
    assert_eq!(
        worn_of(&world.items, 22),
        vec![("jav".into(), "rarm".into())],
        "NO_EQUIP excluded"
    );

    // Helper: craft 0xAC bit payload:
    // mode_bits(4)=1 (NEUTRAL), comp(1)=0, unique(1)=0, stored_owner_flag(1)=1, stored_owner(31)=owner, stats(1)=0
    let assign_bits_with_owner = |owner: u32| -> Vec<u8> {
        let mut bits: u64 = 1; // 4-bit mode=1 (NEUTRAL)
        bits |= 1 << 6; // stored_owner flag = 1 (bits 4,5 = 0)
        bits |= u64::from(owner & 0x7FFF_FFFF) << 7;
        bits.to_le_bytes()[..6].to_vec()
    };

    // Track remote player 22, cache its worn gear, then retire remote player 22 to prove cache survives.
    let mut tracker = OthersTracker::default();
    tracker.observe(&WorldEvent::PlayerAssigned { id: 10, name: b"LocalAma".to_vec(), class: 0, position: at(50, 50) }, Some(10), false, &sorc, 0);
    tracker.observe(&WorldEvent::PlayerAssigned { id: 22, name: b"PartyAma".to_vec(), class: 0, position: at(60, 60) }, Some(10), false, &sorc, 0);
    let _ = tracker.publish_with_world(&world, false);
    // Remote player 22's Decoy (id 501) uses stored_owner=22; local Amazon's Decoy (id 502) uses 0x7A fallback.
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(501),
        class: MonsterClassId(356),
        position: at(62, 62),
        life: Life128(128),
        bits: assign_bits_with_owner(22),
    })));
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(502),
        class: MonsterClassId(356),
        position: at(52, 52),
        life: Life128(128),
        bits: vec![1], // no stored_owner -> fallback to 0x7A pet owner
    })));
    world.apply(&WorldEvent::Pet(PetPacket::Update {
        added: true,
        pet_type: 1,
        monster_class: 356,
        pet: 502,
        owner: 10,
    }));

    let view = tracker.publish_with_world(&world, false);
    let d_remote = view.decoys.iter().find(|d| d.monster_id == 501).expect("remote decoy");
    assert_eq!(d_remote.owner_id, Some(22));
    assert_eq!(d_remote.worn, vec![("jav".into(), "rarm".into())]);
    let d_local = view.decoys.iter().find(|d| d.monster_id == 502).expect("local decoy via 0x7A fallback");
    assert_eq!(d_local.owner_id, Some(10));
    assert_eq!(d_local.worn, vec![("cap".into(), "head".into()), ("sbw".into(), "rarm".into())]);

    // A cached outfit is useful while the same owner's actor is temporarily
    // absent. A new assignment or a departure ends that fallback.
    let decoy = |t: &mut OthersTracker, world: &ClientWorld| {
        t.publish_with_world(world, false).decoys.iter().find(|d| d.monster_id == 501).unwrap().worn.clone()
    };
    let hide = decode_world_typed(&[0x0a, 0, 22, 0, 0, 0]).unwrap().unwrap().0;
    let reveal = WorldEvent::PlayerAssigned {
        id: 22, name: b"PartyAma".to_vec(), class: 0, position: at(60, 60),
    };
    tracker.observe(&hide, Some(10), false, &sorc, 10);
    world.items.remove(4);
    assert_eq!(decoy(&mut tracker, &world), d_remote.worn);
    tracker.observe(&reveal, Some(10), false, &sorc, 20);
    assert!(decoy(&mut tracker, &world).is_empty());
    let equip = |world: &mut ClientWorld| world.items.test_insert_equipped(
        4, Holder::Unit { unit_type: 0, unit_id: 22 }, 4, "jav", ItemFlags(0), ItemAction::Equip, None,
    );
    equip(&mut world);
    assert_eq!(decoy(&mut tracker, &world), d_remote.worn);
    world.items.remove(4);
    assert!(decoy(&mut tracker, &world).is_empty(), "visible owner unequipped");
    for boundary in [WorldEvent::Roster(RosterPacket::Left { player: 22 }), WorldEvent::UnloadComplete] {
        tracker.observe(&reveal, Some(10), false, &sorc, 30);
        equip(&mut world);
        assert_eq!(decoy(&mut tracker, &world), d_remote.worn);
        tracker.observe(&hide, Some(10), false, &sorc, 40);
        world.items.remove(4);
        assert_eq!(decoy(&mut tracker, &world), d_remote.worn);
        tracker.observe(&boundary, Some(10), false, &sorc, 50);
        assert!(decoy(&mut tracker, &world).is_empty());
    }
}

/// Recorded live `uber22` resends corpse 2 at 107849 as `0x59.. 0x74 00` (a body
/// reveal, d2-server `corpse_init_packets` writes `assign = fresh`). The own corpse marker survives that reveal, so all
/// three own corpses stay on the automap.
#[test]
fn live_uber22_body_reveal_keeps_every_own_corpse_marker() {
    let events = session("uber22");
    let reveal = events.iter().find(|(tick, e)| *tick == 107_849
        && matches!(e, WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: false, owner: 1, corpse: 2 })));
    assert!(reveal.is_some(), "the fixture holds the 0x74 assign 0 reveal of corpse 2");
    let t = feed("uber22");
    assert_eq!(t.own_corpses.keys().copied().collect::<Vec<_>>(), [2, 3, 4]);
    assert!(t.units.values().all(|u| u.corpse_of == Some(1) && u.life == OtherLife::Dead));
}

/// A body links to its confirmed owner only. A link or unlink never changes the owner's
/// own life; only the owner's own corpse is a local corpse marker; a reveal (0x74 assign 0) of a body whose owner is
/// out of view still makes it a corpse (not a living player); only 0x8E assign 0 drops the local marker.
#[test]
fn corpse_links_scope_to_the_owner_and_only_0x8e_unlinks() {
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
    let corpse = |player_message, assign, owner, corpse| WorldEvent::Motion(ServerMotion::Corpse { player_message, assign, owner, corpse });
    let removed = |id| WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 0, id: ServerUnitId(id) } });
    let assign = |id, name: &[u8], x| WorldEvent::PlayerAssigned { id, name: name.to_vec(), class: 1, position: at(x, 100) };
    let mut t = OthersTracker::default();
    t.observe(&assign(1, b"Me", 100), Some(1), false, &sorc, 0);
    t.observe(&assign(2, b"Peer", 110), Some(1), false, &sorc, 0);
    // The peer's fresh death: 0x8E to everyone before the body (no unit yet), then the body reveal with 0x74 assign 1.
    t.observe(&corpse(false, true, 2, 3), Some(1), false, &sorc, 10);
    assert!(!t.units.contains_key(&3));
    t.observe(&assign(3, b"Peer", 110), Some(1), false, &sorc, 10);
    t.observe(&corpse(true, true, 2, 3), Some(1), false, &sorc, 10);
    assert_eq!((t.units[&3].corpse_of, t.units[&3].life), (Some(2), OtherLife::Dead));
    assert_eq!(t.units[&2].life, OtherLife::Alive, "the body link leaves its owner's life alone");
    assert!(t.own_corpses.is_empty(), "a peer's body is no local corpse marker");
    // The local player's body, revealed fresh, leaves view and comes back as an old body (0x74 assign 0).
    t.observe(&assign(4, b"Me", 120), Some(1), false, &sorc, 20);
    t.observe(&corpse(true, true, 1, 4), Some(1), false, &sorc, 20);
    t.observe(&removed(4), Some(1), false, &sorc, 30);
    assert!(t.own_corpses.contains_key(&4), "kept across the room unload");
    t.observe(&assign(4, b"Me", 120), Some(1), false, &sorc, 40);
    t.observe(&corpse(true, false, 1, 4), Some(1), false, &sorc, 40);
    assert_eq!((t.units[&4].corpse_of, t.units[&4].life), (Some(1), OtherLife::Dead));
    t.observe(&removed(4), Some(1), false, &sorc, 50);
    assert!(t.own_corpses.contains_key(&4), "a 0x74 assign 0 reveal is no pickup");
    // The peer leaves view, then its old body is revealed again: 0x59 (name only, owner not in view), 0x74 assign 0.
    t.observe(&removed(2), Some(1), false, &sorc, 60);
    t.observe(&removed(3), Some(1), false, &sorc, 60);
    t.observe(&assign(3, b"Peer", 110), Some(1), false, &sorc, 70);
    assert_eq!(t.units[&3].corpse_of, None, "the name alone cannot tell the body from its owner");
    t.observe(&corpse(true, false, 2, 3), Some(1), false, &sorc, 70);
    assert_eq!((t.units[&3].corpse_of, t.units[&3].life), (Some(2), OtherLife::Dead), "the reveal names the confirmed owner");
    assert!(!t.own_corpses.contains_key(&3));
    // A body whose owner left the game (owner u32::MAX) links to nobody.
    t.observe(&assign(5, b"Gone", 130), Some(1), false, &sorc, 80);
    t.observe(&corpse(true, false, u32::MAX, 5), Some(1), false, &sorc, 80);
    assert_eq!(t.units[&5].corpse_of, None);
    // The peer comes back alive; unlinking its body (0x8E assign 0, a pickup) changes neither the owner nor the marker.
    t.observe(&assign(2, b"Peer", 115), Some(1), false, &sorc, 90);
    t.observe(&corpse(false, false, 2, 3), Some(1), false, &sorc, 90);
    assert_eq!(t.units[&2].life, OtherLife::Alive);
    assert!(t.own_corpses.contains_key(&4));
    // The local pickup: only 0x8E assign 0 drops the local marker.
    t.observe(&corpse(false, false, 1, 4), Some(1), false, &sorc, 100);
    assert!(t.own_corpses.is_empty());
}

#[test]
fn corpse_recovery_0x0a_removes_corpse_but_keeps_other_players() {
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"Me".to_vec(), class: 1, position: at(100, 100) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"Peer".to_vec(), class: 3, position: at(105, 100) }, Some(1), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 3, name: b"Me".to_vec(), class: 1, position: at(100, 100) }, Some(1), false, &sorc, 10);
    t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 1, corpse: 3 }), Some(1), false, &sorc, 20);
    assert_eq!(t.units.get(&3).and_then(|u| u.corpse_of), Some(1));
    // 0x8E assign:false only unlinks in roster (uber22 multi-corpse rule); 0x0A Removed destroys the recovered corpse unit.
    t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: false, assign: false, owner: 1, corpse: 3 }), Some(1), false, &sorc, 25);
    assert!(t.units.contains_key(&3));
    let rev = t.revision;
    t.observe(&WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 0, id: ServerUnitId(3) } }), Some(1), false, &sorc, 30);
    assert!(!t.units.contains_key(&3));
    assert!(t.units.contains_key(&2));
    assert!(t.revision > rev);
}

/// The cast and attack rates of another player from its item and state totals, its weapon speed and
/// its 0x20 base attack rate (stat 68).
#[test]
fn other_player_rates_from_items_states_and_weapon() {
    // (case, item totals, state totals, weapon speed, 0x20 base attackrate, expected (FCR, attack rate %))
    #[allow(clippy::type_complexity)]
    let cases: &[(&str, &[(u16, i32)], &[(u16, i32)], Option<i32>, Option<i32>, Option<(u32, u32)>)] = &[
        ("bare hands, nothing worn", &[], &[], Some(0), None, Some((0, 100))),
        ("the 0x20 base 100 equals the default", &[], &[], Some(0), Some(100), Some((0, 100))),
        ("20 IAS: 120 x 20 / 140 = 17", &[(93, 20)], &[], Some(0), None, Some((0, 117))),
        ("a fast weapon (speed -30)", &[], &[], Some(-30), None, Some((0, 130))),
        ("a slow weapon (speed 10) and 40 IAS: 100 - 10 + 30", &[(93, 40)], &[], Some(10), None, Some((0, 120))),
        ("Fanaticism attackrate 45 (undiminished) and 20 IAS", &[(93, 20)], &[(68, 45)], Some(0), None, Some((0, 162))),
        ("Burst of Speed attackrate 30 and item IAS 15 + state IAS 5 sum before the diminishing", &[(93, 15)], &[(68, 30), (93, 5)], Some(0), None, Some((0, 147))),
        ("Holy Freeze -50 attackrate", &[], &[(68, -50)], Some(0), None, Some((0, 50))),
        ("Decrepify -50 with a slow weapon: clamped to 15", &[], &[(68, -50), (68, -50)], Some(20), None, Some((0, 15))),
        ("everything fast: capped at 175", &[(93, 200)], &[(68, 60)], Some(-30), None, Some((0, 175))),
        ("FCR items and a state", &[(105, 40)], &[(105, 10)], Some(0), None, Some((50, 100))),
        ("negative FCR counts as 0", &[(105, -10)], &[], Some(0), None, Some((0, 100))),
        ("a server base attackrate other than 100", &[], &[], Some(0), Some(110), Some((0, 110))),
        ("no weapon tables: no rates", &[(105, 40)], &[], None, None, None),
    ];
    for &(case, items, states, weapon, base, expected) in cases {
        let speed = ItemSpeed::of_parts(items, states, weapon);
        let got = speed.rates(base).map(|r| (r.fcr, r.attack_rate_pct()));
        assert_eq!(got, expected, "{case}");
    }
    let chilled = ItemSpeed::of_parts(&[], &[(68, -50), (69, -50)], Some(0)).rates(None).unwrap();
    assert_eq!((chilled.attack_rate, chilled.other_anim_rate), (50, 50));
    let fast = ItemSpeed::of_parts(&[], &[(68, 100)], Some(0)).rates(None).unwrap();
    assert_eq!((fast.attack_rate, fast.other_anim_rate), (200, 100));
    let speed = ItemSpeed::of_parts(&[(69, 5)], &[(69, -25)], Some(0));
    let rates = speed.rates_with_bases(Some(110), Some(80)).unwrap();
    assert_eq!((rates.attack_rate, rates.other_anim_rate), (110, 60));
    assert_eq!(speed.rates_with_bases(None, None).unwrap().other_anim_rate, 80);
}

/// The drawn speed of another player follows its state stat lists as well as its items (Burst of
/// Speed, Vigor, Increased Speed raise stat 67; Holy Freeze and Decrepify lower it; the 25 floor holds). Table-driven
/// against the local hero's rule (`locomotion::Motion::of`).
#[test]
fn other_player_speed_follows_state_stats() {
    // (case, item totals, state totals, locomotion, expected velocity percent)
    #[allow(clippy::type_complexity)]
    let cases: &[(&str, &[(u16, i32)], &[(u16, i32)], Locomotion, i32)] = &[
        ("base run (100 + 50 run bonus)", &[], &[], Locomotion::Run, 150),
        ("Burst of Speed +40 velocitypercent", &[], &[(67, 40)], Locomotion::Run, 190),
        ("Increased Speed passive +30 and 20 FRW boots", &[(96, 20)], &[(67, 30)], Locomotion::Run, 197),
        ("a state's FRW adds to the item FRW before the diminishing", &[(96, 20)], &[(96, 30)], Locomotion::Walk, 137),
        ("Holy Freeze -60 walking", &[], &[(67, -60)], Locomotion::Walk, 40),
        ("Holy Freeze and Decrepify: the 25 floor", &[], &[(67, -60), (67, -50)], Locomotion::Walk, 25),
    ];
    for &(case, items, states, locomotion, expected) in cases {
        let mut t = OthersTracker::default();
        t.observe(&WorldEvent::PlayerAssigned { id: 5, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(5), false, &sorc, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"Other".to_vec(), class: 1, position: at(100, 100) }, Some(5), false, &sorc, 0);
        let mode = if locomotion == Locomotion::Run { 0x17 } else { 0x01 };
        t.observe(&WorldEvent::Movement { unit_type: 0, id: 7, origin: at(100, 100), target: at(140, 100), mode }, Some(5), false, &sorc, 0);
        t.set_item_speeds((1, 1), &|_, _| ItemSpeed::of_parts(items, states, Some(0)), &sorc, 100);
        let m = t.units[&7].travel.expect(case);
        assert_eq!((m.locomotion, m.velocity_percent), (locomotion, expected), "{case}");
    }
}

/// The speeds are recomputed when the other units' states change (a new states revision) and the
/// classes reach the speed function.
#[test]
fn other_player_speeds_follow_the_states_revision() {
    let mut t = OthersTracker::default();
    t.observe(&WorldEvent::PlayerAssigned { id: 5, name: b"Me".to_vec(), class: 1, position: at(0, 0) }, Some(5), false, &sorc, 0);
    t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"Other".to_vec(), class: 4, position: at(100, 100) }, Some(5), false, &sorc, 0);
    let frenzy = std::cell::Cell::new(false);
    let classes = std::cell::RefCell::new(Vec::new());
    let speed = |id: u32, class: u8| {
        classes.borrow_mut().push((id, class));
        let states: &[(u16, i32)] = if frenzy.get() { &[(68, 50)] } else { &[] };
        ItemSpeed::of_parts(&[], states, Some(0))
    };
    t.set_item_speeds((1, 1), &speed, &sorc, 0);
    assert_eq!(*classes.borrow(), vec![(7, 4)], "the other unit with its class, never the local player");
    assert_eq!(t.units[&7].item_speed.rates(None).map(|r| r.attack_rate_pct()), Some(100));
    frenzy.set(true);
    t.set_item_speeds((1, 1), &speed, &sorc, 10);
    assert_eq!(t.units[&7].item_speed.attack_rate, 0, "same revisions: no recompute");
    t.set_item_speeds((1, 2), &speed, &sorc, 20);
    assert_eq!(t.units[&7].item_speed.rates(None).map(|r| r.attack_rate_pct()), Some(150), "a new states revision");
}

#[cfg(feature = "world")]
mod peer_attack_wire {
    use crate::{play::movement::MovementLane, world::ClientWorld};
    use d2_gs::d2gs::decode_world_typed;
    use d2_items::items::{ItemAction, ItemFlags};
    use d2r_render::world_frame::{OtherPlayer, OtherPlayerPose};
    use std::time::{Duration, Instant};

    // 1.14d observer messages. 0x4C names the local target, 0x4D the same point.
    const TARGET: [u8; 16] = [0x4c, 0, 2, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0];
    const POINT: [u8; 17] = [0x4d, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1, 95, 0, 100, 0, 0, 0];
    const IDLE: [u8; 13] = [0x0d, 0, 2, 0, 0, 0, 7, 100, 0, 100, 0, 0, 100];

    fn assign(id: u8, name: &[u8], x: u8) -> [u8; 26] {
        let mut frame = [0; 26];
        frame[0] = 0x59;
        frame[1] = id;
        frame[5] = 1;
        frame[6..6 + name.len()].copy_from_slice(name);
        frame[22] = x;
        frame[24] = 100;
        frame
    }

    // Identified normal weapon, equipped mode, active or alternate right arm.
    // The test only consumes the item header and base, without a local catalogue.
    fn weapon(action: ItemAction, item: u32, code: &[u8; 4], active: bool) -> Vec<u8> {
        let flags = ItemFlags::IDENTIFIED
            | ItemFlags::ITEM
            | ItemFlags::JUST_SAVED
            | match (action, active) {
                (ItemAction::WeaponSwitch, true) => ItemFlags::SWITCH_IN,
                (ItemAction::WeaponSwitch, false) => ItemFlags::SWITCH_OUT,
                _ => 0,
            };
        let mut frame = vec![0x9d, action.raw(), 0, 0];
        frame.extend(item.to_le_bytes());
        frame.extend([0, 2, 0, 0, 0]);
        let mut at = frame.len() * 8;
        for (value, width) in [
            (flags, 32),
            (101, 10),
            (1, 3),
            (if active { 4 } else { 11 }, 4),
            (0, 4),
            (0, 4),
            (0, 3),
            (u32::from_le_bytes(*code), 32),
            (0, 3),
            (20, 7),
            (2, 4),
            (0, 1),
            (0, 1),
            (12, 8),
            (12, 9),
            (511, 9),
        ] {
            for bit in 0..width {
                if at % 8 == 0 {
                    frame.push(0);
                }
                frame[at / 8] |= (((value >> bit) & 1) as u8) << (at % 8);
                at += 1;
            }
        }
        frame[2] = frame.len() as u8;
        frame
    }

    struct Session {
        world: ClientWorld,
        lane: MovementLane,
        start: Instant,
    }

    impl Session {
        fn new() -> Self {
            let mut s = Self {
                world: ClientWorld::new("Me"),
                lane: MovementLane::new(None, false, false),
                start: Instant::now(),
            };
            s.world.items = crate::live_items::LiveItems::with_server_columns(
                None,
                &crate::server_stats::ServerColumns::Installed,
            );
            s.receive(0, &assign(1, b"Me", 95));
            s.receive(1, &assign(2, b"Peer", 100));
            assert_eq!(s.world.player_id, Some(1));
            s.receive(2, &weapon(ItemAction::Equip, 41, b"ssd ", true));
            s
        }
        fn receive(&mut self, ms: u64, bytes: &[u8]) {
            let (event, n) = decode_world_typed(bytes).unwrap().unwrap();
            assert_eq!(n, bytes.len());
            self.world.apply(&event);
            self.lane
                .observe(&event, self.world.position, self.world.player_id, ms);
        }
        fn swap(&mut self, ms: u64) {
            // The observer sees the changed item locations. 0x97 belongs to the owner.
            self.receive(ms, &weapon(ItemAction::WeaponSwitch, 41, b"ssd ", false));
            self.receive(ms, &weapon(ItemAction::WeaponSwitch, 42, b"hax ", true));
        }
        fn frame(&mut self, ms: u64) -> Vec<OtherPlayer> {
            self.lane
                .players
                .publish_with_world(&self.world, false)
                .players(self.start, self.start + Duration::from_millis(ms))
        }
        fn peer(&mut self, ms: u64) -> OtherPlayer {
            let mut frame = self.frame(ms);
            assert_eq!(frame.len(), 1);
            let unit = frame.pop().unwrap();
            assert_eq!((unit.id, unit.class, unit.corpse_of), (2, 1, None));
            assert_eq!(unit.ground_hd, crate::world_feed::ground_hd([100., 100.]));
            unit
        }
    }

    fn attack(unit: &OtherPlayer, expected: u32) {
        let OtherPlayerPose::Cast {
            skill,
            serial,
            target_hd,
            ..
        } = unit.pose
        else {
            panic!("missing attack: {unit:?}")
        };
        assert_eq!((skill, serial), (0, expected));
        assert_eq!(target_hd, Some(crate::world_feed::ground_hd([95., 100.])));
    }

    #[test]
    fn returning_peer_without_equipment_starts_with_empty_hands_and_unknown_states() {
        let baseline = [0xaa, 0, 2, 0, 0, 0, 8, 0xff];
        for boundary in [&[0x0a, 0, 2, 0, 0, 0][..], &[0x5c, 2, 0, 0, 0]] {
            let mut s = Session::new();
            s.receive(3, &baseline);
            let before = s.peer(4);
            assert_eq!(before.worn, [("ssd".to_owned(), "rarm".to_owned())]);
            assert!(s.world.resistance.unit_states_known(2));
            s.receive(5, &[0x1b, 0xff, 0]);
            assert_eq!(s.peer(6).generation, before.generation);
            assert!(s.world.resistance.unit_states_known(2));
            s.receive(7, boundary);
            assert!(s.frame(8).is_empty());
            s.receive(9, &assign(2, b"Peer", 100));
            let stale = s.world.resistance.unit_states_known(2);
            // The new reveal contains no equipment between placement and its full state list.
            s.receive(10, &baseline);
            let after = s.peer(11);
            assert_ne!(after.generation, before.generation);
            assert!(s.world.resistance.unit_states_known(2));
            assert_eq!((after.worn, stale), (Vec::new(), false), "boundary {boundary:?}");
            s.receive(12, &weapon(ItemAction::Equip, 42, b"hax ", true));
            assert_eq!(s.peer(13).worn, [("hax".to_owned(), "rarm".to_owned())]);
        }
    }

    #[test]
    fn stationary_attack_serial_survives_observer_item_receipts() {
        let mut s = Session::new();
        s.receive(20, &TARGET);
        let before = s.peer(21);
        attack(&before, 1);
        assert_eq!(before.worn, [("ssd".to_owned(), "rarm".to_owned())]);
        // Exercise the held-pose contract in the absence of an intervening mode message.
        // This is a reducer sequence, not a claim that a busy player can switch weapons.
        s.swap(1500);
        let after = s.peer(6000);
        assert_eq!(after.generation, before.generation);
        assert_eq!(after.worn, [("hax".to_owned(), "rarm".to_owned())]);
        attack(&after, 1);
        let mut queued_target = TARGET;
        queued_target[0] = 0x99;
        let mut queued_point = POINT;
        queued_point[0] = 0x9a;
        s.receive(6001, &queued_target);
        s.receive(6002, &queued_point);
        attack(&s.peer(6003), 1);
        s.receive(6004, &POINT);
        attack(&s.peer(6005), 2);
        s.receive(6010, &IDLE);
        assert!(matches!(s.peer(6011).pose, OtherPlayerPose::Loco(_)));
        s.receive(6012, &[0x0a, 0, 2, 0, 0, 0]);
        assert!(s.frame(6013).is_empty());
        s.receive(6014, &assign(2, b"Peer", 100));
        let again = s.peer(6015);
        assert_ne!(again.generation, before.generation);
        assert!(matches!(again.pose, OtherPlayerPose::Loco(_)));
        s.receive(6020, &TARGET);
        attack(&s.peer(6021), 3);
        s.receive(6022, &[0x05]);
        assert!(s.frame(6023).is_empty());
    }

    #[test]
    fn act_travel_retires_peer_equipment_but_keeps_local_gear() {
        let mut s = Session::new();
        let mut local = weapon(ItemAction::Equip, 42, b"hax ", true);
        local[9..13].copy_from_slice(&1u32.to_le_bytes());
        s.receive(3, &local);
        let before = s.peer(4);
        assert_eq!(before.worn, [("ssd".to_owned(), "rarm".to_owned())]);
        let owner = s.world.hud.skill_owner;
        s.receive(5, &[0x05]);
        s.receive(6, &[0x03, 1, 1, 0, 0, 0, 40, 0, 0, 0, 0, 0]);
        assert!(s.frame(7).is_empty());
        s.receive(8, &assign(2, b"Peer", 100));
        s.receive(9, &[0xaa, 0, 2, 0, 0, 0, 8, 0xff]);
        let after = s.peer(10);
        assert_ne!(after.generation, before.generation);
        assert_eq!(s.world.hud.skill_owner, owner);
        assert!(s.world.items.get(42).is_some());
        assert!(after.worn.is_empty(), "{:?}", after.worn);
    }

    #[test]
    fn observer_weapon_switch_after_idle_only_latches_an_unsampled_attack() {
        for sampled in [false, true] {
            let mut s = Session::new();
            s.receive(100, &POINT);
            if sampled {
                attack(&s.peer(150), 1);
            }
            s.receive(900, &IDLE);
            s.swap(1000);
            let unit = s.peer(1100);
            assert_eq!(unit.worn, [("hax".to_owned(), "rarm".to_owned())]);
            if sampled {
                assert!(matches!(unit.pose, OtherPlayerPose::Loco(_)));
            } else {
                attack(&unit, 1);
            }
            assert!(matches!(s.peer(1101).pose, OtherPlayerPose::Loco(_)));
        }
    }
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/movement/_hook_others_tests.rs"));
