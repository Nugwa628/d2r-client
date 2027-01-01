//! The direct success is consumed before any later roster or room packet.
//! Use per-test capabilities and sound rows so parallel classic sessions stay classic.
use super::{WarlockSuccess, Wire};
use crate::cast_sounds::{CastSounds, SKILLS_TXT, WarlockStartSounds, other_cast_sounds_from_rows};
use crate::world::ClientWorld;
use d2_gs::d2gs::{WorldEvent, decode_world_typed};
use d2_gs::d2r::{self, ALL_CAPABILITIES};

const ENGORGE: [u8; 15] = [0xe2, 8, 0, 0, 0, 0x7b, 1, 1, 0, 0, 0, 21, 0, 0, 0];
const BLOOD_BOIL: [u8; 15] = [0xe2, 8, 0, 0, 0, 0x7c, 1, 2, 0, 0, 0, 24, 0, 0, 0];
const CONSUME: [u8; 15] = [0xe2, 8, 0, 0, 0, 0x7d, 1, 4, 0, 0, 0, 22, 0, 0, 0];
const BIND: [u8; 15] = [0xe2, 9, 0, 0, 0, 0x7e, 1, 5, 0, 0, 0, 23, 0, 0, 0];
const ROSTER: [u8; 16] = [0xe1, 9, 0, 0, 0, 1, 23, 0, 0, 0, 19, 0, 0x7e, 1, 3, 1];

fn receive(wire: &mut Wire, world: &mut ClientWorld, raw: &[u8]) -> Option<WarlockSuccess> {
    let event = match raw[0] {
        0xe1 | 0xe2 => {
            assert_eq!(d2r::frame_len(raw).unwrap(), Some(raw.len()));
            WorldEvent::Other(raw[0])
        }
        _ => {
            let (event, used) = decode_world_typed(raw).unwrap().unwrap();
            assert_eq!(used, raw.len());
            event
        }
    };
    world.apply(&event);
    wire.observe_native(&event, raw, ALL_CAPABILITIES, &world.monsters, |_| panic!());
    let live = wire.take_warlock_success();
    assert_eq!(wire.take_warlock_success(), None);
    live
}

#[test]
fn warlock_accept_direct_success_selects_the_installed_start_once() {
    let files = d2r_assets::gamefiles::require();
    let skills = d2r_audio::tables::Tsv::parse(&files.read(SKILLS_TXT).unwrap());
    let mut rows = CastSounds::installed().unwrap().clone();
    let mut starts = WarlockStartSounds::default();
    let mut world = ClientWorld::new("Ash");
    let mut wire = Wire::new();

    let empty = [0xe1, 9, 0, 0, 0, 0];
    assert_eq!(receive(&mut wire, &mut world, &empty), None);
    for (frame, owner, skill, serial, target) in [
        (ENGORGE, 8, 379u16, 1, 21),
        (CONSUME, 8, 381, 4, 22),
        (BIND, 9, 382, 5, 23),
    ] {
        for cut in 0..frame.len() {
            assert_eq!(d2r::frame_len(&frame[..cut]).unwrap(), None);
        }
        let success = receive(&mut wire, &mut world, &frame).unwrap();
        assert_eq!(
            (success.owner_id, success.skill_id, success.serial, success.target_id),
            (owner, skill, serial, target)
        );
        // Missing target graphics must not silence an accepted spell.
        assert_eq!(success.target_spawn, None);
        let id = skill.to_string();
        let row = skills
            .rows
            .iter()
            .find(|r| skills.get(r, "*Id").trim() == id.as_str())
            .unwrap();
        let cue = skills.get(row, "stsound").trim();
        assert!(!cue.is_empty());
        assert_eq!(
            starts.take_native_start_for_test(&mut rows, ALL_CAPABILITIES, success),
            Some(cue)
        );
        assert!(rows.at_send(Some(7), skill.into(), None).play.is_empty());
        assert!(other_cast_sounds_from_rows(&rows, &world.items, Some(7), owner, skill.into()).is_empty());
        let refresh: &[u8] = if skill == 382 { &ROSTER } else { &empty };
        assert_eq!(receive(&mut wire, &mut world, refresh), None);
        assert_eq!(receive(&mut wire, &mut world, &frame), None);
        let cached = *wire.publish_current().native.warlock_successes.back().unwrap();
        assert_eq!(
            starts.take_native_start_for_test(&mut rows, ALL_CAPABILITIES, cached),
            None
        );
    }
    assert_eq!(wire.publish_current().native.warlock_successes.len(), 3);
    let mut joined = Wire::new();
    assert_eq!(receive(&mut joined, &mut world, &ROSTER), None);
    assert!(joined.publish_current().native.warlock_successes.is_empty());
}

#[cfg(feature = "world")]
#[test]
fn warlock_accept_pet_updates_precede_success_and_roster_follows() {
    use crate::world_feed::warlock::Feed;
    use d2_gs::d2gs::Position;
    use d2_gs::monsters::ServerUnitId;
    use d2_gs::unit_states::StateMessage;
    use d2r_render::world_frame::{
        server_key,
        warcry_recipients::{Recipient, WarlockAction},
    };

    let mut world = ClientWorld::new("Ash");
    let mut wire = Wire::new();
    let mut feed = Feed::default();
    let me = Recipient::Local { id: 8, assignment: 1 };
    let peer = Recipient::OtherPlayer { id: 9, generation: 1 };
    feed.success(receive(&mut wire, &mut world, &ENGORGE).unwrap(), Some(me), &world);
    assert!(feed.is_empty());

    // Consume can send repeated pet removals before E2. Only a separate player
    // state application starts the layer, even when the target has left view.
    let summon = [0xe1, 8, 0, 0, 0, 1, 22, 0, 0, 0, 0xe6, 2, 0x75, 1, 3, 0];
    let lost = [0x7a, 0, 0, 0, 0, 0, 0, 0, 0, 22, 0, 0, 0];
    assert_eq!(receive(&mut wire, &mut world, &summon), None);
    assert!(wire.publish_current().native.warlock_state.contains_key(&8));
    for _ in 0..3 {
        assert_eq!(receive(&mut wire, &mut world, &lost), None);
    }
    assert!(!wire.publish_current().native.warlock_state.contains_key(&8));
    let consumed = receive(&mut wire, &mut world, &CONSUME).unwrap();
    assert_eq!((consumed.target_id, consumed.target_spawn), (22, None));
    feed.success(consumed, Some(me), &world);
    assert!(feed.is_empty());
    let state = StateMessage::On {
        unit_type: 0,
        unit_id: 8,
        state: 208,
    };
    feed.state(&state, me, &world);
    let active = feed.snapshot(|_| true);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].action, WarlockAction::ConsumeApplied);
    assert!(active[0].take());

    // Bind converts the live monster in place. The owner update can arrive
    // before E2 and a full roster in the very same read can arrive after it.
    let assign = [0xac, 23, 0, 0, 0, 19, 0, 121, 0, 133, 0, 128, 14, 1];
    let gained = [0x7a, 1, 21, 19, 0, 9, 0, 0, 0, 23, 0, 0, 0];
    assert_eq!(receive(&mut wire, &mut world, &assign), None);
    let spawn = world.monsters.get(ServerUnitId(23)).unwrap().spawn;
    assert_eq!(receive(&mut wire, &mut world, &gained), None);
    assert!(world.pets.assignment(23).is_some());
    let bytes = [BIND.as_slice(), ROSTER.as_slice()].concat();
    let boundary = d2r::frame_len(&bytes).unwrap().unwrap();
    let bound = receive(&mut wire, &mut world, &bytes[..boundary]).unwrap();
    assert_eq!(bound.target_spawn, Some(spawn));
    assert_eq!(bound.target_position, Some(Position { x: 121, y: 133 }));
    feed.success(bound, Some(peer), &world);
    assert_eq!(receive(&mut wire, &mut world, &bytes[boundary..]), None);
    assert!(wire.publish_current().native.warlock_state[&9].minions[0].bound);
    assert_eq!(receive(&mut wire, &mut world, &BIND), None);
    let claims = feed.snapshot(|_| true);
    assert_eq!(claims.len(), 2);
    assert!(!claims[0].take());
    assert_eq!(claims[1].owner, peer);
    assert_eq!(
        claims[1].action,
        WarlockAction::BindOpened {
            target: server_key(spawn, 23).unwrap()
        }
    );
    assert!(claims[1].take());
    assert!(!feed.snapshot(|_| true)[1].take());
}

#[test]
fn warlock_accept_blood_boil_success_captures_target_without_replaying_start_sound() {
    use d2_gs::d2gs::Position;
    use d2_gs::monsters::ServerUnitId;

    let mut world = ClientWorld::new("Ash");
    let mut wire = Wire::new();
    let assign = [0xac, 24, 0, 0, 0, 0xe6, 2, 111, 0, 122, 0, 128, 14, 1];
    assert_eq!(receive(&mut wire, &mut world, &assign), None);
    let spawn = world.monsters.get(ServerUnitId(24)).unwrap().spawn;

    for cut in 0..BLOOD_BOIL.len() {
        assert_eq!(d2r::frame_len(&BLOOD_BOIL[..cut]).unwrap(), None);
    }
    let boiled = receive(&mut wire, &mut world, &BLOOD_BOIL).unwrap();
    assert_eq!(
        (boiled.owner_id, boiled.skill_id, boiled.serial, boiled.target_id),
        (8, 380, 2, 24)
    );
    assert_eq!(boiled.target_spawn, Some(spawn));
    assert_eq!(boiled.target_position, Some(Position { x: 111, y: 122 }));
    // Replaying the same serial is ignored.
    assert_eq!(receive(&mut wire, &mut world, &BLOOD_BOIL), None);
    assert_eq!(wire.publish_current().native.warlock_successes.len(), 1);

    // Blood Boil does not set `stsuccessonly = 1`, so `at_send` plays `stsound` immediately and
    // `WarlockStartSounds` must not replay it when the 0xE2 confirmation arrives.
    let classes = b"Code\nama\nsor\nnec\npal\nbar\ndru\nass\nwar\n";
    let skills = b"*Id\tskill\tcharclass\tstsound\tstsoundclass\tstsounddelay\tstsuccessonly\tpassive\n380\tBlood Boil\twar\tWarlock_Skill_Blood_Boil_Cast_01\t\t\t\t\n";
    let mut rows = CastSounds::parse(skills, classes).unwrap();
    assert_eq!(rows.at_send(Some(7), 380, None).play, ["Warlock_Skill_Blood_Boil_Cast_01"]);
    let mut starts = WarlockStartSounds::default();
    assert_eq!(starts.take_native_start_for_test(&mut rows, ALL_CAPABILITIES, boiled), None);
}

#[cfg(feature = "world")]
#[test]
fn warlock_accept_blood_boil_confirms_individual_demons_and_rejects_reuse() {
    use crate::world_feed::warlock::Feed;
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
    use d2r_render::world_frame::{
        server_key,
        warcry_recipients::{Recipient, WarlockAction},
    };

    let mut world = ClientWorld::new("Ash");
    let mut wire = Wire::new();
    let mut feed = Feed::default();
    let me = Recipient::Local {
        id: 8,
        assignment: 1,
    };
    let peer = Recipient::OtherPlayer {
        id: 9,
        generation: 1,
    };
    let assign = |id, class: u16| {
        let [lo, hi] = class.to_le_bytes();
        [0xac, id, 0, 0, 0, lo, hi, 111, 0, 122, 0, 128, 14, 1]
    };
    let event = |serial, owner, id| {
        let mut frame = BLOOD_BOIL;
        frame[1] = owner;
        frame[7] = serial;
        frame[11] = id;
        frame
    };
    for (id, class) in [(24, 742), (25, 743), (26, 744), (27, 19)] {
        assert_eq!(receive(&mut wire, &mut world, &assign(id, class)), None);
    }
    let gained = [0x7a, 1, 20, 0xe7, 2, 8, 0, 0, 0, 25, 0, 0, 0];
    assert_eq!(receive(&mut wire, &mut world, &gained), None);
    assert!(world.pets.assignment(25).is_some());
    // One cast can confirm two of three nearby demons. The first claim has
    // no pet roster row, the second has the matching one.
    let first = receive(&mut wire, &mut world, &BLOOD_BOIL).unwrap();
    let second = receive(&mut wire, &mut world, &event(3, 8, 25)).unwrap();
    for success in [first, second, first, second] {
        feed.success(success, Some(me), &world);
    }
    assert_eq!(receive(&mut wire, &mut world, &event(3, 8, 25)), None);
    let queued = feed.snapshot(|_| true);
    assert_eq!(queued.len(), 2);
    for (command, success) in queued.iter().zip([first, second]) {
        assert_eq!(command.owner, me);
        assert_eq!(command.received, success.received);
        assert_eq!(
            command.action,
            WarlockAction::BloodBoil {
                target: server_key(success.target_spawn.unwrap(), success.target_id).unwrap(),
            }
        );
        assert_eq!(command.action.applied_state(), None);
    }
    // A real peer cannot claim another player's known pet, nor can a
    // non-demon or unresolved GUID stand in for an accepted target.
    for (serial, id) in [(4, 25), (5, 27), (6, 28)] {
        let bad = receive(&mut wire, &mut world, &event(serial, 9, id)).unwrap();
        feed.success(bad, Some(peer), &world);
    }
    assert_eq!(feed.snapshot(|_| true), queued);
    let old = ServerUnitId(24);
    wire.warlock.remember_removed(&world.monsters, old);
    world.apply(&WorldEvent::Monster(MonsterPacket::Removed {
        unit: UnitRef {
            unit_type: 1,
            id: old,
        },
    }));
    feed.retain_live(&world, |_| true);
    assert!(!queued[0].take());
    let removed = receive(&mut wire, &mut world, &event(7, 8, 24)).unwrap();
    assert_eq!(removed.target_spawn, first.target_spawn);
    feed.success(removed, Some(me), &world);
    assert_eq!(receive(&mut wire, &mut world, &assign(24, 742)), None);
    let new_spawn = world.monsters.get(old).unwrap().spawn;
    assert_ne!(Some(new_spawn), first.target_spawn);
    feed.success(
        WarlockSuccess {
            serial: 8,
            ..removed
        },
        Some(me),
        &world,
    );
    let replay = feed.snapshot(|_| true);
    assert_eq!(replay.len(), 1);
    assert!(queued[1].take());
    assert!(!replay[0].take());
    feed.retain_live(&world, |_| true);
    let fresh = receive(&mut wire, &mut world, &event(9, 9, 24)).unwrap();
    feed.success(fresh, Some(peer), &world);
    let held = feed.snapshot(|_| true);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].owner, peer);
    assert_eq!(
        held[0].action,
        WarlockAction::BloodBoil {
            target: server_key(new_spawn, 24).unwrap()
        }
    );
    let other_pet = [0x7a, 1, 20, 0xe6, 2, 8, 0, 0, 0, 24, 0, 0, 0];
    assert_eq!(receive(&mut wire, &mut world, &other_pet), None);
    feed.retain_live(&world, |_| true);
    assert!(!held[0].take());
    feed.clear();
    feed.success(fresh, Some(peer), &world);
    assert!(feed.is_empty());
}
