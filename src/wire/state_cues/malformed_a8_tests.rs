use d2_gs::d2gs::{WorldEvent, decode_world_typed};
use d2_gs::unit_states::{StateError, StateMessage, StateStat, decode_state_message};

use super::{StateCues, StateRow, StateRows};
use crate::resistance_feed::ResistanceFeed;
use crate::wire::Facts;
use crate::world::ClientWorld;

const HERO: u32 = 45;
const OTHER: u32 = 46;
const MEDITATION: u8 = 48;
const MEDITATION_ROW: &str = "paladin_aura_meditation";

fn world() -> ClientWorld {
    let mut world = ClientWorld::new("A8 control");
    world.player_id = Some(HERO);
    world.resistance = ResistanceFeed::parse(concat!(
        "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n",
        "authored_43\t43\t1\t25\t4\t0\t0\t0\t\t\t\t\n",
        "authored_44\t44\t0\t16\t0\t0\t0\t0\t\t\t\t\n",
        "authored_45\t45\t0\t33\t0\t0\t0\t0\t\t\t\t\n",
    )).unwrap();
    world
}

fn rows() -> StateRows {
    let mut rows = vec![StateRow::default(); 66];
    for (state, name, on, hold) in [
        (17, "state_17", "length_17", "length_17_overlay"),
        (48, "meditation", MEDITATION_ROW, "meditationfront"),
        (65, "state_65", "state_65_on", "state_65_overlay"),
    ] {
        let row = &mut rows[state];
        row.name = name.into();
        row.on = Some(on.into());
        row.overlay.aura = true;
        row.overlay.holds.push(hold.into());
    }
    StateRows(rows)
}

fn stat_bytes(fields: &[(u32, usize)]) -> Vec<u8> {
    let bit_count = fields.iter().map(|&(_, width)| width).sum::<usize>();
    let mut bytes = vec![0_u8; bit_count.div_ceil(8)];
    let mut pos = 0;
    for &(value, width) in fields {
        for bit in 0..width {
            bytes[pos / 8] |= (((value >> bit) & 1) as u8) << (pos % 8);
            pos += 1;
        }
    }
    bytes
}

fn a8(id: u32, state: u8, stats: &[u8]) -> Vec<u8> {
    let len = u8::try_from(8 + stats.len()).unwrap();
    [&[0xA8, 0][..], &id.to_le_bytes(), &[len, state], stats].concat()
}

fn valid_17(id: u32, state: u8) -> Vec<u8> {
    let stats = stat_bytes(&[(43, 9), (7, 4), ((1 << 25) - 124, 25), (44, 9), (32_123, 16), (0x1FF, 9)]);
    let frame = a8(id, state, &stats);
    assert_eq!(frame.len(), 17);
    frame
}

#[test]
fn wire_malformed_a8_rejects_all_unqualified_state_and_cues() {
    let world = world();
    let facts = Facts { world: &world, now_ms: 0 };
    let rows = rows();
    let mut cues = StateCues::default();
    let malformed = [
        // The size and the declared state both name a cued state in these controls.
        (a8(HERO, MEDITATION, &[0; 9]), StateError::UnknownWidth(0)),
        (a8(HERO, 65, &[0; 40]), StateError::UnknownWidth(0)),
        (a8(HERO, MEDITATION, &stat_bytes(&[(45, 9)])), StateError::Width(45)),
        (a8(HERO, MEDITATION, &[0xFF]), StateError::Truncated),
        (vec![0xA8, 0, HERO as u8, 0, 0, 0, 7], StateError::BadSize(7)),
        (valid_17(HERO, MEDITATION)[..16].to_vec(), StateError::Short),
    ];
    for (index, (bytes, error)) in malformed.iter().enumerate() {
        assert_eq!(decode_state_message(bytes, |s| world.resistance.send_width(s)), Err(error.clone()));
        assert!(!cues.on_frame(bytes, &facts, |_| panic!("a malformed state must not reach recipient admission"), Some(&rows), true));
        assert_eq!(cues.unreadable as usize, index + 1);
        assert_eq!(cues.dropped, 0);
        assert!(cues.units.is_empty() && cues.sounds.is_empty() && cues.overlays.is_empty());
    }

    let valid = valid_17(HERO, MEDITATION);
    let mut ambiguous = valid.clone();
    ambiguous.extend([0xA9, 0, HERO as u8, 0, 0, 0, MEDITATION]);
    assert_eq!(decode_state_message(&ambiguous, |s| world.resistance.send_width(s)).unwrap().1, 17);
    assert!(!cues.on_frame(&ambiguous, &facts, |_| false, Some(&rows), true));
    assert_eq!(cues.unreadable, 7);
    assert!(cues.units.is_empty() && cues.sounds.is_empty() && cues.overlays.is_empty());

    assert!(cues.on_frame(&valid, &facts, |_| false, Some(&rows), true));
    let expected = (cues.units.clone(), cues.sounds.clone(), cues.overlays.clone());
    for (bytes, _) in &malformed {
        assert!(!cues.on_frame(bytes, &facts, |_| false, Some(&rows), true));
        assert_eq!((&cues.units, &cues.sounds, &cues.overlays), (&expected.0, &expected.1, &expected.2));
    }
}

#[test]
fn wire_malformed_a8_retains_exact_typed_recipients_refresh_reenable_and_stream_cursor() {
    let mut world = world();
    // Own-aura cue plays once per unbroken selection of the hero's aura (Meditation, skill 120),
    // and replays cleanly after leaving and re-enabling the aura.
    world.hud.right_skill = Some(120);
    let rows = rows();
    let mut cues = StateCues::default();
    let invalid = a8(HERO, MEDITATION, &[0; 9]);
    let valid = valid_17(HERO, MEDITATION);
    let other = valid_17(OTHER, 65);
    let off = [0xA9, 0, HERO as u8, 0, 0, 0, MEDITATION];
    let stream = [invalid.as_slice(), &valid, &valid, &other, &off, &valid].concat();
    assert!(decode_world_typed(&stream[..16]).unwrap().is_none());
    let mut offset = 0;
    for (step, want) in [invalid.as_slice(), &valid, &valid, &other, &off, &valid].iter().enumerate() {
        if step == 4 {
            world.hud.right_skill = None;
        } else if step == 5 {
            world.hud.right_skill = Some(120);
        }
        let facts = Facts { world: &world, now_ms: 0 };
        let (WorldEvent::UnitState(frame), len) = decode_world_typed(&stream[offset..]).unwrap().unwrap() else { panic!("expected a framed state") };
        assert_eq!((&frame[..], len), (*want, want.len()));
        assert_eq!(cues.on_frame(&frame, &facts, |id| id == OTHER, Some(&rows), true), !matches!(step, 0 | 2));
        offset += len;
    }
    let facts = Facts { world: &world, now_ms: 0 };
    assert_eq!(offset, stream.len());
    assert_eq!(cues.unreadable, 1);
    assert_eq!(cues.units[&(0, HERO)].iter().copied().collect::<Vec<_>>(), [u16::from(MEDITATION)]);
    assert_eq!(cues.units[&(0, OTHER)].iter().copied().collect::<Vec<_>>(), [65]);
    assert_eq!(cues.sounds, [MEDITATION_ROW, "state_65_on", MEDITATION_ROW]);
    assert_eq!(cues.overlays.len(), 5); // first, refresh, other, off, re-enable

    let new_unit = valid_17(OTHER + 1, MEDITATION);
    assert!(!cues.on_frame(&new_unit, &facts, |id| id == OTHER, Some(&rows), true));
    assert_eq!(cues.dropped, 1);
    assert_eq!(cues.sounds.len(), 3);
    assert_eq!(cues.overlays.len(), 5);
    assert_eq!(decode_state_message(&valid, |s| world.resistance.send_width(s)), Ok((
        StateMessage::Set { unit_type: 0, unit_id: HERO, state: MEDITATION.into(), stats: vec![
            StateStat { stat: 43, param: 7, value: -124 }, StateStat { stat: 44, param: 0, value: 32_123 },
        ] }, 17,
    )));
}
