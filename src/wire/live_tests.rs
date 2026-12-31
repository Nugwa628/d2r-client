//! Replay the protocol fixture through `decode_world_typed` and `Wire::on_world`.
//!
//! The fixture holds up to three distinct frames per id. The checks read each consumer's state after the full walk.
//! The consumer test uses synthetic event templates. A separate replay checks the installed string tables and
//! monster catalogue with `D2R_GAME_FILES`.

use std::collections::BTreeMap;

use d2_gs::d2gs::{decode_world_typed, WorldEvent};
use d2_gs::d2gs_messages::ServerMessage;

use super::chat_view::{LineKind, MessageLog};
use super::route::{route, Route};
use super::{Effect, Facts, Wire, RAW_OPCODES};
use crate::world::ClientWorld;

const LIVE: &str = d2_gs::fixtures::D2GS_LIVE;

fn server_frames() -> Vec<Vec<u8>> {
    LIVE.lines()
        .filter_map(|line| line.strip_prefix("s2c "))
        .map(|hex| (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect())
        .collect()
}

/// The live frames of one id, in fixture order.
fn of(id: u8) -> Vec<Vec<u8>> {
    server_frames().into_iter().filter(|f| f[0] == id).collect()
}

/// Feeds live frames in a session order (the fixture itself is ordered by id).
fn feed(wire: &mut Wire, world: &ClientWorld, frames: &[Vec<u8>]) {
    let facts = Facts { world, now_ms: 2000 };
    for frame in frames {
        let (event, _) = decode_world_typed(frame).expect("frames").expect("complete");
        wire.on_world(&event, frame, &facts);
    }
}

/// The hire list as the server opens it: 0x4F, then the 0x4E offers.
fn hire_sequence() -> Vec<Vec<u8>> {
    [of(0x4F), of(0x4E)].concat()
}

/// Walks every live server frame as the session loop does; returns the state, the effects and the opcodes whose
/// frame reached a wire consumer.
fn walk(wire: &mut Wire, world: &ClientWorld) -> (Vec<Effect>, Vec<u8>) {
    let facts = Facts { world, now_ms: 1000 };
    let mut effects = Vec::new();
    let mut taken = Vec::new();
    let mut overlap = Vec::new();
    for frame in server_frames() {
        let (event, length) = decode_world_typed(&frame).expect("frames").expect("complete");
        assert_eq!(length, frame.len(), "0x{:02x}", frame[0]);
        // Every frame the older decoders took and a wire consumer reads must be in RAW_OPCODES.
        if !matches!(event, WorldEvent::Message(_)) {
            if let Ok(message) = ServerMessage::decode(&frame) {
                if matches!(route(&message), Route::Wire(_)) && !RAW_OPCODES.contains(&frame[0]) {
                    overlap.push(frame[0]);
                }
            }
        }
        let before = wire.routed.len();
        effects.extend(wire.on_world(&event, &frame, &facts));
        if wire.routed[before..].iter().any(|(_, r)| matches!(r, Route::Wire(_))) {
            taken.push(frame[0]);
        }
    }
    overlap.dedup();
    assert!(overlap.is_empty(), "wire-routed ids the older decoders take, missing from RAW_OPCODES: {overlap:02x?}");
    (effects, taken)
}

/// The live 0x27 and 0x8A frames in session order, with hand-made 0x62 frames (`62 <type> 1b000000 f4`, the live
/// Jerhyn form): the menu NPC plays no alert; a type 1 0x62 for another GUID ends the interaction; types 0, 3 and 5
/// do nothing.
#[test]
fn npc_menu_alert_and_interaction_end_in_session_order() {
    let world = ClientWorld::new("Sage");
    let stop = |unit_type: u8| vec![vec![0x62, unit_type, 0x1B, 0, 0, 0, 0xF4]];
    let alerts = |wire: &mut Wire| wire.publish().npc_alerts.iter().map(|a| a.unit_id).collect::<Vec<u32>>();

    let mut wire = Wire::default();
    feed(&mut wire, &world, &[of(0x27), of(0x8A)].concat());
    assert_eq!(wire.npcs.interacting, Some(8));
    assert_eq!(alerts(&mut wire), [5, 0x0B], "the menu NPC 8 plays no alert");

    for (unit_type, ends) in [(0u8, false), (1, true), (2, true), (3, false), (4, true), (5, false), (6, true)] {
        let mut wire = Wire::default();
        feed(&mut wire, &world, &[of(0x27), stop(unit_type)].concat());
        assert_eq!(wire.npcs.interacting, if ends { None } else { Some(8) }, "0x62 unit type {unit_type}");
    }
    let mut wire = Wire::default();
    feed(&mut wire, &world, &[of(0x27), stop(1), of(0x8A)].concat());
    assert_eq!(alerts(&mut wire), [5, 0x0B, 8], "after the 0x62 NPC 8 gets its alert");
}

#[test]
fn live_frames_reach_their_consumers() {
    let world = ClientWorld::new("Sage");
    let mut wire = Wire::keeping_routes();
    wire.log = MessageLog::with_strings(super::event_text::tests::synthetic_strings());
    let (effects, taken) = walk(&mut wire, &world);
    assert_eq!(wire.refused, 0);

    // Every wire-routed id of the fixture reached its consumer.
    for id in [0x06u8, 0x09, 0x0B, 0x20, 0x47, 0x48, 0x4E, 0x4F, 0x53, 0x5A, 0x5E, 0x5F, 0x60, 0x65, 0x76, 0x77, 0x78, 0x79, 0x7D, 0x7E, 0x82,
        0x8A, 0x92]
    {
        if server_frames().iter().any(|f| f[0] == id) {
            assert!(taken.contains(&id), "0x{id:02x} did not reach a wire consumer");
        }
    }

    // 0x47 / 0x48, and a 0x7D break or repair: each unit (type, GUID) queued once for the equipped item recheck, in
    // walk order. The 0x7D also tracks the broken flag through repair at Charsi.
    let word = |f: &[u8], at: usize| u32::from_le_bytes([f[at], f[at + 1], f[at + 2], f[at + 3]]);
    let mut rechecks: Vec<(u8, u32)> = Vec::new();
    let mut broken: BTreeMap<u32, bool> = BTreeMap::new();
    for f in server_frames().iter().filter(|f| matches!(f[0], 0x47 | 0x48 | 0x7D)) {
        let unit = if f[0] == 0x7D {
            let Some(b) = super::equip_recheck::repair_break(f[1], word(f, 10), word(f, 14)) else { continue };
            broken.insert(word(f, 6), b);
            (f[1], word(f, 2))
        } else {
            (f[1], word(f, 3))
        };
        if !rechecks.contains(&unit) {
            rechecks.push(unit);
        }
    }
    assert!(server_frames().iter().any(|f| f[0] == 0x7D), "the fixture has the live45 0x7D frames");
    for (item, b) in &broken {
        assert_eq!(wire.item_broken(*item), Some(*b), "0x7D item {item}");
    }
    assert_eq!(wire.take_equip_rechecks(), rechecks);
    assert!(wire.take_equip_rechecks().is_empty(), "taken once");
    // An empty roster must not retain coordinates for unknown GUIDs.
    assert!(wire.units.party_positions.is_empty());
    let player_7f = server_frames().iter().filter(|f| f[0] == 0x7F && f[1] != 0).count();
    if player_7f == 0 {
        assert!(wire.units.party_areas.is_empty());
    }

    // 0x5A type 2 joins (no installed roster: the local name is unknown, so both print) and the type 6 monster kill
    // (no installed catalogue: the monster name is unresolved and noted).
    // Other tests of this binary may open the installed game files first; then the monster name resolves and the kill
    // prints too.
    let lines: Vec<_> = wire.log.lines().iter().map(|l| (l.text.as_str(), l.kind)).collect();
    let joins = [
        ("CapSorcwzavnxs reached the outpost. The watch's bell rang.", LineKind::Event),
        ("CapFrailbjmsgx reached the outpost. The watch's bell rang.", LineKind::Event),
    ];
    assert_eq!(lines[..2], joins);
    if lines.len() == 2 {
        assert!(wire.log.notes.iter().any(|n| n.contains("monster name not installed")), "{:?}", wire.log.notes);
    } else {
        assert_eq!(lines[2..], [("CapFrailbjmsgx fell prey to Greater Hell Spawn", LineKind::Event)]);
    }

    // Town portals: the 0x82 pair 0x20 <-> 0x26 owned by player 1, the 0x60 destinations.
    let view = wire.publish();
    let portal = |id: u32| view.portals.iter().find(|p| p.unit_id == id).cloned().expect("portal");
    assert_eq!((portal(0x20).linked, portal(0x20).area, portal(0x20).owner_id), (Some(0x26), Some(1), Some(1)));
    assert_eq!((portal(0x26).linked, portal(0x26).area, portal(0x26).flags), (Some(0x20), Some(3), 3));
    assert_eq!(portal(0x26).owner_name.as_deref(), Some("CapSorcwzavnxs"));
    assert_eq!(wire.portals.player_flags, Some(1));

    // NPC alerts after the id-ordered walk: the 0x27 frames open the menus of 1, 9 and then 8. A later 0x62 of unit type
    // Type 1 closes the menu regardless of GUID. The later 0x8A frames (5, 0x0B, 8) include NPC 8.
    // The session-ordered checks are in `npc_menu_alert_and_interaction_end_in_session_order`.
    let closed = of(0x62).iter().any(|f| super::npc_services::NpcServices::ends_interaction(f[1]));
    assert_eq!(wire.npcs.interacting, if closed { None } else { Some(8) });
    let alerts: Vec<u32> = view.npc_alerts.iter().map(|a| a.unit_id).collect();
    assert_eq!(alerts, if closed { vec![5, 0x0B, 8] } else { vec![5, 0x0B] });
    // The walk ends the hire list with 0x4F (id order), so it is empty.
    assert!(view.hire_list.is_empty());
    assert_eq!(view.trade.as_ref().map(|t| t.unsocketed), Some(Some((0, 2))));

    // Environment, quest availability, unit facts, session end.
    assert_eq!(view.environment.map(|e| e.cycle_index), Some(2));
    assert_eq!(wire.quests.available(0), Some(1));
    assert!(wire.units.player_unit.is_some());
    assert!(!wire.units.warps.is_empty() || !server_frames().iter().any(|f| f[0] == 0x09));
    // The fixture is ordered by opcode. Its 0x5C retires the player whose 0x20 stats arrived earlier.
    assert!(!wire.units.player_stats.keys().any(|&(id, _)| id == 2));
    let mut stats = Wire::default();
    feed(&mut stats, &world, &of(0x20));
    assert_eq!(stats.units.player_stats, BTreeMap::from([((2, 0x43), 0), ((2, 0x44), 0), ((2, 0x0C), 0)]));
    feed(&mut stats, &world, &of(0x5C));
    assert!(stats.units.player_stats.is_empty(), "the departing peer's stats must retire");
    // In fixture order the last end wins. A bad-waypoint save (0xB4) follows 0x06.
    use super::unit_facts::SessionEnd;
    let end = match of(0xB4).last() {
        Some(f) => SessionEnd::SystemError(u32::from_le_bytes([f[1], f[2], f[3], f[4]])),
        None => SessionEnd::GameExit,
    };
    assert_eq!(view.session_end, Some(end));
    assert!(effects.contains(&Effect::SessionEnd(super::unit_facts::SessionEnd::GameExit)));
    // 0x92 frees the named unit's inventory in the item registry (`LiveItems::clear_unit_inventory`).
    assert!(effects.contains(&Effect::ClearInventory { unit_type: 0, unit_id: 2 }));

    // The view is shared until the state changes.
    assert!(std::sync::Arc::ptr_eq(&view, &wire.publish()));

    // Session-ordered sequences of live frames.
    // Hire list: 0x4F clears, then the three 0x4E offers.
    let mut wire = Wire::new();
    feed(&mut wire, &world, &hire_sequence());
    let names: Vec<u16> = wire.npcs.hire_list().iter().map(|h| h.name_id).collect();
    assert_eq!(names, [0x0D57, 0x0D59, 0x0D60]);
    // 0x77 00 opens (state 1), 0x77 06 brings the window up and resends gold (state 3), then 0x78
    // names the partner. These frames are drawn from different runs. The ordered replay below checks the label.
    let (t77, t78, t79) = (of(0x77), of(0x78), of(0x79));
    let at = |frames: &[Vec<u8>], second: u8| frames.iter().find(|f| f[1] == second).cloned().expect("live frame");
    feed(&mut wire, &world, &[at(&t77, 0), at(&t77, 6), t78[0].clone(), t79[0].clone(), t79[1].clone(), at(&t77, 5)]);
    let trade = wire.publish().trade.clone().expect("trade");
    assert_eq!(trade.window_state, 5);
    assert_eq!((trade.gold_amount, trade.partner_gold), (None, None), "no current accepted partner");
    assert_eq!((trade.partner_unit, trade.partner_name), (None, None), "no current player roster");
    assert_eq!(wire.trade.take_replies(), [super::player_trade::TradeReply { action: 8, gold: 0 }]);
    // 0x77 13: the trade is done and the window closes.
    feed(&mut wire, &world, &[vec![0x77, 0x0D]]);
    assert_eq!(wire.publish().trade.as_ref().map(|t| (t.window_state, t.closed)), Some((0, Some(0x0D))));
}

/// The same walk with the installed string tables and monster catalogue (skipped without `D2R_GAME_FILES`).
#[test]
fn live_event_text_reads_the_installed_tables() {
    let _ = d2r_assets::gamefiles::require();
    let strings = super::strings::ClassicStrings::installed();
    assert!(!strings.is_empty());
    for (id, key) in [(0xE37u16, "sysmsg1"), (0xE39, "sysmsg3"), (0xE3F, "sysmsg7"), (0xE41, "sysmsg9"), (0xE46, "chatmsg1"),
        (0xE4A, "strwhisperworked"), (0xF9A, "colorcode"), (0xFBA, "Party3"), (0xFD0, "SysmsgPlayer1"), (0x2AFC, "SOJSold")]
    {
        assert_eq!(strings.get(id), strings.key(key), "0x{id:x} {key}");
        assert!(strings.get(id).is_some(), "0x{id:x} {key} not installed");
    }
    let mut world = ClientWorld::new("Sage");
    let catalog = d2r_assets::monster_catalog::MonsterCatalog::from_active(super::strings::LANGUAGE).map(std::sync::Arc::new);
    assert!(catalog.is_some(), "installed monster catalogue");
    world.monsters = crate::monsters::MonsterRegistry::new(catalog);
    let mut wire = Wire::keeping_routes();
    walk(&mut wire, &world);
    let lines: Vec<&str> = wire.log.lines().iter().map(|l| l.text.as_str()).collect();
    // Find event lines by text to exclude ordinary chat.
    assert!(lines.contains(&"CapSorcwzavnxs joined our world. Diablo's minions grow stronger."), "{lines:?} notes {:?}", wire.log.notes);
    let kill = lines.iter().find(|l| l.starts_with("CapFrailbjmsgx was slain by ")).unwrap_or_else(|| panic!("{lines:?}"));
    assert_eq!(lines.iter().filter(|l| l.contains(" was slain by ")).count(), 1, "{lines:?}");
    eprintln!("wire installed kill line: {kill}");
    let mut wire = Wire::new();
    feed(&mut wire, &world, &hire_sequence());
    let hire: Vec<_> = wire.npcs.hire_list().iter().map(|h| h.name.clone()).collect();
    assert!(hire.len() == 3 && hire.iter().all(Option::is_some), "{hire:?}");
    eprintln!("wire installed hire names: {hire:?}");
}

/// The fixture has distinct potion frames. Assignment and death order are test controls.
#[test]
fn dynamic_vitals18_reaches_movement_before_the_wire_step() {
    use crate::play::movement::{LifeState, MovementLane};
    use d2_gs::d2gs::Position;
    use d2_gs::d2gs_messages::s2c;
    use d2_gs::skill_casts::CastPacket;
    let captured = of(0x18);
    assert_eq!(captured.len(), 3);
    for bytes in captured {
        let ServerMessage::VitalsPrediction(v) = ServerMessage::decode(&bytes).unwrap() else { panic!("0x18") };
        // Feed identical confirmed values through the independent 0x95 decoder.
        let control = ServerMessage::Vitals(s2c::Vitals {
            life: v.life, mana: v.mana, stamina: v.stamina, x: v.x, y: v.y, ..Default::default()
        }).encode();
        for frame in [&bytes, &control] {
            let (event, used) = decode_world_typed(frame).unwrap().unwrap();
            assert_eq!(used, frame.len());
            let mut world = ClientWorld::new("Sage");
            let mut lane = MovementLane::new(None, false, false);
            let mut wire = Wire::default();
            let start = Position { x: v.x + 1, y: v.y };
            let assign = WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Sage".to_vec(), position: start };
            world.apply(&assign);
            lane.observe(&assign, world.position, world.player_id, 0);
            let dead = WorldEvent::Cast(CastPacket::PlayerHit {
                unit_type: 0, unit_id: 7, hit_class: 0x09, x: start.x, y: start.y, hit_type: 0, life: 0,
            });
            lane.observe(&dead, world.position, world.player_id, 1);
            assert_eq!(lane.life, LifeState::Dead);
            for tick in [2, 3] {
                world.apply(&event);
                lane.observe(&event, world.position, world.player_id, tick);
                assert_eq!(world.position, Some(Position { x: v.x, y: v.y }), "before wire step, opcode {:02x}", frame[0]);
                assert_eq!(lane.view(std::time::Instant::now()).confirmed, Some([v.x.into(), v.y.into()]));
                assert_eq!(lane.life, LifeState::Alive);
                assert_eq!(lane.sent_moves, 0);
                assert_eq!(lane.syncs_sent, 0);
                assert!(!lane.moving());
                assert_eq!((world.hud.life, world.hud.mana, world.hud.stamina), (Some(v.life.into()), Some(v.mana.into()), Some(v.stamina.into())));
                assert_eq!(world.hud.stamina_q8[0], Some(u32::from(v.stamina) << 8));
                assert_eq!(wire.session_step(&mut world, &event, frame, tick), None);
            }
        }
    }
}

#[test]
fn dynamic_vitals18_requires_placement_and_retains_the_complete_packet() {
    use d2_gs::d2gs::Position;
    let frame = of(0x18).remove(0);
    for end in 0..frame.len() {
        assert!(decode_world_typed(&frame[..end]).unwrap().is_none());
    }
    let ServerMessage::VitalsPrediction(v) = ServerMessage::decode(&frame).unwrap() else { panic!("0x18") };
    let (event, _) = decode_world_typed(&frame).unwrap().unwrap();
    let mut world = ClientWorld::new("Sage");
    let assign = |id, class, name: &[u8]| WorldEvent::PlayerAssigned {
        id, class, name: name.to_vec(), position: Position { x: 10, y: 20 },
    };
    world.apply(&assign(99, 2, b"Other"));
    world.apply(&event);
    assert_eq!((world.position, world.hud.life, world.vitals18.as_ref()), (None, None, None));
    world.apply(&assign(7, 1, b"Sage"));
    world.apply(&event);
    assert_eq!(world.vitals18.as_ref(), Some(&v));
    assert_eq!(ServerMessage::VitalsPrediction(world.vitals18.clone().unwrap()).encode(), frame);
    world.apply(&assign(87, 1, b"Sage")); // corpse
    assert_eq!((world.player_id, world.vitals18.as_ref()), (Some(7), Some(&v)));
    world.apply(&assign(7, 2, b"Sage"));
    assert!(world.vitals18.is_none());
    assert_eq!((world.hud.life, world.hud.mana, world.hud.stamina, world.hud.stamina_q8[0]), (None, None, None, None));
    for transition in [WorldEvent::UnloadComplete, WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 }] {
        world.apply(&event);
        world.apply(&transition);
        world.apply(&event);
        assert!(world.position.is_none() && world.vitals18.is_none());
        world.apply(&assign(7, 2, b"Sage"));
        assert!(world.vitals18.is_none(), "an unplaced frame is never deferred");
    }
}

#[test]
fn dynamic_vitals18_does_not_make_a_local_death_or_respawn() {
    use crate::play::movement::{LifeState, MovementLane};
    use d2_gs::d2gs::Position;
    use d2_gs::skill_casts::CastPacket;
    let frame = of(0x18).remove(0);
    let ServerMessage::VitalsPrediction(mut v) = ServerMessage::decode(&frame).unwrap() else { panic!("0x18") };
    let p = Some(Position { x: v.x, y: v.y });
    let positive = decode_world_typed(&frame).unwrap().unwrap().0;
    v.life = 0;
    let zero = decode_world_typed(&ServerMessage::VitalsPrediction(v).encode()).unwrap().unwrap().0;
    let hit = |hit_class| WorldEvent::Cast(CastPacket::PlayerHit {
        unit_type: 0, unit_id: 7, hit_class, x: 10, y: 20, hit_type: 0, life: 0,
    });
    let mut lane = MovementLane::new(None, false, false);
    lane.observe(&zero, p, Some(7), 0);
    assert_eq!(lane.life, LifeState::Alive);
    lane.observe(&hit(0x08), p, Some(7), 1);
    lane.observe(&positive, p, Some(7), 2);
    assert_eq!(lane.life, LifeState::Dying);
    lane.observe(&hit(0x09), p, Some(7), 3);
    lane.observe(&positive, None, Some(7), 4);
    lane.observe(&positive, p, None, 5);
    lane.observe(&zero, p, Some(7), 6);
    assert_eq!(lane.life, LifeState::Dead);
    lane.request_resurrect().unwrap();
    lane.observe(&zero, p, Some(7), 7);
    assert_eq!(lane.life, LifeState::Resurrecting);
    lane.observe(&positive, p, Some(7), 8);
    assert_eq!(lane.life, LifeState::Alive);
}


#[test]
fn dynamic_vitals18_updates_the_local_aim_sample_before_the_next_monster_action() {
    use crate::monster_view::ActorKey;
    use crate::world_feed::WorldFeed;
    use d2_gs::d2gs::Position;
    use d2_gs::monsters::{ServerUnitId, OP_TARGET_ACTION};

    let mut world = ClientWorld::new("Sage");
    let mut feed = WorldFeed::new();
    let mut submit = |event: WorldEvent| {
        world.apply(&event);
        feed.on_applied_event(&event, &world);
        feed.sync(&world.monsters, 0);
    };
    let decode = |f: &[u8]| decode_world_typed(f).unwrap().unwrap().0;
    submit(WorldEvent::PlayerAssigned {
        id: 7, class: 1, name: b"Sage".to_vec(), position: Position { x: 4996, y: 5096 },
    });
    let monster = [0xac, 0x44, 0x33, 0x22, 0x11, 0x13, 0, 0x88, 0x13, 0xec, 0x13, 0x80, 0x0e, 1];
    submit(decode(&monster)); // monster at (5000,5100)
    let ServerMessage::VitalsPrediction(mut v) = ServerMessage::decode(&of(0x18)[0]).unwrap() else { panic!("0x18") };
    (v.x, v.y) = (5004, 5104);
    submit(decode(&ServerMessage::VitalsPrediction(v).encode()));
    let attack = [OP_TARGET_ACTION, 0x44, 0x33, 0x22, 0x11, 10, 0, 7, 0, 0, 0, 0];
    submit(decode(&attack));
    let key = ActorKey { id: ServerUnitId(0x11223344), spawn: 1 };
    assert_eq!(feed.actors().get(key).unwrap().aim_direction, Some(0), "opposite diagonal from assignment (32)");
}

#[test]
fn dynamic_vitals18_interleaved_with_retained_95_keeps_raw_and_uses_wire_order() {
    use d2_gs::d2gs::Position;
    let mut world = ClientWorld::new("Sage");
    world.apply(&WorldEvent::PlayerAssigned {
        id: 7, class: 1, name: b"Sage".to_vec(), position: Position { x: 1, y: 2 },
    });
    let frame = of(0x18).remove(0);
    let (dynamic, _) = decode_world_typed(&frame).unwrap().unwrap();
    world.apply(&dynamic);
    let raw = world.vitals18.clone();
    let controls = of(0x95);
    assert_eq!(controls.len(), 3);
    for f in controls {
        let (control, used) = decode_world_typed(&f).unwrap().unwrap();
        assert_eq!(used, f.len());
        let WorldEvent::Vitals { life, mana, stamina, position } = control else { panic!("0x95") };
        world.apply(&control);
        assert_eq!(world.position, Some(position));
        assert_eq!((world.hud.life, world.hud.mana, world.hud.stamina), (Some(life.into()), Some(mana.into()), Some(stamina.into())));
        assert_eq!(world.vitals18, raw);
    }
    world.apply(&dynamic);
    assert_eq!(world.position, raw.as_ref().map(|v| Position { x: v.x, y: v.y }));
}

#[test]
fn dynamic_vitals18_distant_and_duplicate_samples_follow_the_95_correction_policy() {
    use crate::play::movement::MovementLane;
    use d2_gs::d2gs::Position;
    use d2_gs::d2gs_messages::s2c;
    let frame = of(0x18).remove(0);
    let ServerMessage::VitalsPrediction(v) = ServerMessage::decode(&frame).unwrap() else { panic!("0x18") };
    let control = ServerMessage::Vitals(s2c::Vitals {
        life: v.life, mana: v.mana, stamina: v.stamina, x: v.x, y: v.y, ..Default::default()
    }).encode();
    // Strict sync reports each mismatch and keeps the displayed position.
    // `D2R_MOVE_STRICT=0` rebases after one report.
    // Both rows pin the Round 68 sync blend off; with it on (the default) the standing hero 12
    // sub-tiles from the server moves onto the server's point without a report (below the Round 69 15..=45 report).
    for (bytes, strict, blend) in [(&frame, false, false), (&control, false, false), (&frame, true, false), (&control, true, false),
        (&frame, true, true), (&control, true, true)] {
        let start = Position { x: v.x + 12, y: v.y };
        let mut world = ClientWorld::new("Sage");
        let mut lane = MovementLane::new(None, false, false);
        lane.classic_sync = true;
        lane.strict = strict;
        lane.sync_blend = blend;
        let assign = WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Sage".to_vec(), position: start };
        world.apply(&assign);
        lane.observe(&assign, world.position, world.player_id, 0);
        let event = decode_world_typed(bytes).unwrap().unwrap().0;
        for tick in 1..=3 {
            world.apply(&event);
            lane.observe(&event, world.position, world.player_id, tick);
            assert_eq!(lane.view(std::time::Instant::now()).confirmed, Some([v.x.into(), v.y.into()]));
            if blend {
                assert_eq!(lane.predicted(tick), Some([v.x.into(), v.y.into()]), "blend: the standing hero takes the server's point");
                assert_eq!(lane.syncs_sent, 0, "blend: no position report below 15 sub-tiles");
            } else if strict {
                assert_eq!(lane.predicted(tick), Some([start.x.into(), v.y.into()]), "strict: the drawn hero stays");
                assert_eq!(u64::from(lane.syncs_sent), tick, "strict: every disagreement requests a position report");
            } else {
                assert_eq!(lane.predicted(tick), Some([if tick == 1 { start.x.into() } else { v.x.into() }, v.y.into()]));
                assert_eq!(lane.syncs_sent, 1, "only the first disagreement requests a position report");
            }
        }
        let opcode = format!("0x{:02X}", bytes[0]);
        assert!(lane.log_lines.iter().any(|line| line.contains(&opcode)));
    }
}

/// Replay the trade fixture in order. Each server read is split
/// into its frames by the decoded length and goes through `ClientWorld::apply` and `Wire::session_step`; each
/// captured client trade button (0x4F 2 / 3 / 4 / 7 / 8) is issued as the window would issue it, at the same place.
/// Returns the trace lines: `<ms> s2c 77 <action> -> state <n>`, `<ms> c2s <hex> ours <hex>`, `<ms> reply <hex>`.
fn replay_trade() -> Vec<String> {
    use super::commands::WireCommand;
    use super::player_trade::TradeButton;
    const CAPTURE: &str = include_str!("fixtures/trade_duo_a.txt");
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let mut world = ClientWorld::new("TestTradeUserA");
    let mut wire = Wire::new();
    let mut trace = Vec::new();
    let (mut pending, mut bootstrap) = (Vec::new(), 1 + 1 + 8usize);
    for line in CAPTURE.lines().filter(|l| !l.starts_with('#')) {
        let mut it = line.split(' ');
        let (ms, dir, data) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let bytes: Vec<u8> = (0..data.len()).step_by(2).map(|i| u8::from_str_radix(&data[i..i + 2], 16).unwrap()).collect();
        let now_ms: u64 = ms.parse().unwrap();
        if dir == "c2s" {
            let action = u16::from_le_bytes([bytes[1], bytes[2]]);
            let gold = u32::from(u16::from_le_bytes([bytes[3], bytes[4]])) << 16 | u32::from(u16::from_le_bytes([bytes[5], bytes[6]]));
            let state = wire.trade.view().map_or(0, |v| v.window_state);
            let button = match (action, state) {
                (8, _) => TradeButton::Gold(gold),
                (4, _) => TradeButton::Accept,
                (7, _) => TradeButton::Unaccept,
                (3, _) => TradeButton::Agree,
                (2, 1) => TradeButton::CancelRequest,
                (2, 2) => TradeButton::Decline,
                (2, _) => TradeButton::Close,
                _ => continue, // not a trade button (stash and cube gold, 0x12..0x18)
            };
            let ours = wire.command(&WireCommand::Trade(button), &world).map(|m| hex(&m.encode()));
            trace.push(format!("{ms} c2s {data} ours {ours:?}"));
            continue;
        }
        // The session's bootstrap reads 0xAF, 0x00 and the 8-byte 0x01 before the world loop (`d2gs` bootstrap).
        if bootstrap > 0 {
            bootstrap = bootstrap.saturating_sub(bytes.len());
            continue;
        }
        // A read may end inside a frame: the rest waits for the next read, as in `next_world_frame`.
        pending.extend_from_slice(&bytes);
        let mut at = 0;
        while let Some((event, length)) = decode_world_typed(&pending[at..]).expect("frames") {
            let frame = &pending[at..at + length];
            world.apply(&event);
            if let Some(end) = wire.session_step(&mut world, &event, frame, now_ms) {
                trace.push(format!("{ms} end {end:?}"));
            }
            if matches!(frame[0], 0x77 | 0x78 | 0x79 | 0x92) {
                let v = wire.trade.view().unwrap_or_default();
                if frame[0] == 0x78 {
                    assert_eq!((v.partner_unit, v.partner_name.as_deref()), (Some(2), Some("TestTradeUserB")));
                } else if matches!(frame, [0x77, 0x0C | 0x0D]) {
                    assert_eq!((v.partner_unit, v.partner_name.as_deref()), (None, None));
                }
                trace.push(format!("{ms} s2c {} -> state {} gold {:?}", hex(&frame[..2.min(frame.len())]), v.window_state, v.gold_amount));
            }
            for reply in wire.take_outgoing() {
                trace.push(format!("{ms} reply {}", hex(&reply.encode())));
            }
            at += length;
        }
        pending.drain(..at);
    }
    assert!(pending.is_empty(), "unframed rest {}", hex(&pending));
    trace
}

/// Expect acceptance to send the offered 5000 gold and 0x06 to resend it.
/// The fixture driver sent zero on acceptance and omitted the resend.
#[test]
fn wire_live_trade_replay() {
    let trace = replay_trade();
    for t in &trace {
        eprintln!("{t}");
    }
    let expected = [
        "12645 s2c 7710 -> state 0 gold None",
        "15683 s2c 7715 -> state 0 gold None",
        // Trade 1: the partner joined (0x00 waiting, 0x06 both in), gold 5000, accepted, done (0x0D).
        "21451 s2c 7700 -> state 1 gold None",
        "21573 s2c 7706 -> state 3 gold None",
        "21573 reply 4f080000000000",
        "21573 s2c 7854 -> state 3 gold None",
        "22181 s2c 7706 -> state 3 gold None",
        "22181 reply 4f080000000000",
        "23055 c2s 4f080000008813 ours Ok(\"4f080000008813\")",
        "23066 s2c 7901 -> state 3 gold Some(5000)",
        "23636 c2s 4f040000000000 ours Ok(\"4f040000008813\")",
        "24761 s2c 7705 -> state 7 gold Some(5000)",
        "24761 s2c 770d -> state 0 gold None",
        // Trade 2: a new window clears the gold; accept, unaccept, close (0x0C cancelled).
        "33917 s2c 7700 -> state 1 gold None",
        "33999 s2c 7706 -> state 3 gold None",
        "33999 reply 4f080000000000",
        "33999 s2c 7854 -> state 3 gold None",
        "34568 c2s 4f040000000000 ours Ok(\"4f040000000000\")",
        "35170 c2s 4f070000000000 ours Ok(\"4f070000000000\")",
        "35209 s2c 7706 -> state 3 gold None",
        "35209 reply 4f080000000000",
        "35791 c2s 4f020000000000 ours Ok(\"4f020000000000\")",
        "35815 s2c 9200 -> state 7 gold None",
        "35815 s2c 9200 -> state 7 gold None",
        "35815 s2c 770c -> state 0 gold None",
        "141976 end GameExit",
    ];
    assert_eq!(trace, expected);
}

#[test]
fn live_automap_updates_require_a_roster_member() {
    use d2_gs::party_roster::{PlayerJoin, RosterPacket};

    let frames = of(0x90);
    assert!(!frames.is_empty());
    for frame in frames {
        let mut world = ClientWorld::new("Sage");
        let mut wire = Wire::new();
        let word = |at: usize| u32::from_le_bytes(frame[at..at + 4].try_into().unwrap());
        let player = word(1);
        feed(&mut wire, &world, std::slice::from_ref(&frame));
        assert!(wire.units.party_positions.is_empty());
        world.apply(&WorldEvent::Roster(RosterPacket::Join(PlayerJoin {
            player, class: 1, name: b"Ally".to_vec(), level: 12, party: 3, unknown_1c: 0,
            party_flags: 0, guild_flags: 0, guild_tag: Vec::new(), guild_name: Vec::new(),
        })));
        assert!(wire.units.party_positions.is_empty());
        feed(&mut wire, &world, std::slice::from_ref(&frame));
        assert_eq!(wire.units.party_positions[&player], (word(5), word(9)));
    }
}
