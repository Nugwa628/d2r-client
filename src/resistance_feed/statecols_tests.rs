//! The server's state lists are read with the 1.14d itemstatcost.txt only.
//!
//! - The join vectors cover six weapon mastery states for a Barbarian with level 20 masteries
//!   (unit type 0, unit id 1). Each list contains three mastery stats with item type as parameter,
//!   followed by skill (350) and level (351).
//! - Read with the installed D2R widths (stats 342..=347 `Send Param Bits` 16, 1.14d 8), four lists fail
//!   (unknown widths for 490 and 467 and two truncations). The Pole Arm and Spear Mastery lists
//!   decode to different stats without an error.
//! - The CPU tests use authored rows (the 1.14d `Send Bits`, `Send Param Bits` and `Signed` of the stats the vectors
//!   and the misreads meet). The `#[ignore]` host test reads the installed D2R table (`D2R_GAME_FILES`) and derives the
//!   1.14d table from the host's classic archives, with no `D2R_CLASSIC_ITEMSTATCOST` and no realm default.

use super::{ITEMSTATCOST, ResistanceFeed};
use crate::server_stats::{CLASSIC_ITEMSTATCOST_ENV, ServerColumns, parse_send_widths};
use d2_gs::unit_states::{SendWidth, StateError, StateMessage, StateStat, decode_state_message};
use d2_tables::classic114::Outcome;
use std::collections::BTreeMap;
use std::ffi::OsStr;

const SKILL_STAT: u16 = 350;
const LEVEL_STAT: u16 = 351;

struct Mastery {
    state: u16,
    skill: i32,
    /// The item type the mastery applies to (the stats' parameter).
    item_type: u32,
    /// The first of its three stats (to-hit, damage, critical strike).
    first_stat: u16,
    values: [i32; 3],
    /// The 0xA8 as the server writes it.
    bytes: &'static [u8],
}

const MASTERIES: [Mastery; 6] = [
    Mastery {
        state: 74,
        skill: 127,
        item_type: 30,
        first_stat: 342,
        values: [180, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4A, 0x56, 0x3D, 0x68, 0x71, 0xD5, 0x63, 0x0F, 0x58, 0x3D,
            0x3A, 0x78, 0xFD, 0xF3, 0x95, 0xE2, 0x3F,
        ],
    },
    Mastery {
        state: 75,
        skill: 128,
        item_type: 28,
        first_stat: 342,
        values: [180, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4B, 0x56, 0x39, 0x68, 0x71, 0x95, 0x63, 0x0F, 0x58, 0x39,
            0x3A, 0x78, 0x05, 0xF4, 0x95, 0xE2, 0x3F,
        ],
    },
    Mastery {
        state: 76,
        skill: 129,
        item_type: 57,
        first_stat: 342,
        values: [180, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4C, 0x56, 0x73, 0x68, 0x71, 0x35, 0x67, 0x0F, 0x58, 0x73,
            0x3A, 0x78, 0x0D, 0xF4, 0x95, 0xE2, 0x3F,
        ],
    },
    // Pole Arm Mastery
    Mastery {
        state: 77,
        skill: 134,
        item_type: 34,
        first_stat: 342,
        values: [182, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4D, 0x56, 0x45, 0x6C, 0x71, 0x55, 0x64, 0x0F, 0x58, 0x45,
            0x3A, 0x78, 0x35, 0xF4, 0x95, 0xE2, 0x3F,
        ],
    },
    // Throwing Mastery
    Mastery {
        state: 78,
        skill: 135,
        item_type: 48,
        first_stat: 345,
        values: [182, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4E, 0x59, 0x61, 0x6C, 0xA1, 0x15, 0x66, 0x0F, 0x5B, 0x61,
            0x3A, 0x78, 0x3D, 0xF4, 0x95, 0xE2, 0x3F,
        ],
    },
    // Spear Mastery
    Mastery {
        state: 79,
        skill: 136,
        item_type: 33,
        first_stat: 342,
        values: [182, 123, 29],
        bytes: &[
            0xA8, 0x00, 0x01, 0x00, 0x00, 0x00, 0x18, 0x4F, 0x56, 0x43, 0x6C, 0x71, 0x35, 0x64, 0x0F, 0x58, 0x43,
            0x3A, 0x78, 0x45, 0xF4, 0x95, 0xE2, 0x3F,
        ],
    },
];

impl Mastery {
    fn stats(&self) -> Vec<StateStat> {
        let mut stats: Vec<StateStat> =
            (0..3).map(|k| StateStat { stat: self.first_stat + k as u16, param: self.item_type, value: self.values[k] }).collect();
        stats.push(StateStat { stat: SKILL_STAT, param: 0, value: self.skill });
        stats.push(StateStat { stat: LEVEL_STAT, param: 0, value: 20 });
        stats
    }

    fn message(&self) -> StateMessage {
        StateMessage::Set { unit_type: 0, unit_id: 1, state: self.state, stats: self.stats() }
    }
}

/// Authored itemstatcost rows: `Send Param Bits` of the mastery stats (342..=348) and of skill_pierce (166) as given,
/// every other row the 1.14d (and installed, they agree) widths of the stats the vectors and the misreads meet.
fn isc(mastery_param_bits: u8, pierce_param_bits: Option<u8>) -> String {
    // The save columns only make the rows a readable server table (`ServerColumns::read`); no item is decoded.
    let mut text = String::from(
        "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n",
    );
    let mut row = |name: &str, id: u16, signed: bool, bits: u8, param: Option<u8>| {
        let param = param.map(|p| p.to_string()).unwrap_or_default();
        text.push_str(&format!("{name}\t{id}\t{}\t{bits}\t{param}\t{bits}\t0\t{param}\t0\t\t\t\t\t\t\n", u8::from(signed)));
    };
    for (id, signed, bits, param) in [
        (13, false, 32, None), (30, false, 32, None), (57, true, 19, None), (58, true, 19, None), (61, true, 16, None),
        (67, true, 10, None), (69, true, 10, None), (97, true, 15, Some(9)), (115, true, 2, None), (149, true, 7, None),
        (176, false, 8, None), (320, true, 3, None),
        (SKILL_STAT, false, 9, None), (LEVEL_STAT, false, 8, None),
    ] {
        row(&format!("stat{id}"), id, signed, bits, param);
    }
    row("skill_pierce", 166, true, 12, pierce_param_bits);
    for (id, bits) in [(342, 11), (343, 11), (344, 9), (345, 11), (346, 11), (347, 9), (348, 9)] {
        row(&format!("passive_mastery{id}"), id, true, bits, Some(mastery_param_bits));
    }
    text
}

fn classic_isc() -> String {
    isc(8, None)
}

fn installed_isc() -> String {
    isc(16, Some(16))
}

/// The six mastery states in one 0xAA after the alignment state 9 (no list), written with `widths`.
fn snapshot(widths: &impl Fn(u16) -> Option<SendWidth>) -> (StateMessage, Vec<u8>) {
    let mut states: Vec<_> = MASTERIES.iter().map(|m| (m.state, Some(m.stats()))).collect();
    states.insert(0, (9, None));
    let message = StateMessage::All { unit_type: 0, unit_id: 1, states };
    let bytes = message.to_server_message(widths).unwrap().encode();
    assert_eq!(usize::from(bytes[6]), bytes.len());
    (message, bytes)
}

/// A joined feed for player 1 (an empty 0xAA makes its states known) that has read `messages`.
fn joined_feed(mut feed: ResistanceFeed, messages: &[&[u8]]) -> ResistanceFeed {
    feed.player_assigned(1);
    feed.act_loaded();
    feed.on_state_message(&[0xAA, 0, 1, 0, 0, 0, 8, 0xFF]);
    assert_eq!(feed.states.as_ref().and_then(|s| s.observe_state(74)), Some(None), "the empty 0xAA");
    for message in messages {
        feed.on_state_message(message);
    }
    feed
}

/// Every mastery state of the feed's player holds exactly its list.
fn assert_masteries(feed: &ResistanceFeed, context: &str) {
    let states = feed.states.as_ref().expect("player states");
    for m in &MASTERIES {
        assert_eq!(states.observe_state(m.state), Some(Some(m.stats().as_slice())), "{context}: state {}", m.state);
    }
}

/// The six mastery 0xA8s and their 0xAA snapshot decode exactly with the 1.14d widths, through the decoder and
/// through the feed (the path of every state list in the session).
fn check_server_widths(widths: &BTreeMap<u16, SendWidth>, feed: impl Fn() -> ResistanceFeed, context: &str) {
    let width = |stat| widths.get(&stat).copied();
    for (stat, bits, param_bits) in [(342, 11, 8), (343, 11, 8), (344, 9, 8), (345, 11, 8), (346, 11, 8), (347, 9, 8), (348, 9, 8)] {
        assert_eq!(widths.get(&stat), Some(&SendWidth { bits, param_bits, signed: true }), "{context}: stat {stat}");
    }
    assert_eq!(widths.get(&166).map(|w| w.param_bits), Some(0), "{context}: skill_pierce has no parameter in 1.14d");
    assert_eq!(widths.get(&SKILL_STAT), Some(&SendWidth { bits: 9, param_bits: 0, signed: false }), "{context}");
    assert_eq!(widths.get(&LEVEL_STAT), Some(&SendWidth { bits: 8, param_bits: 0, signed: false }), "{context}");
    for m in &MASTERIES {
        assert_eq!(m.message().to_server_message(width).unwrap().encode(), m.bytes, "{context}: state {} encodes", m.state);
        let mut stream = m.bytes.to_vec();
        stream.extend([0xAA, 0x00]);
        assert_eq!(decode_state_message(&stream, width), Ok((m.message(), m.bytes.len())), "{context}: state {}", m.state);
    }
    let bytes: Vec<&[u8]> = MASTERIES.iter().map(|m| m.bytes).collect();
    assert_masteries(&joined_feed(feed(), &bytes), &format!("{context}: six 0xA8"));
    let (message, all) = snapshot(&width);
    assert_eq!(decode_state_message(&all, width), Ok((message, all.len())), "{context}: 0xAA");
    assert_masteries(&joined_feed(feed(), &[&all]), &format!("{context}: 0xAA"));
}

/// The D2R widths misread the vectors as the Harrogath join log did; pole arm and spear decode to other stats.
fn check_installed_misreads(width: impl Fn(u16) -> Option<SendWidth>, context: &str) {
    let read: Vec<_> = MASTERIES.iter().map(|m| decode_state_message(m.bytes, &width)).collect();
    assert_eq!(read[0], Err(StateError::UnknownWidth(490)), "{context}: state 74");
    assert_eq!(read[1], Err(StateError::Truncated), "{context}: state 75");
    assert_eq!(read[2], Err(StateError::Truncated), "{context}: state 76");
    assert_eq!(read[4], Err(StateError::UnknownWidth(467)), "{context}: state 78");
    for (i, second) in [(3, 69), (5, 67)] {
        let m = &MASTERIES[i];
        let (message, len) = read[i].clone().unwrap_or_else(|e| panic!("{context}: state {} decodes silently ({e})", m.state));
        assert_eq!(len, m.bytes.len(), "{context}: state {}", m.state);
        let StateMessage::Set { stats, .. } = &message else { panic!("{context}: {message:?}") };
        assert_eq!((stats.len(), stats[0].stat, stats[1].stat), (5, 342, second), "{context}: state {}", m.state);
        assert_ne!(message, m.message(), "{context}: state {} reads other stats", m.state);
    }
}

#[test]
fn statecols_mastery_vectors_decode_with_classic_widths() {
    let text = classic_isc();
    let widths = parse_send_widths(&text).unwrap();
    check_server_widths(&widths, || ResistanceFeed::parse(&text).unwrap(), "authored 1.14d rows");
}

#[test]
fn statecols_installed_widths_misread_pole_arm_and_spear() {
    let widths = parse_send_widths(&installed_isc()).unwrap();
    check_installed_misreads(|stat| widths.get(&stat).copied(), "authored D2R rows");
    // Through the feed: the failing lists make the player's states unknown, the misread ones hold other stats.
    let feed = joined_feed(ResistanceFeed::parse(&installed_isc()).unwrap(), &[MASTERIES[3].bytes, MASTERIES[5].bytes]);
    let states = feed.states.as_ref().unwrap();
    for m in [&MASTERIES[3], &MASTERIES[5]] {
        let read = states.observe_state(m.state).expect("decoded without an error").expect("a list");
        assert_ne!(read, m.stats().as_slice(), "state {} misread silently", m.state);
    }
    let feed = joined_feed(ResistanceFeed::parse(&installed_isc()).unwrap(), &[MASTERIES[0].bytes]);
    assert_eq!(feed.states.as_ref().unwrap().observe_state(74), None, "a failing list makes the states unknown");
}

#[test]
fn statecols_resolution_never_picks_the_installed_rows() {
    let dir = std::env::temp_dir().join(format!("statecols-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("itemstatcost.txt");
    std::fs::write(&path, classic_isc()).unwrap();
    let unused = || -> Outcome { panic!("the derivation runs only without the variable and the realm default") };
    let classic_342 = |c: &ServerColumns| match c.state_widths() {
        Ok(widths) => widths.get(&342).copied(),
        Err(why) => panic!("{why}"),
    };
    let eight = Some(SendWidth { bits: 11, param_bits: 8, signed: true });

    // No variable, no realm default: the host derivation, never the installed rows.
    let derived = ServerColumns::resolve_from(None, None, || Outcome::Set { path: path.clone(), from: "test".into(), cached: true });
    assert_eq!(classic_342(&derived), eight);
    let kept = ServerColumns::resolve_from(Some(OsStr::new("")), None, || Outcome::Kept(path.display().to_string()));
    assert_eq!(classic_342(&kept), eight);
    for (outcome, needle) in [(Outcome::NoInstall, "D2R_CLASSIC_DIR"), (Outcome::Failed("archive read".into()), "archive read")] {
        match ServerColumns::resolve_from(None, None, || outcome) {
            ServerColumns::Missing(why) => assert!(why.contains(needle) && why.contains(CLASSIC_ITEMSTATCOST_ENV), "{why}"),
            other => panic!("{needle}: {other:?}"),
        }
    }
    // The variable and the realm default come first and skip the derivation.
    assert_eq!(classic_342(&ServerColumns::resolve_from(Some(path.as_os_str()), None, unused)), eight);
    assert_eq!(classic_342(&ServerColumns::resolve_from(None, Some(&path), unused)), eight);
    assert!(matches!(
        ServerColumns::resolve_from(Some(dir.join("absent.txt").as_os_str()), Some(&path), unused),
        ServerColumns::Missing(_)
    ));
    // The installed rows carry no server state widths.
    assert!(ServerColumns::Installed.state_widths().is_err());
    std::fs::remove_dir_all(&dir).ok();
}

/// The session path on the host: `from_env` with no variable and no realm default derives the 1.14d table from the
/// classic archives; the feed the session loads decodes the six mastery lists, and the installed table reproduces the
/// join log's errors.
#[test]
#[ignore = "requires the installed game files (D2R_GAME_FILES) and a classic Diablo II 1.14d install on the host"]
fn statecols_from_env_without_env_or_realm_reads_classic_widths() {
    assert!(
        std::env::var_os(CLASSIC_ITEMSTATCOST_ENV).is_none_or(|v| v.is_empty()),
        "run without {CLASSIC_ITEMSTATCOST_ENV}: this test checks the derivation"
    );
    let resolved = ServerColumns::resolve_from(None, None, d2_tables::classic114::prepare);
    let widths = resolved.state_widths().unwrap_or_else(|why| panic!("derived 1.14d table: {why}"));
    let session = ServerColumns::from_env();
    assert!(matches!(session, ServerColumns::Classic { .. }), "{session:?}");
    assert_eq!(session.state_widths().unwrap(), widths, "from_env is the derived table");

    let files = d2r_assets::gamefiles::require();
    check_server_widths(widths, ResistanceFeed::load, "derived 1.14d table, session feed");
    let installed = d2r_assets::item_catalog::CatalogFiles::read(files, ITEMSTATCOST).unwrap();
    let installed = parse_send_widths(&String::from_utf8_lossy(&installed)).unwrap();
    assert_eq!(installed.get(&342).map(|w| w.param_bits), Some(16), "the installed D2R table");
    assert_eq!(installed.get(&166).map(|w| w.param_bits), Some(16), "the installed D2R table");
    check_installed_misreads(|stat| installed.get(&stat).copied(), "installed D2R table");
}
