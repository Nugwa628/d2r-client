//! Classic title-entry regression gate. Only synthetic saves in one fresh
//! directory. No server, worker thread, leave receipt or previous scene.
use super::{live_roster, roster_matches, roster_specs, roster};
use crate::realm_ui::{Frontend, Reply, offline_roster, worker};
use d2_items::item_codec::{F_IDENTIFIED, F_JUSTSAVED, MODE_EQUIP, Q_NORMAL};
use d2_save::char_stats::Writer;
use d2_save::save_header::{HEADER_LEN, MAGIC, VERSION, checksum};
use d2_save::save_sections::{CharStat, SKILL_COUNT, initialize_empty_v96_save};
use d2r_assets::source::ExtractedFolder;
use d2r_render::frontend_hero::gfx::Items;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    class: u8,
    codes: [&'static str; 4],
    body_index: usize,
    slot: usize,
}

const CASES: [Case; 5] = [
    Case {
        name: "Ash",
        class: 0,
        codes: ["uap", "utp", "ama", "uit"],
        body_index: 2,
        slot: 5,
    },
    Case {
        name: "Bell",
        class: 1,
        codes: ["uap", "utp", "oba", "uit"],
        body_index: 2,
        slot: 5,
    },
    Case {
        name: "Cloud",
        class: 2,
        codes: ["uap", "utp", "9bw", "nea"],
        body_index: 3,
        slot: 10,
    },
    Case {
        name: "Dawn",
        class: 3,
        codes: ["uap", "utp", "7cr", "pa9"],
        body_index: 3,
        slot: 7,
    },
    Case {
        name: "Echo",
        class: 5,
        codes: ["dra", "utp", "fla", "uit"],
        body_index: 0,
        slot: 0,
    },
];

fn pairs(codes: [&str; 4]) -> Vec<(String, String)> {
    codes
        .into_iter()
        .zip(["head", "tors", "rarm", "larm"])
        .map(|(code, loc)| (code.to_owned(), loc.to_owned()))
        .collect()
}

fn installed(expected_build: &[u8; 5]) -> (&'static Path, Items) {
    assert!(!crate::ruleset::d2r());
    let game = d2r_assets::gamefiles::require();
    let marker = game.read("data/global/dataversionbuild.txt").unwrap();
    assert_eq!(
        marker.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&marker).trim_ascii(),
        expected_build
    );
    let root = game.mirror();
    let mut source = ExtractedFolder::new(root).unwrap();
    (root, Items::load(&mut source).unwrap())
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let tmp = std::env::temp_dir();
        assert!(tmp.is_absolute() && !tmp.components().any(|c| c == std::path::Component::ParentDir));
        for part in tmp.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let meta = fs::symlink_metadata(part).unwrap();
            assert!(meta.is_dir() && meta.file_attributes() & 0x400 == 0);
        }
        let dir = tmp.join(format!("entry-v96-{}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn put(&self, name: &str, image: &[u8]) {
        fs::write(self.0.join(format!("{name}.d2s")), image).unwrap();
    }

    fn entry(&self) -> Frontend {
        let (saves, looks) = worker::TcpipSaves::In(vec![self.0.clone()]).entry();
        let mut f = Frontend::tcpip(false, 4000);
        f.reply(Reply::Looks(looks));
        f.reply(Reply::Characters(
            saves.iter().map(|s| (s.row.clone(), s.max_difficulty())).collect(),
        ));
        f
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn seal(image: &mut [u8]) {
    let len = image.len() as u32;
    image[8..12].copy_from_slice(&len.to_le_bytes());
    let sum = checksum(image);
    image[12..16].copy_from_slice(&sum.to_le_bytes());
}

// A normal v96 equipped record. Include the stack field on the javelin,
// and no current durability after the zero maximum on the phase blade.
fn record(code: &str, body: u32) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(b"JM");
    w.bits(u64::from(F_IDENTIFIED | F_JUSTSAVED), 32);
    w.bits(101, 10);
    w.bits(u64::from(MODE_EQUIP), 3);
    w.bits(u64::from(body), 4);
    w.bits(0, 11);
    let mut padded = *b"    ";
    padded[..3].copy_from_slice(code.as_bytes());
    w.bits(u64::from(u32::from_le_bytes(padded)), 32);
    w.bits(0, 3);
    w.bits(u64::from(body + 100), 32);
    w.bits(90, 7);
    w.bits(u64::from(Q_NORMAL), 4);
    w.bits(0, 3);
    let (defense, dur) = match code {
        "uap" => (Some(110), 12),
        "utp" => (Some(450), 60),
        "dra" => (Some(80), 20),
        "uit" => (Some(140), 86),
        "pa9" => (Some(150), 50),
        "nea" => (Some(60), 20),
        "ne2" => (Some(6), 20),
        "oba" => (None, 50),
        "9bw" => (None, 15),
        "7cr" => (None, 0),
        "fla" => (None, 30),
        "ama" => (None, 6),
        _ => unreachable!(),
    };
    if let Some(ac) = defense {
        w.bits(ac + 10, 11);
    }
    w.bits(dur, 8);
    if dur != 0 {
        w.bits(dur, 9);
    }
    if code == "ama" {
        w.bits(8, 9);
    }
    w.bits(511, 9);
    w.finish()
}

fn image(c: &Case, items: &Items) -> Vec<u8> {
    let mut h = [0; HEADER_LEN];
    h[..4].copy_from_slice(&MAGIC);
    h[4..8].copy_from_slice(&VERSION.to_le_bytes());
    h[20..20 + c.name.len()].copy_from_slice(c.name.as_bytes());
    h[36] = 0x21;
    h[40] = c.class;
    h[43] = 1;
    h[136..168].fill(0xff);
    seal(&mut h);
    let mut b = initialize_empty_v96_save(
        &h,
        &[CharStat {
            id: 12,
            param: 0,
            value: 99,
        }],
        &[0; SKILL_COUNT],
        |id| (id == 12).then_some((7, 0)),
    )
    .unwrap();
    b[43] = 99;
    let mut gfx = items.worn_components(&pairs(c.codes)).unwrap();
    if c.slot == 10 {
        gfx[7] = 0xff;
        gfx[10] = items.component_index(c.codes[3]).unwrap();
        assert_eq!(&gfx[6..8], &[0xff; 2]);
    }
    b[136..147].copy_from_slice(&gfx);
    if c.codes[0] == "uap" {
        b[152] = 0x4d;
    }
    let tail = b.split_off(b.len() - 13);
    assert_eq!(tail.as_slice(), b"JM\0\0JM\0\0jfkf\0");
    b.extend_from_slice(b"JM\x04\0");
    for i in [3, 0, 2, 1] {
        b.extend(record(c.codes[i], [1, 3, 4, 5][i]));
    }
    b.extend_from_slice(&tail[4..]);
    seal(&mut b);
    b
}

#[test]
#[ignore = "installed classic 93847 entry controls with isolated TEMP"]
fn blank_recovered_and_damaged_images_supply_no_item_identity() {
    check_damaged_images(b"93847");
}

#[test]
#[ignore = "installed classic 95032 entry controls with isolated TEMP"]
fn blank_recovered_and_damaged_images_supply_no_item_identity_95032() {
    check_damaged_images(b"95032");
}

fn check_damaged_images(expected_build: &[u8; 5]) {
    let (_, items) = installed(expected_build);
    let dir = Scratch::new("controls");
    for (i, c) in CASES.iter().enumerate() {
        let mut b = image(c, &items);
        // Missing classic tables must not make every damaged image pass by default.
        assert_eq!(crate::open_game::snapshot_worn(&b), Some(pairs(c.codes)));
        match i {
            0 => b[136..168].fill(0xff), // real items under a blank summary
            1 => b[137] = 4,             // invalid torso tier, entire preview must recover
            2 => b.push(0),              // valid checksum but trailing payload
            3 => b.resize(d2_gs::open_game::UPLOAD_LIMIT as usize, 0),
            4 => (),
            _ => unreachable!(),
        }
        seal(&mut b);
        if i == 4 {
            b[12] ^= 1;
        }
        dir.put(c.name, &b);
    }
    let f = dir.entry();
    let (live, worn) = live_roster(f.stage_looks());
    assert_eq!(live.len(), CASES.len());
    assert!(worn.iter().all(Vec::is_empty));
    for (i, c) in CASES.iter().enumerate() {
        let l = &live[i];
        assert_eq!(l.0, c.name);
        assert!(l.4.is_empty());
        if i < 2 {
            assert_eq!((l.2, l.3), ([0xff; 11], [0xff; 11]));
        } else {
            let b = image(c, &items);
            assert_eq!(l.2, b[136..147]);
            assert_eq!(l.3, b[152..163]);
        }
    }
}

#[test]
#[ignore = "installed classic 93847 cold equipped previews with isolated TEMP"]
fn fresh_entry_recovers_five_aliases_and_rechecks_same_header_swaps() {
    check_fresh_entry(b"93847");
}

#[test]
#[ignore = "installed classic 95032 cold equipped previews with isolated TEMP"]
fn fresh_entry_recovers_five_aliases_and_rechecks_same_header_swaps_95032() {
    check_fresh_entry(b"95032");
}

fn check_fresh_entry(expected_build: &[u8; 5]) {
    let (root, items) = installed(expected_build);
    let dir = Scratch::new("equipped");
    for c in CASES.iter().rev() {
        dir.put(c.name, &image(c, &items));
    }

    let mut f = dir.entry();
    let (live, worn) = live_roster(f.stage_looks());
    assert_eq!(live.len(), CASES.len());
    let mut expected = Vec::new();
    for (i, c) in CASES.iter().enumerate() {
        f.select.selected = Some(i);
        assert_eq!(f.select_stage_input(), Some((c.name, None)));
        let b = image(c, &items);
        assert_eq!(live[i].0, c.name);
        assert_eq!(live[i].2, b[136..147]);
        assert_eq!(live[i].3, b[152..163]);
        assert!(live[i].4.is_empty());
        let code = c.codes[c.body_index];
        let fallback = items.component_code(live[i].2[c.slot]).unwrap().unwrap();
        let own = items.unit_path(code).unwrap();
        assert_ne!(own, items.unit_path(fallback).unwrap());
        expected.push(own);
    }
    assert_eq!(worn, CASES.iter().map(|c| pairs(c.codes)).collect::<Vec<_>>());

    let (stages, shots) = roster_specs(root, &live, &worn).unwrap();
    for (i, c) in CASES.iter().enumerate() {
        for scene in ["select", "lobby"] {
            let key = format!("{scene}-{}", c.name.to_ascii_lowercase());
            let (_, stage, actor) = shots.iter().find(|s| s.0 == key).unwrap();
            let hero = &stages[*stage].heroes[actor.unwrap()].hero;
            assert_eq!(hero.class_id, u32::from(c.class));
            assert_eq!(hero.colors, live[i].3);
            let slot = if c.slot == 10 { 6 } else { c.slot as u32 };
            let mut matching = hero.items.iter().filter(|item| item.slot == slot);
            let item = matching.next().unwrap();
            assert!(matching.next().is_none());
            assert_eq!(item.unit, expected[i]);
            if c.slot == 10 {
                assert_eq!(item.socket, "L_weapon_attach");
            }
        }
    }

    // Only the inventory and checksum change. No name or graphics key is
    // sufficient to reuse the previous preview, even within this process.
    let before = roster(f.stage_looks());
    let mut other = CASES[2];
    other.codes[3] = "ne2";
    let replacement = image(&other, &items);
    assert_eq!(&replacement[136..168], &image(&CASES[2], &items)[136..168]);
    dir.put(other.name, &replacement);
    let next = dir.entry();
    let (again, mut changed) = live_roster(next.stage_looks());
    assert_eq!(again, live);
    assert!(!roster_matches(next.stage_looks(), &before));
    assert_eq!(changed[2], pairs(other.codes));
    changed[2] = worn[2].clone();
    assert_eq!(changed, worn);

    // A rescan outside of the startup path must not attach unconfirmed
    // gear, even if a fully validated image is sitting on disk.
    let listed = offline_roster::saves_in([dir.0.clone()]);
    assert!(worker::local_looks(&listed).iter().all(|l| l.worn.is_empty()));
    let mut stale = replacement;
    stale[20] = b'Z';
    seal(&mut stale);
    dir.put(other.name, &stale);
    let looks = worker::local_looks(&listed);
    assert_eq!(looks[2].appearance, [0xff; 11]);
    assert!(looks[2].worn.is_empty());
    assert!(looks[1].worn.is_empty());

    // A second eligible copy makes just the matching folded name ambiguous.
    dir.put("copy", &image(&CASES[1], &items));
    let ambiguous = dir.entry();
    let bell = ambiguous.stage_looks().iter().find(|l| l.name == "Bell").unwrap();
    assert!(bell.worn.is_empty());
    assert_eq!(bell.appearance, live[1].2);
    assert_eq!(
        ambiguous.stage_looks().iter().find(|l| l.name == "Ash").unwrap().worn,
        worn[0]
    );
}

#[test]
#[ignore = "installed classic 93847 equipped peers with isolated TEMP"]
fn clean_leave_revalidates_five_peers_without_bypassing_the_selected_receipt() {
    check_clean_leave(b"93847");
}

#[test]
#[ignore = "installed classic 95032 equipped peers with isolated TEMP"]
fn clean_leave_revalidates_five_peers_without_bypassing_the_selected_receipt_95032() {
    check_clean_leave(b"95032");
}

fn check_clean_leave(expected_build: &[u8; 5]) {
    use crate::open_game::{GAME_EXIT, SaveSink};
    use d2_gs::d2gs_messages::ServerMessage;
    use d2_gs::open_game::return_parts;

    let (_, items) = installed(expected_build);
    let dir = Scratch::new("peers");
    for c in CASES {
        dir.put(c.name, &image(&c, &items));
    }
    let mut hero = CASES[2];
    hero.name = "Chosen";
    let original = image(&hero, &items);
    dir.put(hero.name, &original);
    let source = worker::TcpipSaves::In(vec![dir.0.clone()]);
    let (listed, initial) = source.entry();
    let chosen = listed.iter().find(|c| c.row.name == hero.name).unwrap();
    let finish = |left: bool| {
        let sink = SaveSink::for_upload(chosen.path.clone(), &original);
        if left {
            sink.left();
        }
        for part in return_parts(&original) {
            sink.frame(&ServerMessage::SavePart(part).encode());
        }
        sink.frame(&[GAME_EXIT]);
        assert_eq!(sink.report().written, 1);
        sink
    };
    let get = |looks: &[worker::Look], name: &str| looks.iter().find(|l| l.name == name).unwrap().worn.clone();
    let completed = finish(true);
    let ok = source.peer_return_for_test(&listed, chosen, completed.clone());
    assert_eq!(live_roster(&ok), live_roster(&initial));
    assert_eq!(get(&ok, hero.name), pairs(hero.codes));
    for c in CASES {
        assert_eq!(get(&ok, c.name), pairs(c.codes));
    }

    // Reusing a retired sink cannot reacquire the selected gear from disk.
    let spent = source.peer_return_for_test(&listed, chosen, completed);
    assert!(get(&spent, hero.name).is_empty());

    // A checkpoint alone cannot authorize any inventory evidence.
    let failed = source.peer_return_for_test(&listed, chosen, finish(false));
    assert!(failed.iter().all(|l| l.worn.is_empty()));

    // Change only the selected inventory and checksum after the final write.
    // The disk decoder would accept it but its receipt cannot.
    let committed = finish(true);
    let mut replacement = hero;
    replacement.codes[3] = "ne2";
    let bytes = image(&replacement, &items);
    assert_eq!(bytes[136..168], original[136..168]);
    dir.put(hero.name, &bytes);
    let mismatch = source.peer_return_for_test(&listed, chosen, committed);
    assert!(get(&mismatch, hero.name).is_empty());

    // A changed peer with the same listed row must not inherit its old unit.
    let mut swapped = CASES[2];
    swapped.codes[3] = "ne2";
    dir.put(swapped.name, &image(&swapped, &items));
    let refreshed = source.peer_return_for_test(&listed, chosen, finish(true));
    assert_eq!(get(&refreshed, swapped.name), pairs(swapped.codes));
    assert_eq!(get(&refreshed, hero.name), pairs(hero.codes));

    // Duplicate, corrupt and oversized peers degrade independently. A new
    // earlier name must neither receive evidence nor shift another row's.
    let mut new = CASES[1];
    new.name = "Aaron";
    dir.put(new.name, &image(&new, &items));
    dir.put("copy", &image(&CASES[0], &items));
    let mut damaged = image(&CASES[1], &items);
    damaged[12] ^= 1;
    dir.put(CASES[1].name, &damaged);
    let mut large = image(&CASES[2], &items);
    large.resize(d2_gs::open_game::UPLOAD_LIMIT as usize, 0);
    seal(&mut large);
    dir.put(CASES[2].name, &large);
    let mixed = source.peer_return_for_test(&listed, chosen, finish(true));
    for c in [new, CASES[0], CASES[1], CASES[2]] {
        assert!(get(&mixed, c.name).is_empty());
    }
    for c in [hero, CASES[3], CASES[4]] {
        assert_eq!(get(&mixed, c.name), pairs(c.codes));
    }

    // A changed selected identity must never be treated as a fresh peer.
    let mut wrong = chosen.clone();
    wrong.row.class = 3;
    let refused = source.peer_return_for_test(&listed, &wrong, finish(true));
    assert!(refused.iter().all(|l| l.worn.is_empty()));
    dir.put("duplicate", &original);
    let ambiguous = source.peer_return_for_test(&listed, chosen, finish(true));
    assert!(ambiguous.iter().all(|l| l.worn.is_empty()));
}

#[cfg(all(test, windows, feature = "world"))]
#[path = "roster_sequence.rs"]
mod roster_sequence;
