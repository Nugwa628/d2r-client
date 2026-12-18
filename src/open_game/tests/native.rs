//! Synthetic v105 saves with empty lists and an opaque suffix. No game files or global mode changes.
use super::super::*;
use super::{dir, return_parts};
use d2_gs::d2gs_messages::ClientMessage;
use d2_gs::open_game::{PART_MAX, UploadAssembler, upload_parts_d2r};
use std::fs;

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/open_game/tests/native/_hook_native.rs"));
mod transfer;

// These fixtures contain no stat or item records requiring a table lookup.
static TABLES: std::sync::LazyLock<TxtSaveTables> = std::sync::LazyLock::new(TxtSaveTables::default);

fn native_identity(bytes: &[u8]) -> Result<Identity, String> {
    Ok(native_image(bytes, &TABLES)?.identity)
}

fn validate_native(bytes: &[u8], name: &str, class: u8) -> Result<(), String> {
    validate_with_tables(bytes, name, class, d2_save::d2r::game_version::WARLOCK, &TABLES)
}

fn seal(bytes: &mut [u8]) {
    let len = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&len.to_le_bytes());
    let checksum = d2_save::save_header::checksum(bytes);
    bytes[12..16].copy_from_slice(&checksum.to_le_bytes());
}

fn character(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    bytes[..4].copy_from_slice(&d2_save::save_header::MAGIC);
    bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
    bytes[0x14] = 4;
    bytes[0x18..0x1c].copy_from_slice(&[7, 16, 30, 42]);
    bytes[0x1c..0x20].copy_from_slice(&123456u32.to_le_bytes());
    bytes[0xf8] = 3;
    bytes[0x12b..0x12f].copy_from_slice(b"Hero");
    bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
    bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
    bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
    // Empty stat list (nine-bit terminator), 30 skill ranks, no items or
    // corpses, empty hireling, golem and Warlock demon sections.
    bytes[833..839].copy_from_slice(b"gf\xff\x01if");
    bytes[869..888].copy_from_slice(b"JM\0\0JM\0\0jfkf\0\x01\0lf\0\0");
    for (i, b) in bytes[888..].iter_mut().enumerate() {
        *b = (i * 73 + 11) as u8;
    }
    seal(&mut bytes);
    bytes
}

fn altered(bytes: &[u8], offset: usize, value: u8) -> Vec<u8> {
    let mut changed = bytes.to_vec();
    changed[offset] = value;
    seal(&mut changed);
    changed
}

fn native(path: &Path, bytes: &[u8]) -> Arc<SaveSink> {
    SaveSink::with_target(path.to_owned(), Target::native(bytes, &TABLES))
}

// Exercise checked worker retirement with the same in-memory native target as the transfer tests.
#[cfg(all(windows, feature = "world"))]
impl SaveSink {
    pub(crate) fn synthetic_join_fixture() -> (Arc<Self>, Vec<u8>) {
        let bytes = character(1000);
        let sink = native(Path::new(""), &bytes);
        (sink, bytes)
    }
}

fn feed(sink: &SaveSink, bytes: &[u8]) {
    for part in return_parts(bytes) {
        sink.frame(&ServerMessage::SavePart(part).encode());
    }
}

fn check(path: &Path, file: &[u8], backup: &[u8]) {
    assert_eq!(fs::read(path).unwrap(), file);
    assert_eq!(fs::read(sibling(path, "bak")).unwrap(), backup);
    for ext in ["tmp", "bak.tmp", "bak.prev"] {
        assert!(!sibling(path, ext).try_exists().unwrap());
    }
}

fn named(raw: &[u8]) -> Vec<u8> {
    let mut bytes = character(1000);
    let preview = &mut bytes[0x12b..0x12b + 96];
    preview.fill(0);
    preview[..raw.len()].copy_from_slice(raw);
    seal(&mut bytes);
    bytes
}

#[test]
fn same_class_edition_swaps_fail_on_upload_return_and_backup() {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

    let make = |edition| {
        let mut bytes = character(888);
        bytes[0x18] = 3; // Paladin is valid in all three editions.
        bytes[0xf8] = edition;
        // Keep only the sections belonging to this edition.
        match edition {
            CLASSIC => bytes.truncate(877),
            EXPANSION => bytes.truncate(882),
            WARLOCK => {}
            _ => unreachable!(),
        }
        seal(&mut bytes);
        validate_with_tables(&bytes, "Hero", 3, edition, &TABLES).unwrap();
        bytes
    };
    let d = dir("native-edition");
    let path = d.join("slot.d2s");
    let bak = sibling(&path, "bak");
    for (selected, other) in [(EXPANSION, WARLOCK), (WARLOCK, EXPANSION), (CLASSIC, EXPANSION)] {
        let upload = make(selected);
        let replacement = make(other);
        let err = validate_with_tables(&replacement, "Hero", 3, selected, &TABLES).unwrap_err();
        assert!(err.contains("edition"), "{err}");
        let checkpoint = altered(&upload, 0x1b, 43);
        let previous = altered(&upload, 0x1b, 41);
        fs::write(&path, &upload).unwrap();
        fs::write(&bak, &previous).unwrap();
        let sink = native(&path, &upload);
        feed(&sink, &replacement);
        check(&path, &upload, &previous);
        fs::write(&bak, &replacement).unwrap();
        feed(&sink, &checkpoint);
        check(&path, &upload, &replacement);
        fs::write(&bak, &previous).unwrap();
        fs::write(&path, &replacement).unwrap();
        feed(&sink, &checkpoint);
        check(&path, &replacement, &previous);
        assert_eq!(sink.report().errors.len(), 3);
        assert_eq!(sink.report().written, 0);
        fs::write(&path, &upload).unwrap();
        feed(&sink, &checkpoint);
        check(&path, &checkpoint, &upload);
        assert_eq!(sink.report().written, 1);
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn native_logon_preserves_exact_utf8_through_fifteen_bytes() {
    for name in ["A", " A ", "Éowyn", "火焰少女星", "12345678901🦊", "123456789012345"] {
        let save = named(name.as_bytes());
        validate_native(&save, name, 7).unwrap();
        assert_eq!(native_identity(&save).unwrap().name.as_bytes(), name.as_bytes());
    }
    let save = named("Éowyn".as_bytes());
    for wrong in ["Éowyn\0", "Éowyn ", "ÉOWYN", "E\u{301}owyn", "Éow", "�owyn"] {
        assert!(validate_native(&save, wrong, 7).is_err(), "{wrong:?}");
    }
}

#[test]
fn native_logon_rejects_long_malformed_control_and_hidden_bytes() {
    for raw in [
        b"".as_slice(),
        b"1234567890123456",
        "12345678901234é".as_bytes(),
        "🦊🦊🦊🦊".as_bytes(),
        b"A\xc3",
        b"A\x80",
        b"A\xc0\x80",
        b"A\xed\xa0\x80",
        b"A\0B",
        b"A\n",
        b"A\x7f",
        "A\u{85}".as_bytes(),
        &[b'X'; 96],
    ] {
        assert!(native_identity(&named(raw)).is_err(), "{raw:?}");
    }
    let prefix = "123456789012345";
    assert!(validate_native(&named(b"123456789012345Z"), prefix, 7).is_err());
    assert!(validate_native(&named(b"A\xff"), "A�", 7).is_err());
    let hidden = altered(&named(b"A"), 0x12b + 95, b'B');
    assert!(validate_native(&hidden, "A", 7).is_err());
}

#[test]
fn classic_logon_still_requires_ascii() {
    let encode = |name: &str| {
        d2_gs::d2gs::GameLogon {
            game_hash: 0,
            game_token: d2_gs::open_game::OPEN_GAME_ID,
            character_class: 3,
            locale: 0,
            character_name: name,
        }
        .encode()
    };
    assert!(encode("Hero").is_ok());
    assert!(encode("Héro").is_err());
}

#[test]
fn utf8_returns_and_backups_use_exact_identity_and_only_the_roster_path() {
    let d = dir("native-utf8");
    let path = d.join("slot.D2S");
    let bak = d.join("slot.D2S.bak");
    fs::create_dir(d.join("sub")).unwrap();
    let decoy = d.join("sub/É.d2s");
    let name = "sub/É.d2s";
    let upload = named(name.as_bytes());
    validate_native(&upload, name, 7).unwrap();
    let returned = altered(&upload, 0x1b, 43);
    let backup = altered(&upload, 0x1b, 41);
    fs::write(&path, &upload).unwrap();
    fs::write(&decoy, &upload).unwrap();
    let sink = native(&path, &upload);
    for other in [
        named("sub/E\u{301}.d2s".as_bytes()),
        named(b"sub/\xff.d2s"),
        named(b"sub/\0x"),
    ] {
        fs::write(&bak, &backup).unwrap();
        feed(&sink, &other);
        check(&path, &upload, &backup);
        fs::write(&bak, &other).unwrap();
        feed(&sink, &returned);
        check(&path, &upload, &other);
    }
    assert_eq!(sink.report().errors.len(), 6);
    assert_eq!(sink.report().written, 0);
    fs::write(&bak, &backup).unwrap();
    feed(&sink, &returned);
    check(&path, &returned, &upload);
    assert_eq!(sink.report().written, 1);
    assert_eq!(fs::read(&decoy).unwrap(), upload);
    assert_eq!(fs::read_dir(d.join("sub")).unwrap().count(), 1);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn native_write_refuses_non_save_paths_and_non_file_backups() {
    let d = dir("native-paths");
    let upload = character(1000);
    let returned = character(1100);
    fs::create_dir(d.join("sub")).unwrap();
    let path = d.join("slot.d2s");
    let bak = sibling(&path, "bak");
    fs::write(&path, &upload).unwrap();
    fs::write(&bak, &upload).unwrap();
    for invalid in [bak.clone(), d.join("sub/../slot.d2s")] {
        let sink = native(&invalid, &upload);
        feed(&sink, &returned);
        assert_eq!(sink.report().errors.len(), 1);
        check(&path, &upload, &upload);
        assert!(!sibling(&bak, "bak").try_exists().unwrap());
    }
    fs::remove_file(&bak).unwrap();
    fs::create_dir(&bak).unwrap();
    let sink = native(&path, &upload);
    feed(&sink, &returned);
    assert_eq!(sink.report().errors.len(), 1);
    assert!(bak.is_dir());
    assert_eq!(fs::read(&path).unwrap(), upload);
    assert!(!sibling(&path, "tmp").try_exists().unwrap());
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn upload_checks_the_envelope_and_selected_character() {
    let original = character(1000);
    assert!(validate_native(&original, "Hero", 7).is_ok());
    assert!(validate_native(&original, "Hero", 6).is_err());
    assert!(validate_native(&original, "Other", 7).is_err());
    for id in 0..=7 {
        let save = altered(&original, 0x18, id);
        validate_native(&save, "Hero", id).unwrap();
    }
    for end in [0, 7, 16, 315, 403, 832, 833, 999] {
        assert!(native_identity(&original[..end]).is_err());
    }
    let mut head_only = original[..833].to_vec();
    seal(&mut head_only);
    assert!(native_identity(&head_only).is_err());
    validate_native(&character(d2_gs::open_game::UPLOAD_LIMIT as usize), "Hero", 7).unwrap();
    validate_native(&character(D2R_UPLOAD_LIMIT as usize - 1), "Hero", 7).unwrap();
    assert!(native_identity(&character(D2R_UPLOAD_LIMIT as usize)).is_err());
    for (offset, value) in [
        (0, 1),
        (4, 96),
        (4, 104),
        (4, 106),
        (0x18, 8),
        (0x1b, 0),
        (0x1b, 100),
        (0xf8, 2),
        (0xf8, 4),
        (0x12b, 0),
        (0x12b, 0xff),
        (0x13b, b'X'),
        (403, 0),
        (701, 0),
        (781, 0),
        (783, 51),
    ] {
        assert!(
            native_identity(&altered(&original, offset, value)).is_err(),
            "{offset:#x} -> {value}"
        );
    }
    let mut long = original.clone();
    long[0x12b..0x13b].fill(b'A');
    seal(&mut long);
    assert!(native_identity(&long).is_err());
    let mut wrong_len = original.clone();
    wrong_len[8] ^= 1;
    let checksum = d2_save::save_header::checksum(&wrong_len);
    wrong_len[12..16].copy_from_slice(&checksum.to_le_bytes());
    assert!(native_identity(&wrong_len).unwrap_err().contains("length"));
    let mut corrupt = original;
    corrupt[900] ^= 1;
    assert!(native_identity(&corrupt).unwrap_err().contains("checksum"));
}

#[test]
fn chunked_checkpoints_leave_and_rejoin_keep_exact_bytes() {
    let d = dir("native-rejoin");
    let path = d.join("unrelated-filename.d2s");
    let mut original = character(258 * PART_MAX);
    fs::write(&path, &original).unwrap();
    for round in 0..2 {
        let upload = fs::read(&path).unwrap();
        assert_eq!(upload, original);
        validate_native(&upload, "Hero", 7).unwrap();
        let mut server = UploadAssembler::new_d2r();
        let parts = upload_parts_d2r(&upload).unwrap();
        assert_eq!(parts.last().unwrap().data.len(), upload.len() % PART_MAX);
        for (index, part) in parts.into_iter().enumerate() {
            let frame = ClientMessage::SaveUpload(part).encode();
            let ClientMessage::SaveUpload(decoded) = ClientMessage::decode(&frame).unwrap() else {
                panic!("0x6C")
            };
            assert_eq!(server.push(&decoded).unwrap(), index == upload.len() / PART_MAX);
        }
        assert_eq!(server.save(), Some(upload.as_slice()));
        let sink = native(&path, &upload);
        let checkpoint = character(37 * PART_MAX + 3);
        feed(&sink, &checkpoint);
        check(&path, &checkpoint, &upload);
        validate_native(&fs::read(&path).unwrap(), "Hero", 7).unwrap();
        sink.left();
        let leave = altered(&character(D2R_UPLOAD_LIMIT as usize - 1), 0x1b, 43 + round);
        feed(&sink, &leave);
        sink.frame(&[GAME_EXIT]);
        feed(&sink, &checkpoint);
        check(&path, &leave, &checkpoint);
        assert_eq!(
            sink.report(),
            SinkReport {
                written: 2,
                after_leave: 1,
                ended: true,
                ..Default::default()
            }
        );
        original = leave;
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn resealed_truncations_cannot_rotate_either_recovery_file() {
    let d = dir("native-resealed");
    let path = d.join("slot.d2s");
    let upload = character(1000);
    let checkpoint = character(1100);
    fs::write(&path, &upload).unwrap();
    let sink = native(&path, &upload);
    feed(&sink, &checkpoint);
    let mut broken = Vec::new();
    for end in [834, 837, 868, 872, 876, 878, 881, 882, 887] {
        let mut cut = checkpoint[..end].to_vec();
        seal(&mut cut);
        broken.push(cut);
    }
    // A present demon with only a partial monster record, and a corpse
    // count without the corresponding corpse and inventory.
    broken.push(altered(&checkpoint[..910], 886, 1));
    broken.push(altered(&checkpoint[..877], 875, 1));
    for bad in &broken {
        assert!(validate_native(bad, "Hero", 7).is_err());
        feed(&sink, bad);
        check(&path, &checkpoint, &upload);
    }
    fs::write(sibling(&path, "bak"), &broken[0]).unwrap();
    feed(&sink, &upload);
    check(&path, &checkpoint, &broken[0]);
    assert_eq!(sink.report().errors.len(), broken.len() + 1);
    assert_eq!(sink.report().written, 1);

    // A valid bound demon has a length, a 90-byte record and a stat list.
    // Its bytes and any trailing extension remain exactly as sent.
    fs::write(sibling(&path, "bak"), &upload).unwrap();
    let mut bound = character(888);
    bound[886] = 1;
    bound.extend_from_slice(&4u16.to_le_bytes());
    bound.extend(0u8..90);
    bound.extend_from_slice(b"gf\xff\x01\xde\xad");
    seal(&mut bound);
    feed(&sink, &bound);
    check(&path, &bound, &checkpoint);
    let joined = native(&path, &fs::read(&path).unwrap());
    feed(&joined, &bound);
    assert_eq!(joined.report().written, 1);
    check(&path, &bound, &checkpoint);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn hardcore_death_survives_replay_failed_staging_and_late_leave() {
    let d = dir("native-hardcore");
    let path = d.join("slot.d2s");
    let upload = character(1000);
    let checkpoint = character(1100);
    let death = altered(&checkpoint, 0x14, 0x0c);
    fs::write(&path, &upload).unwrap();
    let sink = native(&path, &upload);
    feed(&sink, &checkpoint);
    let blocked = sibling(&path, "tmp");
    fs::write(&blocked, b"busy").unwrap();
    feed(&sink, &death);
    fs::remove_file(blocked).unwrap();
    feed(&sink, &upload);
    check(&path, &checkpoint, &upload);
    feed(&sink, &death);
    feed(&sink, &death);
    check(&path, &death, &checkpoint);
    sink.left();
    feed(&sink, &checkpoint);
    check(&path, &death, &checkpoint);
    let final_dead = altered(&death, 0x15, 5);
    feed(&sink, &final_dead);
    sink.frame(&[GAME_EXIT]);
    check(&path, &final_dead, &death);
    // The roster must still be able to display a dead character.
    validate_native(&fs::read(&path).unwrap(), "Hero", 7).unwrap();
    let report = sink.report();
    assert_eq!((report.written, report.after_leave, report.errors.len()), (4, 1, 3));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn softcore_death_allows_a_shorter_return_and_duplicate_rejoin() {
    let d = dir("native-softcore");
    let path = d.join("slot.d2s");
    let upload = altered(&character(70_000), 0x14, 0);
    let died = altered(&character(80_000), 0x14, 8);
    let leave = altered(&character(888), 0x14, 0);
    fs::write(&path, &upload).unwrap();
    let sink = native(&path, &upload);
    feed(&sink, &died);
    check(&path, &died, &upload);
    sink.left();
    feed(&sink, &leave);
    sink.frame(&[GAME_EXIT]);
    assert!(sink.report().errors.is_empty());
    check(&path, &leave, &died);
    let rejoined = native(&path, &fs::read(&path).unwrap());
    feed(&rejoined, &leave);
    rejoined.left();
    feed(&rejoined, &leave);
    rejoined.frame(&[GAME_EXIT]);
    check(&path, &leave, &died);
    let report = rejoined.report();
    assert_eq!((report.written, report.after_leave, report.errors.len()), (2, 1, 0));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn disconnect_before_any_final_part_reports_the_unconfirmed_leave_once() {
    let d = dir("native-disconnect");
    let path = d.join("slot.d2s");
    let upload = character(1000);
    let checkpoint = character(1100);
    fs::write(&path, &upload).unwrap();
    let sink = native(&path, &upload);
    feed(&sink, &checkpoint);
    sink.left();
    let timeout = sink.wait_ended(Duration::ZERO);
    assert!(!timeout.ended && timeout.errors.len() == 1);
    assert!(sink.report().errors.is_empty());
    sink.end();
    sink.end();
    feed(&sink, &upload);
    assert_eq!(sink.report().errors.len(), 1);
    check(&path, &checkpoint, &upload);
    // A server-side end can return the final save before the drain.
    let clean = native(&path, &checkpoint);
    feed(&clean, &checkpoint);
    clean.left();
    clean.frame(&[GAME_EXIT]);
    clean.end();
    assert!(clean.report().errors.is_empty());
    check(&path, &checkpoint, &upload);
    fs::remove_dir_all(d).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn linked_parent_substituted_after_upload_cannot_redirect_returns() {
    let d = dir("native-parent");
    let staged = d.join("staged");
    let other = d.join("other");
    fs::create_dir(&staged).unwrap();
    fs::create_dir(&other).unwrap();
    let upload = character(1000);
    let backup = character(950);
    for dir in [&staged, &other] {
        fs::write(dir.join("slot.d2s"), &upload).unwrap();
        fs::write(dir.join("slot.d2s.bak"), &backup).unwrap();
    }
    let sink = native(&staged.join("slot.d2s"), &upload);
    fs::rename(&staged, d.join("original")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, &staged).unwrap();
    #[cfg(windows)]
    crate::open_game::test_junction::create(&staged, &other);
    feed(&sink, &character(1100));
    let report = sink.report();
    assert_eq!(report.written, 0);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].contains("no longer a plain directory"));
    #[cfg(windows)]
    fs::remove_dir(&staged).unwrap();
    check(&other.join("slot.d2s"), &upload, &backup);
    check(&d.join("original/slot.d2s"), &upload, &backup);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn invalid_returns_preserve_the_last_checkpoint_and_backup() {
    let d = dir("native-invalid");
    let path = d.join("Hero.d2s");
    let upload = character(1000);
    fs::write(&path, &upload).unwrap();
    let sink = native(&path, &upload);
    let checkpoint = character(1100);
    feed(&sink, &checkpoint);
    feed(&sink, &checkpoint);
    check(&path, &checkpoint, &upload);
    let mut corrupt = upload.clone();
    corrupt[999] ^= 1;
    for bad in [
        corrupt,
        altered(&upload, 4, 96),
        altered(&upload, 4, 104),
        altered(&upload, 0x18, 2),
        altered(&upload, 0x12b, b'Z'),
        altered(&upload, 0x1c, 1),
        altered(&upload, 0x14, 0),
        upload[..950].to_vec(),
    ] {
        let errors = sink.report().errors.len();
        feed(&sink, &bad);
        assert_eq!(sink.report().errors.len(), errors + 1);
        check(&path, &checkpoint, &upload);
    }
    let dead = altered(&checkpoint, 0x14, 0x0c);
    feed(&sink, &dead);
    check(&path, &dead, &checkpoint);
    assert_eq!(sink.report().written, 3);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn malformed_sequences_never_complete_from_stale_parts() {
    let d = dir("native-parts");
    let path = d.join("Hero.d2s");
    let upload = character(1000);
    let backup = character(950);
    fs::write(&path, &upload).unwrap();
    fs::write(sibling(&path, "bak"), &backup).unwrap();
    let sink = native(&path, &upload);
    let returned = character(4 * PART_MAX);
    let parts = return_parts(&returned);
    let frame = |part: &s2c::SavePart| ServerMessage::SavePart(part.clone()).encode();
    for bad in [
        vec![SAVE_PART, 1],
        frame(&s2c::SavePart {
            save_size: 2000,
            ..parts[1].clone()
        }),
        frame(&s2c::SavePart {
            first_part: 2,
            ..parts[1].clone()
        }),
        frame(&s2c::SavePart {
            data: vec![],
            ..parts[1].clone()
        }),
        frame(&s2c::SavePart {
            save_size: D2R_UPLOAD_LIMIT as u32,
            ..parts[0].clone()
        }),
        frame(&s2c::SavePart {
            save_size: 3,
            ..parts[0].clone()
        }),
    ] {
        let errors = sink.report().errors.len();
        sink.frame(&frame(&parts[0]));
        sink.frame(&bad);
        for part in &parts[1..] {
            sink.frame(&frame(part));
        }
        assert!(sink.report().errors.len() > errors);
        check(&path, &upload, &backup);
    }
    let errors = sink.report().errors.len();
    sink.frame(&frame(&parts[0]));
    feed(&sink, &returned);
    assert_eq!(sink.report().errors.len(), errors + 1);
    sink.left();
    sink.frame(&frame(&parts[0]));
    sink.end();
    sink.end();
    assert_eq!(sink.report().errors.len(), errors + 2);
    assert_eq!(sink.report().written, 1);
    check(&path, &returned, &upload);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn same_name_replacements_and_unrelated_backups_are_never_overwritten() {
    let d = dir("native-replaced");
    let path = d.join("Hero.d2s");
    let upload = character(1000);
    let backup = character(1100);
    let sink = native(&path, &upload);
    let returned = character(1200);
    fs::write(sibling(&path, "bak"), &backup).unwrap();
    feed(&sink, &returned);
    assert!(!path.try_exists().unwrap());
    for replacement in [altered(&upload, 900, 0), altered(&upload, 4, 96)] {
        fs::write(&path, &replacement).unwrap();
        feed(&sink, &returned);
        check(&path, &replacement, &backup);
    }
    fs::write(&path, &upload).unwrap();
    for other in [altered(&backup, 4, 96), altered(&backup, 0x1c, 1)] {
        fs::write(sibling(&path, "bak"), &other).unwrap();
        feed(&sink, &returned);
        check(&path, &upload, &other);
    }
    assert_eq!(sink.report().errors.len(), 5);
    assert_eq!(sink.report().written, 0);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn interrupted_file_staging_leaves_both_originals_and_retries_cleanly() {
    let d = dir("native-staging");
    let path = d.join("Hero.d2s");
    let upload = character(1000);
    let backup = character(950);
    fs::write(&path, &upload).unwrap();
    fs::write(sibling(&path, "bak"), &backup).unwrap();
    let sink = native(&path, &upload);
    let returned = character(1300);
    for ext in ["tmp", "bak.tmp", "bak.prev"] {
        let blocked = sibling(&path, ext);
        fs::write(&blocked, b"another writer").unwrap();
        feed(&sink, &returned);
        assert_eq!(fs::read(&blocked).unwrap(), b"another writer");
        fs::remove_file(blocked).unwrap();
        check(&path, &upload, &backup);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow reads but deny delete sharing to fail only the final rename.
        let _held = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        feed(&sink, &returned);
        check(&path, &upload, &backup);
    }
    assert_eq!(sink.report().written, 0);
    assert_eq!(sink.report().errors.len(), 3 + usize::from(cfg!(windows)));
    feed(&sink, &returned);
    check(&path, &returned, &upload);
    assert_eq!(sink.report().written, 1);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn split_saves_same_named_returns_and_backups_stay_in_their_own_folders() {
    let root = dir("split-returns");
    let classic_dir = root.join("1.14d-saves");
    let native_dir = root.join("d2r-saves");
    fs::create_dir(&classic_dir).unwrap();
    fs::create_dir(&native_dir).unwrap();
    let old = classic_dir.join("Hero.d2s");
    let new = native_dir.join("Hero.d2s");
    let loose = root.join("Hero.d2s");
    let mut legacy = vec![0; 765];
    legacy[..4].copy_from_slice(&d2_save::save_header::MAGIC);
    legacy[4..8].copy_from_slice(&96u32.to_le_bytes());
    legacy[20..24].copy_from_slice(b"Hero");
    legacy[0x2b] = 1;
    seal(&mut legacy);
    let modern = character(1000);
    fs::write(&old, &legacy).unwrap();
    fs::write(&new, &modern).unwrap();
    fs::write(&loose, b"untouched").unwrap();
    let classic_sink = SaveSink::for_upload(old.clone(), &legacy);
    let native_sink = native(&new, &modern);
    let progressed = altered(&legacy, 0x2b, 2);
    let returned = altered(&modern, 0x1b, 43);
    feed(&classic_sink, &progressed);
    check(&old, &progressed, &legacy);
    assert_eq!(fs::read(&new).unwrap(), modern);
    assert!(!sibling(&new, "bak").exists());
    feed(&native_sink, &returned);
    check(&new, &returned, &modern);
    check(&old, &progressed, &legacy);
    assert_eq!(fs::read(&loose).unwrap(), b"untouched");
    assert!(!sibling(&loose, "bak").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn classic_path_refuses_native_upload_return_destination_or_backup() {
    let d = dir("native-classic");
    let path = d.join("Hero.d2s");
    let native = character(1000);
    let classic = altered(&native, 4, 96);
    assert!(validate_upload(&native, "Hero", 7, None).is_err());
    assert!(validate_upload(&classic, "Hero", 3, None).is_ok());
    fs::write(&path, &classic).unwrap();
    let refused = SaveSink::for_upload(path.clone(), &native);
    feed(&refused, &classic);
    assert_eq!(refused.report().errors.len(), 1);
    assert!(write_back(&path, &native).is_err());
    assert_eq!(fs::read(&path).unwrap(), classic);
    assert!(!sibling(&path, "bak").try_exists().unwrap());
    fs::write(&path, &native).unwrap();
    assert!(write_back(&path, &classic).is_err());
    assert_eq!(fs::read(&path).unwrap(), native);
    fs::write(&path, &classic).unwrap();
    fs::write(sibling(&path, "bak"), &native).unwrap();
    assert!(write_back(&path, &classic).is_err());
    check(&path, &classic, &native);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn no_return_and_invalid_upload_are_reported() {
    let d = dir("native-missing");
    let path = d.join("Hero.d2s");
    let original = character(1000);
    fs::write(&path, &original).unwrap();
    let sink = native(&path, &original);
    sink.left();
    sink.end();
    assert_eq!(sink.report().errors.len(), 1);
    let refused = native(&path, &altered(&original, 4, 96));
    feed(&refused, &character(1200));
    assert_eq!(refused.report().errors.len(), 1);
    assert_eq!(refused.report().written, 0);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!sibling(&path, "bak").try_exists().unwrap());
    fs::remove_dir_all(d).unwrap();
}

/// Scripted reads exercise the same bounded drain and real save sink without a socket or global ticket.
#[derive(Default)]
struct EarlyLeave {
    broken_write: bool,
    timeout_failed: bool,
    sent: bool,
    frames: std::collections::VecDeque<io::Result<Vec<u8>>>,
}

impl EarlyLeave {
    fn queue(&mut self, save: &[u8]) {
        for part in return_parts(save) {
            self.frames.push_back(Ok(ServerMessage::SavePart(part).encode()));
        }
    }
}

impl LeaveSession for EarlyLeave {
    fn send_leave(&mut self) -> io::Result<()> {
        assert!(!self.sent, "duplicate Leave");
        self.sent = true;
        if self.broken_write { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(()) }
    }

    fn set_drain_timeout(&self) -> io::Result<()> {
        assert!(self.sent);
        if self.timeout_failed { Err(io::ErrorKind::InvalidInput.into()) } else { Ok(()) }
    }

    fn read_return(&mut self, raw: &mut Vec<u8>, nonblocking: bool) -> io::Result<bool> {
        assert!(self.sent);
        assert_eq!(nonblocking, self.timeout_failed);
        let Some(frame) = self.frames.pop_front() else { return Ok(false) };
        *raw = frame?;
        Ok(true)
    }
}

#[test]
fn early_leave_recovers_native_returns_even_after_a_failed_write_or_timeout_setup() {
    let d = dir("early-native");
    let path = d.join("Hero.d2s");
    let upload = character(1100);
    let returned = character(10_200);
    for broken_write in [false, true] {
        for timeout_failed in [false, true] {
            fs::write(&path, &upload).unwrap();
            let sink = native(&path, &upload);
            let mut session = EarlyLeave { broken_write, timeout_failed, ..Default::default() };
            session.frames.push_back(Ok(vec![GAME_END]));
            session.frames.push_back(Err(io::ErrorKind::Interrupted.into()));
            session.frames.push_back(Err(io::ErrorKind::WouldBlock.into()));
            session.queue(&returned);
            session.frames.push_back(Ok(vec![GAME_EXIT]));
            session.frames.push_back(Ok(vec![GAME_END]));
            let leave = leave_before_play(&mut session, Some(&sink));
            assert_eq!(leave.err().map(|e| e.kind()), broken_write.then_some(io::ErrorKind::BrokenPipe));
            assert_eq!(session.frames.len(), 1, "stop at the exit, not the preceding game end");
            assert_eq!(sink.wait_ended(Duration::ZERO), SinkReport {
                written: 1, after_leave: 1, ended: true, ..Default::default()
            });
            check(&path, &returned, &upload);
        }
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn early_leave_preserves_native_files_on_invalid_returns_and_disconnects() {
    let d = dir("early-invalid");
    let path = d.join("Hero.d2s");
    let upload = character(1100);
    let backup = character(1000);
    fs::write(&path, &upload).unwrap();
    fs::write(sibling(&path, "bak"), &backup).unwrap();
    let mut truncated = upload[..887].to_vec();
    seal(&mut truncated);
    for invalid in [Some(truncated), Some(named(b"Other")), None] {
        let sink = native(&path, &upload);
        let mut session = EarlyLeave::default();
        if let Some(bytes) = invalid {
            session.queue(&bytes);
            session.frames.push_back(Ok(vec![GAME_EXIT]));
        } else {
            session.queue(&character(1200));
            session.frames.truncate(1);
            session.frames.push_back(Err(io::ErrorKind::ConnectionReset.into()));
        }
        leave_before_play(&mut session, Some(&sink)).unwrap();
        let report = sink.wait_ended(Duration::ZERO);
        assert!(report.ended && report.written == 0 && report.errors.len() == 1, "{report:?}");
        assert!(session.frames.is_empty());
        check(&path, &upload, &backup);
    }

    // Both halves of the connection failed before a frame arrived. Wake the worker immediately.
    let sink = native(&path, &upload);
    let mut session = EarlyLeave { broken_write: true, ..Default::default() };
    assert_eq!(leave_before_play(&mut session, Some(&sink)).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    let report = sink.wait_ended(Duration::ZERO);
    assert!(report.ended && report.written == 0 && !report.errors.is_empty(), "{report:?}");
    check(&path, &upload, &backup);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn early_leave_keeps_recovery_files_when_staging_or_later_validation_fails() {
    let d = dir("early-recovery");
    let path = d.join("Hero.d2s");
    let upload = character(1000);
    let checkpoint = character(1200);
    let backup = character(950);
    fs::write(&path, &upload).unwrap();
    fs::write(sibling(&path, "bak"), &backup).unwrap();

    // A preexisting stage must neither be overwritten nor displace either recovery file.
    let stage = sibling(&path, "tmp");
    fs::write(&stage, b"busy").unwrap();
    let sink = native(&path, &upload);
    let mut blocked = EarlyLeave::default();
    blocked.queue(&checkpoint);
    blocked.frames.push_back(Ok(vec![GAME_EXIT]));
    leave_before_play(&mut blocked, Some(&sink)).unwrap();
    let report = sink.wait_ended(Duration::ZERO);
    assert!(report.ended && report.written == 0 && report.errors.len() == 1, "{report:?}");
    assert_eq!(fs::read(&stage).unwrap(), b"busy");
    fs::remove_file(stage).unwrap();
    check(&path, &upload, &backup);

    let sink = native(&path, &upload);
    let mut session = EarlyLeave::default();
    session.queue(&checkpoint);
    session.queue(&named(b"Foreign"));
    session.frames.push_back(Ok(vec![GAME_EXIT]));
    leave_before_play(&mut session, Some(&sink)).unwrap();
    let report = sink.wait_ended(Duration::ZERO);
    assert!(report.ended && report.written == 1 && report.errors.len() == 1, "{report:?}");
    check(&path, &checkpoint, &upload);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn early_leave_drains_classic_returns_and_skips_realm_reads() {
    let d = dir("early-classic");
    let path = d.join("Hero.d2s");
    let upload = b"classic upload";
    let returned = [0x42; 511];
    fs::write(&path, upload).unwrap();
    let sink = SaveSink::for_upload(path.clone(), upload);
    let mut session = EarlyLeave::default();
    session.queue(&returned);
    session.frames.push_back(Ok(vec![GAME_EXIT]));
    leave_before_play(&mut session, Some(&sink)).unwrap();
    assert_eq!(sink.wait_ended(Duration::ZERO), SinkReport {
        written: 1, after_leave: 1, ended: true, ..Default::default()
    });
    check(&path, &returned, upload);

    let sink = SaveSink::for_upload(path.clone(), &returned);
    let mut interrupted = EarlyLeave::default();
    interrupted.queue(&[1; 600]);
    interrupted.frames.truncate(1);
    leave_before_play(&mut interrupted, Some(&sink)).unwrap();
    let report = sink.wait_ended(Duration::ZERO);
    assert!(report.ended && report.written == 0 && report.errors.len() == 1, "{report:?}");
    check(&path, &returned, upload);

    for broken_write in [false, true] {
        let mut realm = EarlyLeave { broken_write, ..Default::default() };
        realm.frames.push_back(Ok(vec![GAME_EXIT]));
        assert_eq!(leave_before_play(&mut realm, None).is_err(), broken_write);
        assert!(realm.sent && realm.frames.len() == 1);
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn native_level_ceiling_follows_data_profile() {
    use d2_tables::DataProfile;

    static EXTENDED_TABLES: std::sync::LazyLock<TxtSaveTables> =
        std::sync::LazyLock::new(|| TxtSaveTables::default().with_profile(DataProfile::D2r34Extended));

    let mut extended_base = character(1000);
    extended_base[4..8].copy_from_slice(&d2_save::d2r::EXTENDED_VERSION.to_le_bytes());
    extended_base[833..839].copy_from_slice(b"gf\xff\x03if");
    seal(&mut extended_base);

    let Target::Native(extended_target) = Target::native(&extended_base, &EXTENDED_TABLES) else {
        panic!("expected extended native target");
    };
    for level in [1, 99, 120, 127] {
        let save = altered(&extended_base, 0x1b, level);
        assert!(native_image(&save, &EXTENDED_TABLES).is_ok(), "extended native_image level {level}");
        let part = return_parts(&save).into_iter().next().unwrap();
        assert!(extended_target.checkpoint_part(0, &part), "extended checkpoint_part level {level}");
    }
    for level in [0, 128] {
        let save = altered(&extended_base, 0x1b, level);
        assert!(native_image(&save, &EXTENDED_TABLES).is_err(), "extended native_image level {level}");
        let part = return_parts(&save).into_iter().next().unwrap();
        assert!(!extended_target.checkpoint_part(0, &part), "extended checkpoint_part level {level}");
    }

    let vanilla_base = character(1000);
    let Target::Native(vanilla_target) = Target::native(&vanilla_base, &TABLES) else {
        panic!("expected vanilla native target");
    };
    let lvl99 = altered(&vanilla_base, 0x1b, 99);
    assert!(native_image(&lvl99, &TABLES).is_ok());
    assert!(vanilla_target.checkpoint_part(0, &return_parts(&lvl99)[0]));

    for level in [0, 100] {
        let save = altered(&vanilla_base, 0x1b, level);
        assert!(native_image(&save, &TABLES).is_err(), "vanilla native_image level {level}");
        let part = return_parts(&save).into_iter().next().unwrap();
        assert!(!vanilla_target.checkpoint_part(0, &part), "vanilla checkpoint_part level {level}");
    }
}
