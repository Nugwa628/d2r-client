//! Replay remote player stat fixtures through [`Wire::on_frame`].

use std::collections::{BTreeMap, BTreeSet};

use d2_gs::d2gs_messages::ServerMessage;

use super::unit_facts::RemoteStats;
use super::{Facts, Wire};
use crate::world::ClientWorld;

const STATS: &str = d2_gs::fixtures::D2GS_LIVE_PLAYER_STATS;

fn unhex(h: &str) -> Vec<u8> {
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn raw_player_leave_retires_only_the_departing_peer() {
    use d2_gs::d2gs_messages::s2c;
    let mut world = ClientWorld::new("Sage");
    world.player_id = Some(1);
    let facts = Facts { world: &world, now_ms: 0 };
    let mut wire = Wire::new();
    for unit_id in [1, 2, 3] {
        let stat = ServerMessage::UnitStat(s2c::UnitStat { unit_id, stat: 6, value: 100 }).encode();
        wire.on_frame(&stat, &facts);
    }
    let fade = [0xa7, 0, 2, 0, 0, 0, 159];
    wire.on_frame(&fade, &facts);
    let before = wire.publish();
    assert_eq!(before.unit_states, [((0, 2), vec![159])]);
    wire.on_frame(&[0x5c, 2, 0, 0, 0], &facts);
    wire.on_frame(&fade, &facts);
    let after = wire.publish();
    assert_eq!(after.remote_players.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [1, 3]);
    assert!(after.revision > before.revision && after.unit_states.is_empty());
    assert_eq!(wire.take_life_restored(), [3]);
    wire.on_frame(&[0x5c, 1, 0, 0, 0], &facts);
    assert_eq!(wire.publish().remote_players, after.remote_players);
}

#[test]
fn departed_peer_fade_and_stats_do_not_follow_the_next_reveal() {
    use d2_gs::d2gs::decode_world_typed;
    use d2_gs::d2gs_messages::s2c;
    let stat = |stat, value| ServerMessage::UnitStat(s2c::UnitStat { unit_id: 2, stat, value }).encode();
    let fade = [0xa7, 0, 2, 0, 0, 0, 159];
    let mut world = ClientWorld::new("Sage");
    world.player_id = Some(1);
    let facts = Facts { world: &world, now_ms: 0 };
    let receive = |wire: &mut Wire, bytes: &[u8]| {
        let (event, used) = decode_world_typed(bytes).unwrap().unwrap();
        assert_eq!(used, bytes.len());
        wire.on_world(&event, bytes, &facts);
    };
    for boundary in [
        &[0x5c, 2, 0, 0, 0][..], &[0x05], &[0x03, 1, 1, 0, 0, 0, 40, 0, 0, 0, 0, 0], &[0x0a, 0, 2, 0, 0, 0],
    ] {
        let mut wire = Wire::new();
        receive(&mut wire, &stat(68, 120));
        receive(&mut wire, &stat(6, 100));
        receive(&mut wire, &fade);
        receive(&mut wire, &[0x0a, 1, 2, 0, 0, 0]);
        receive(&mut wire, &[0x1b, 0xff, 0]);
        let before = wire.publish();
        assert_eq!(before.unit_states, [((0, 2), vec![159])]);
        assert_eq!(before.remote_players[0].1.attack_rate, Some(120));
        receive(&mut wire, boundary);
        let after = wire.publish();
        assert!(after.revision > before.revision && after.remote_players.is_empty(), "{boundary:?}");
        assert!(after.unit_states.is_empty());
        assert!(wire.take_life_restored().is_empty());
        // Until the next 0x20, this numeric ID cannot authorize a player state.
        receive(&mut wire, &fade);
        assert!(wire.publish().unit_states.is_empty());
        receive(&mut wire, &stat(68, 100));
        receive(&mut wire, &[0xaa, 0, 2, 0, 0, 0, 8, 0xff]);
        assert!(wire.publish().unit_states.is_empty());
        receive(&mut wire, &fade);
        assert_eq!(wire.publish().unit_states, [((0, 2), vec![159])]);
    }
}

#[test]
fn wire_live_remote_player_stats_through_the_client() {
    let world = ClientWorld::new("CapDuo");
    let facts = Facts { world: &world, now_ms: 0 };
    let mut summary = Vec::new();
    for session in ["duoA15", "duoB15", "uber22"] {
        let mut wire = Wire::new();
        let (mut local, mut roster, mut corpses) = (None, BTreeMap::new(), BTreeSet::new());
        for line in STATS.lines().filter(|l| l.split(' ').next() == Some(session)) {
            let frame = unhex(line.split(' ').nth(2).unwrap());
            match ServerMessage::decode(&frame) {
                Ok(ServerMessage::GameHandshake(m)) => local = Some(m.unit_id),
                Ok(ServerMessage::PlayerJoined(m)) => {
                    roster.insert(m.unit_id, i32::from(m.level));
                }
                _ if frame[0] == 0x74 => {
                    corpses.insert(u32::from_le_bytes(frame[6..10].try_into().unwrap()));
                }
                _ => {}
            }
            wire.on_frame(&frame, &facts);
        }
        let view = wire.publish();
        assert!(local.is_some() && view.remote_players.iter().all(|(id, _)| Some(*id) != local), "{session}: never the own player");
        for &(id, s) in &view.remote_players {
            if corpses.contains(&id) {
                let zero = Some(0);
                assert_eq!(s, RemoteStats { velocity_percent: zero, attack_rate: zero, level: zero, strength: zero, dexterity: zero, life: None }, "{session} corpse {id}");
            } else {
                assert_eq!((s.velocity_percent, s.attack_rate), (Some(100), Some(100)), "{session} {id}");
                assert_eq!(s.level, roster.get(&id).copied(), "{session} {id}: the 0x20 level is the roster level");
                assert!(s.strength.is_some() && s.dexterity.is_some(), "{session} {id}");
            }
            summary.push((session, id, corpses.contains(&id)));
        }
        // 0x0A of a player drops its stats (and changes the view); of a monster with the same id, nothing.
        let before = view.revision;
        let (first, _) = view.remote_players[0];
        let remove = |unit_type: u8| [&[0x0A, unit_type][..], &first.to_le_bytes()].concat();
        wire.on_frame(&remove(1), &facts);
        assert_eq!(wire.publish().remote_players.len(), view.remote_players.len(), "{session}: a monster 0x0A");
        wire.on_frame(&remove(0), &facts);
        let after = wire.publish();
        assert!(after.revision > before && after.remote_players.iter().all(|(id, _)| *id != first), "{session}: player 0x0A");
    }
    assert_eq!(
        summary,
        [("duoA15", 2, false), ("duoA15", 3, true), ("duoB15", 1, false), ("duoB15", 3, true), ("uber22", 2, true), ("uber22", 3, true), ("uber22", 4, true)]
    );
}

/// A synthetic 0x57 becomes `Effect::MonsterKind` only if byte 5 is 1.
/// Bytes 8 through 10 are modifiers and the word at byte 12 is the champion flag.
#[test]
fn wire_monster_kind_0x57_effect() {
    let world = ClientWorld::new("CapDuo");
    let facts = Facts { world: &world, now_ms: 0 };
    let frame = |unit_type: u8| [&[0x57][..], &7u32.to_le_bytes(), &[unit_type], &0xBEEFu16.to_le_bytes(), &[1, 8, 0, 0], &1u16.to_le_bytes()].concat();
    assert_eq!(frame(1).len(), 14);
    let mut wire = Wire::new();
    let effects = wire.on_frame(&frame(1), &facts);
    assert_eq!(effects, vec![super::Effect::MonsterKind { unit_id: 7, name_seed: 0xBEEF, umods: [1, 8, 0], champion: true }]);
    assert!(wire.on_frame(&frame(0), &facts).is_empty());
}

/// W4.2 hints: authored 0xA4 (3 bytes: opcode, monstats word) and 0x7E (5 bytes) frames reach the view once each; a repeated 0xA4 id
/// changes nothing.
#[test]
fn wire_loader_hints_0xa4_0x7e() {
    let world = ClientWorld::new("CapDuo");
    let facts = Facts { world: &world, now_ms: 0 };
    let mut wire = Wire::new();
    let precache = |id: u16| {
        let mut f = vec![0xA4];
        f.extend(id.to_le_bytes());
        f.resize(3, 0);
        f
    };
    wire.on_frame(&precache(5), &facts);
    let first = wire.publish();
    wire.on_frame(&precache(5), &facts);
    assert_eq!(wire.publish().revision, first.revision);
    wire.on_frame(&precache(2), &facts);
    let mut cof = vec![0x7E];
    cof.resize(5, 0);
    wire.on_frame(&cof, &facts);
    let view = wire.publish();
    assert_eq!((view.precache_monsters.as_slice(), view.cof_loads), (&[2u16, 5][..], 1));
}

/// A two-byte 0x61 (opcode and cutscene id) requires one 0x48 reply when no video plays.
#[test]
fn wire_cinematic_0x61_answers_0x48() {
    use d2_gs::d2gs_messages::{c2s, ClientMessage};
    let world = ClientWorld::new("CapDuo");
    let facts = Facts { world: &world, now_ms: 0 };
    let mut wire = Wire::new();
    let frame = [0x61, 2];
    let (event, used) = d2_gs::d2gs::decode_world_typed(&frame).unwrap().unwrap();
    assert_eq!(used, 2);
    wire.on_world(&event, &frame, &facts);
    assert_eq!(wire.publish().cinematic, Some(2));
    let sent = wire.take_outgoing();
    assert_eq!(sent, vec![ClientMessage::TurnOffBusyState(c2s::TurnOffBusyState {})]);
    assert_eq!(sent[0].encode(), [0x48]);
}

/// A 0x9C PutInContainer ring with flags 0x00800002 is bought (0x2) and unidentified.
/// Request identification once before applying it. Skip known and identified items.
#[test]
fn wire_bought_item_asks_0x37_once() {
    use d2_gs::d2gs_messages::{c2s, ClientMessage};
    let mut world = ClientWorld::new("CapDuo");
    world.player_id = Some(1);
    let mut wire = Wire::new();
    let frame = unhex("9c041610ef0100000200800065000c2297e60682311d");
    let (event, used) = d2_gs::d2gs::decode_world(&frame).unwrap().unwrap();
    assert_eq!(used, frame.len());
    wire.before_world(&world, &event);
    world.apply(&event);
    wire.before_world(&world, &event);
    assert_eq!(wire.take_outgoing(), vec![ClientMessage::GambleIdentify(c2s::GambleIdentify { item_id: 0x1EF })]);
    assert_eq!(ClientMessage::GambleIdentify(c2s::GambleIdentify { item_id: 0x1EF }).encode(), unhex("37ef010000"));
    // The same frame for a new id with IDENTIFIED set (a store item): no request.
    let mut identified = frame.clone();
    identified[4] = 0xF0;
    identified[8] |= 0x10;
    let (event, _) = d2_gs::d2gs::decode_world(&identified).unwrap().unwrap();
    wire.before_world(&world, &event);
    assert!(wire.take_outgoing().is_empty());
}

/// Apply Charsi (unit 9, class 0x9A), then 0x91, an empty 0x27 and 0x28.
/// The return greeting sends one 0x4D with the class id.
/// A second interaction (after 0x62) greets no more; the live 0x27 with a type 0 message takes the talk path instead.
#[test]
fn wire_greeting_0x28_sends_0x4d_once() {
    use d2_gs::d2gs_messages::{c2s, ClientMessage};
    const LIVE: &str = d2_gs::fixtures::D2GS_LIVE;
    let live = |prefix: &str| LIVE.lines().filter_map(|l| l.strip_prefix("s2c ")).find(|h| h.starts_with(prefix)).map(unhex).unwrap();
    let mut world = ClientWorld::new("CapDuo");
    world.player_id = Some(1);
    let charsi = live("ac090000009a00");
    let (event, _) = d2_gs::d2gs::decode_world_typed(&charsi).unwrap().unwrap();
    world.apply(&event);
    assert_eq!(crate::npc_menu_view::class_of(&world.monsters)(9), Some(0x9A));
    let interaction = live("28010900");
    let talk_messages = live("2701090000");
    let mut flags = vec![0x91, 0];
    flags.extend(0x9Au16.to_le_bytes());
    flags.resize(26, 0);
    let no_messages = [&[0x27, 1][..], &9u32.to_le_bytes(), &[0; 34]].concat();
    let stop = [&[0x62, 1][..], &9u32.to_le_bytes(), &[0]].concat();
    let run = |wire: &mut Wire, frames: &[&[u8]]| {
        let facts = Facts { world: &world, now_ms: 0 };
        for frame in frames {
            let (event, used) = d2_gs::d2gs::decode_world_typed(frame).unwrap().unwrap();
            assert_eq!(used, frame.len(), "0x{:02x}", frame[0]);
            wire.on_world(&event, frame, &facts);
        }
        wire.take_outgoing().into_iter().filter(|m| matches!(m, ClientMessage::PlayNpcMessage(_))).collect::<Vec<_>>()
    };
    let mut wire = Wire::new();
    let sent = run(&mut wire, &[&flags, &no_messages, &interaction]);
    assert_eq!(sent, vec![ClientMessage::PlayNpcMessage(c2s::PlayNpcMessage { monstats: 0x9A })]);
    assert_eq!(sent[0].encode(), [0x4D, 0x9A, 0x00]);
    assert_eq!(wire.publish().greeting, Some((1, super::greeting::Greeting { class: 0x9A, mode: 2 })));
    assert!(run(&mut wire, &[&stop, &flags, &no_messages, &interaction]).is_empty());
    // A fresh session with the live 0x27 (one type 0 message): the quest talk path, no greeting.
    let mut fresh = Wire::new();
    assert!(run(&mut fresh, &[&flags, &talk_messages, &interaction]).is_empty());
    assert_eq!(fresh.publish().greeting, None);
}

/// The classic 0x59 before the NPC interaction (`npc_stop`): live Charsi (0xAC) at its registry position.
#[test]
fn wire_npc_stop_0x59_names_the_registry_position() {
    const LIVE: &str = d2_gs::fixtures::D2GS_LIVE;
    let charsi = LIVE.lines().filter_map(|l| l.strip_prefix("s2c ")).find(|h| h.starts_with("ac090000009a00")).map(unhex).unwrap();
    let mut world = ClientWorld::new("CapDuo");
    world.player_id = Some(1);
    let (event, _) = d2_gs::d2gs::decode_world_typed(&charsi).unwrap().unwrap();
    world.apply(&event);
    let at = world.monsters.get(d2_gs::monsters::ServerUnitId(9)).unwrap().position;
    // 0xAC: type, id, class u16, x u16, y u16 after the opcode.
    assert_eq!((at.x, at.y), (u16::from_le_bytes([charsi[7], charsi[8]]), u16::from_le_bytes([charsi[9], charsi[10]])));
    let mut wire = Wire::new();
    let stop = wire.npc_stop(&world, 9).expect("known NPC");
    let mut expected = vec![0x59, 1, 0, 0, 0, 9, 0, 0, 0];
    expected.extend(u32::from(at.x).to_le_bytes());
    expected.extend(u32::from(at.y).to_le_bytes());
    assert_eq!(stop.encode(), expected);
    assert_eq!(stop.encode().len(), 17, "0x59 stop packet size");
    assert!(wire.npc_stop(&world, 77).is_none(), "an unknown unit sends nothing");
}
