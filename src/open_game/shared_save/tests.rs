use super::*;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

// Exercise shared admission without changing the process-wide rules in a test binary.
impl NativeAdmission {
    pub(crate) fn acquire_shared_fixture(game: &OpenGame) -> io::Result<Self> {
        Self::acquire_mode(game, true)
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "shared-save-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn ticket(&self, name: &str) -> OpenGame {
        let game = OpenGame::synthetic_ticket(self.0.join(name));
        fs::write(&game.sink.path, game.save.as_slice()).unwrap();
        game
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn snapshot(game: &OpenGame, generation: u64, final_save: bool) -> Snapshot {
    let mut character = game.save.as_ref().clone();
    character[0x15] = generation as u8;
    let checksum = d2_save::save_header::checksum(&character);
    character[12..16].copy_from_slice(&checksum.to_le_bytes());
    let mut stash = d2_save::stash::Stash::empty();
    stash.pages[0].gold = generation as u32;
    Snapshot {
        generation,
        final_save,
        character,
        stash: stash.encode_native(&TxtSaveTables::default()).unwrap(),
    }
}

#[test]
fn reservations_follow_admission_then_writeback_even_with_retained_sink() {
    let d = Scratch::new();
    let game = d.ticket("Hero.d2s");
    let other = d.ticket("Copy.d2s");
    let pending = NativeAdmission::acquire_mode(&game, true).unwrap();
    assert!(game.sink.shared_upload().unwrap().is_empty());
    assert!(NativeAdmission::acquire_mode(&other, true).is_err());
    drop(pending);
    let active = NativeAdmission::acquire_mode(&other, true).unwrap().into_writeback();
    assert!(NativeAdmission::acquire_mode(&game, true).is_err());
    retire(&other.sink);
    assert!(other.sink.shared_snapshot(&snapshot(&other, 1, true)).is_err());
    drop(active);
    drop(NativeAdmission::acquire_mode(&game, true).unwrap());
    assert!(game.sink.shared_upload().is_err());
}

#[test]
fn only_absence_allows_empty_upload() {
    for bytes in [&[][..], b"truncated", &vec![0; MAX_IMAGE + 1]] {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let path = d.0.join("ModernSharedStashHardCoreV2.d2i");
        fs::write(&path, bytes).unwrap();
        let upload = NativeAdmission::acquire_mode(&game, true).and_then(|_admission| game.sink.shared_upload());
        assert!(upload.is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn checkpoint_then_final_requires_exit_and_preserves_backup() {
    for exit in [false, true] {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let sink = &game.sink;
        let _guards = NativeAdmission::acquire_mode(&game, true).unwrap().into_writeback();
        let first = snapshot(&game, 1, false);
        let last = snapshot(&game, 2, true);
        sink.left();
        sink.shared_snapshot(&first).unwrap();
        assert_eq!(sink.report().after_leave, 0);
        sink.shared_snapshot(&last).unwrap();
        assert!(!sink.report().ended);
        if exit {
            sink.frame(&[GAME_EXIT]);
        } else {
            sink.end();
        }
        let report = sink.report();
        assert_eq!((report.written, report.after_leave, report.ended), (2, 1, true));
        assert_eq!(report.errors.is_empty(), exit);
        assert_eq!(sink.final_image(), exit.then(|| last.character.clone()));
        assert_eq!(fs::read(&sink.path).unwrap(), last.character);
        assert_eq!(fs::read(sibling(&sink.path, "bak")).unwrap(), first.character);
        assert_eq!(fs::read(d.0.join("ModernSharedStashHardCoreV2.d2i")).unwrap(), last.stash);
    }
}

#[test]
fn shared_final_counts_once_in_either_host_order_or_after_local_leave() {
    for (early, host) in [(true, true), (false, true), (false, false)] {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let sink = &game.sink;
        let _guards = NativeAdmission::acquire_shared_fixture(&game).unwrap().into_writeback();
        let first = snapshot(&game, 1, false);
        let last = snapshot(&game, 2, true);
        sink.shared_snapshot(&first).unwrap();
        if early {
            sink.shared_snapshot(&last).unwrap();
            assert!(sink.report().errors.is_empty());
            assert_eq!(fs::read(&sink.path).unwrap(), last.character);
        }
        if host {
            observe_with(&[GAME_END], || Some(sink.clone()));
        }
        sink.left();
        if early {
            assert_eq!(sink.report().after_leave, 0);
        } else {
            sink.shared_snapshot(&last).unwrap();
        }
        sink.frame(&[GAME_EXIT]);
        sink.end();
        let report = sink.report();
        assert_eq!((report.written, report.after_leave, report.ended), (2, 1, true));
        assert!(report.errors.is_empty() && report.join_failed.is_none());
        assert_eq!(sink.final_image().as_ref(), Some(&last.character));
        assert_eq!(fs::read(&sink.path).unwrap(), last.character);
        assert_eq!(fs::read(sibling(&sink.path, "bak")).unwrap(), first.character);
        assert_eq!(fs::read(d.0.join("ModernSharedStashHardCoreV2.d2i")).unwrap(), last.stash);
    }
}

#[test]
fn early_pair_needs_final_host_end_and_clean_exit_on_the_same_stream() {
    for case in [
        "bare", "cleanup", "checkpoint", "bad end", "bad exit", "eof",
        "drop", "replay", "error", "retired", "expired",
    ] {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let sink = &game.sink;
        let guards = NativeAdmission::acquire_shared_fixture(&game).unwrap().into_writeback();
        let pair = snapshot(&game, 1, case != "checkpoint");
        sink.shared_snapshot(&pair).unwrap();
        assert!(sink.report().errors.is_empty());
        match case {
            "bare" | "cleanup" => (),
            "bad end" => sink.frame(&[GAME_END, 0]),
            _ => sink.frame(&[GAME_END]),
        }
        if case != "bare" {
            sink.left();
        }
        match case {
            "replay" => assert!(sink.shared_snapshot(&pair).is_err()),
            "error" => sink.frame(&[SYSTEM_ERROR]),
            "retired" => assert!(!retire(sink)),
            "expired" => drop(guards),
            _ => (),
        }
        match case {
            "eof" => sink.end(),
            "bad exit" => sink.frame(&[GAME_EXIT, 0]),
            "drop" => sink.frame_with_drops(&[GAME_EXIT], Some(1)),
            _ => sink.frame(&[GAME_EXIT]),
        }
        sink.frame(&[GAME_END]);
        sink.frame(&[GAME_EXIT]);
        let report = sink.report();
        assert!(report.ended, "{case}");
        assert_eq!((report.written, report.after_leave, report.errors.len()), (1, 0, 1), "{case}");
        assert_eq!(fs::read(&sink.path).unwrap(), pair.character);
        assert_eq!(fs::read(d.0.join("ModernSharedStashHardCoreV2.d2i")).unwrap(), pair.stash);
    }
}

#[test]
fn interrupted_streams_and_bad_pairs_latch_before_any_write() {
    for case in 0..11 {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let sink = &game.sink;
        let _guards = NativeAdmission::acquire_mode(&game, true).unwrap().into_writeback();
        sink.left();
        let mut bad = snapshot(&game, 1, true);
        match case {
            0 => sink.frame(&[SAVE_PART]),
            1 => sink.frame_with_drops(&[0xe5], Some(1)),
            2 => sink.shared_failure(&invalid("partial E5")),
            3 => bad.generation = 0,
            4 => bad.generation = 2,
            5 => bad.stash.clear(),
            6 => {
                bad.character[0x1c] ^= 1;
                let checksum = d2_save::save_header::checksum(&bad.character);
                bad.character[12..16].copy_from_slice(&checksum.to_le_bytes());
            }
            7 => bad.character.resize(MAX_IMAGE + 1, 0),
            8 => {
                bad.stash.pop();
            }
            9 => bad.stash.resize(MAX_IMAGE + 1, 0),
            _ => fs::write(d.0.join("ModernSharedStashHardCoreV2.d2i"), b"external").unwrap(),
        }
        assert!(sink.shared_snapshot(&bad).is_err());
        assert!(sink.shared_snapshot(&snapshot(&game, 1, true)).is_err());
        sink.frame(&[GAME_EXIT]);
        let report = sink.report();
        assert_eq!((report.written, report.after_leave, report.errors.len()), (0, 0, 1));
        assert_eq!(fs::read(&sink.path).unwrap(), game.save.as_slice());
        assert!(!sibling(&sink.path, "bak").exists());
    }
}

#[test]
fn checkpoint_alone_replay_and_post_final_are_never_confirmed() {
    for case in 0..3 {
        let d = Scratch::new();
        let game = d.ticket("Hero.d2s");
        let sink = &game.sink;
        let _guards = NativeAdmission::acquire_mode(&game, true).unwrap().into_writeback();
        sink.left();
        sink.shared_snapshot(&snapshot(&game, 1, case == 2)).unwrap();
        if case != 0 {
            assert!(sink.shared_snapshot(&snapshot(&game, case, true)).is_err());
        }
        sink.frame(&[GAME_EXIT]);
        assert_eq!(sink.report().written, 1);
        assert!(!sink.report().errors.is_empty());
    }
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/open_game/shared_save/_hook_shared_save_tests.rs"));

#[test]
fn post_retirement_slot_refresh_failure_blocks_ack_and_allows_cold_reload() {
    let dir = Scratch::new();
    let game = dir.ticket("Hero.d2s");
    let sink = &game.sink;
    let pair = snapshot(&game, 1, true);
    assert_ne!(pair.character.as_slice(), game.save.as_slice());
    assert!(!pair.stash.is_empty() && pair.stash.len() <= MAX_IMAGE);

    // Take the normal hero reservation, then attach a real slot with a
    // fixture-only read limit. Absence passes the preflight. The valid new
    // stash exceeds only this slot's limit, after commit retires the journal.
    let mut guards = NativeAdmission::acquire_mode(&game, false).unwrap().into_writeback();
    let slot = {
        let state = sink.lock();
        let Target::Native(target) = &state.target else { panic!("native fixture") };
        StashSlot::acquire(&sink.path, &target.image.identity, pair.stash.len() - 1).unwrap()
    };
    let path = slot.path().to_owned();
    assert!(!path.try_exists().unwrap());
    Arc::get_mut(&mut guards).unwrap().stash = Some(Mutex::new(slot));
    sink.register_shared(&guards, game.save.as_slice()).unwrap();
    assert!(sink.shared_upload().unwrap().is_empty());
    sink.left();
    let error = sink.shared_snapshot(&pair).unwrap_err();
    assert_eq!(error.to_string(), "Unsafe or oversized shared stash.");
    let committed = || {
        assert_eq!(fs::read(&sink.path).unwrap(), pair.character);
        assert_eq!(fs::read(sibling(&sink.path, "bak")).unwrap(), game.save.as_slice());
        assert_eq!(fs::read(&path).unwrap(), pair.stash);
        assert!(!sibling(&path, "pair").try_exists().unwrap());
    };
    committed();
    assert!(guards.stash().unwrap().bytes().is_none());
    assert!(sink.shared_upload().is_err());
    assert!(sink.shared_snapshot(&snapshot(&game, 1, false)).is_err());
    sink.frame(&[GAME_EXIT]);
    let report = sink.report();
    assert_eq!((report.written, report.after_leave, report.ended), (0, 0, true));
    assert_eq!(report.errors, vec![error.to_string()]);
    committed();
    drop(guards);

    // Reload from the committed files with the normal admission limit.
    static TABLES: std::sync::LazyLock<TxtSaveTables> = std::sync::LazyLock::new(TxtSaveTables::default);
    let save = fs::read(&sink.path).unwrap();
    let fresh = OpenGame {
        address: game.address, port: game.port, character: game.character.clone(),
        sink: SaveSink::with_target(sink.path.clone(), Target::native(&save, &TABLES)),
        save: Arc::new(save),
    };
    let _admission = NativeAdmission::acquire_shared_fixture(&fresh).unwrap();
    assert_eq!(fresh.sink.shared_upload().unwrap(), pair.stash);
    assert_eq!(fresh.sink.report(), SinkReport::default());
    committed();
}

#[test]
fn existing_retail_image_uploads_verbatim_and_restarts_at_one() {
    let d = Scratch::new();
    let game = d.ticket("Hero.d2s");
    let path = d.0.join("ModernSharedStashHardCoreV2.d2i");
    let prior = snapshot(&game, 27, false).stash;
    fs::write(&path, &prior).unwrap();
    let admission = NativeAdmission::acquire_mode(&game, true).unwrap();
    assert_eq!(game.sink.shared_upload().unwrap(), prior);
    let _guards = admission.into_writeback();
    let first = snapshot(&game, 1, true);
    game.sink.left();
    game.sink.shared_snapshot(&first).unwrap();
    game.sink.frame(&[GAME_EXIT]);
    assert!(game.sink.report().errors.is_empty());
    assert_eq!(fs::read(path).unwrap(), first.stash);
}

#[test]
fn confirmed_hardcore_death_cannot_be_undone_by_final_pair() {
    let d = Scratch::new();
    let game = d.ticket("Hero.d2s");
    let _guards = NativeAdmission::acquire_mode(&game, true).unwrap().into_writeback();
    let mut death = snapshot(&game, 1, false);
    death.character[0x14] |= 8;
    let checksum = d2_save::save_header::checksum(&death.character);
    death.character[12..16].copy_from_slice(&checksum.to_le_bytes());
    game.sink.shared_snapshot(&death).unwrap();
    game.sink.left();
    assert!(game.sink.shared_snapshot(&snapshot(&game, 2, true)).is_err());
    game.sink.frame(&[GAME_EXIT]);
    assert_eq!(game.sink.report().after_leave, 0);
    assert_eq!(fs::read(&game.sink.path).unwrap(), death.character);
    assert_eq!(fs::read(d.0.join("ModernSharedStashHardCoreV2.d2i")).unwrap(), death.stash);
}

#[test]
fn file_boundary_is_not_a_checkpoint_until_the_independent_confirmation() {
    let d = Scratch::new();
    let game = d.ticket("Hero.d2s");
    let _guards = NativeAdmission::acquire_mode(&game, true).unwrap().into_writeback();
    let first = snapshot(&game, 1, false);
    let mut frames = first.frames().unwrap();
    let confirm = frames.pop().unwrap();
    assert_eq!(confirm[0], d2_gs::stash::CONTROL);
    let upload = d2_gs::stash::upload_frames(&first.character, &first.stash, 0).unwrap();
    assert_eq!(upload, frames);
    assert_eq!(frames.last().unwrap(), &[d2_gs::stash::CHUNK, 0, 0]);
    assert_eq!(frames.iter().filter(|frame| frame[2] == 1).count(), 8);
    let mut inbox = d2_gs::stash::Inbox::new(0);
    for frame in frames {
        assert!(inbox.push(&frame).unwrap().is_none());
    }
    assert_eq!(game.sink.report().written, 0);
    assert!(!d.0.join("ModernSharedStashHardCoreV2.d2i").exists());
    let Some(d2_gs::stash::Update::Snapshot(confirmed)) = inbox.push(&confirm).unwrap() else { panic!("missing confirmation") };
    game.sink.shared_snapshot(&confirmed).unwrap();
    assert_eq!(game.sink.report().written, 1);
    assert_eq!(fs::read(&game.sink.path).unwrap(), first.character);
    assert_eq!(fs::read(d.0.join("ModernSharedStashHardCoreV2.d2i")).unwrap(), first.stash);
}
