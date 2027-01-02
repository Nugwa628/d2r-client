//! What a classic game proves about its last save, beside what it writes back.
use super::super::*;
use super::{dir, return_parts};
use std::fs;

/// What the server and the connection do, in order.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// The parts of the save with this tag from the first number up to the second.
    Parts(u8, usize, usize),
    /// The same with another advertised size in the later parts.
    Resized(u8),
    /// The connection skips a block.
    Drop,
    Leave,
    Exit,
    /// The connection ends, or the drain gives up.
    Gone,
}

use Step::*;

const ALL: usize = usize::MAX;

fn save(tag: u8) -> Vec<u8> {
    vec![tag; 600]
}

/// The report, the last save that the game proves, and the file.
fn play(steps: &[Step]) -> (SinkReport, Option<Vec<u8>>, Vec<u8>) {
    // The tests run at the same time, each game in a directory of its own.
    static GAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let d = dir(&format!("final-image-{}", GAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let path = d.join("Hero.d2s");
    fs::write(&path, b"uploaded").unwrap();
    let sink = SaveSink::with_target(path, Target::Classic);
    let mut drops = 0;
    for step in steps {
        assert_eq!(sink.final_image(), None, "the game still runs");
        match *step {
            Parts(tag, from, to) => {
                for part in return_parts(&save(tag)).into_iter().take(to).skip(from) {
                    sink.frame_with_drops(&ServerMessage::SavePart(part).encode(), Some(drops));
                }
            }
            Resized(tag) => {
                for (i, mut part) in return_parts(&save(tag)).into_iter().enumerate() {
                    part.save_size += u32::from(i == 0);
                    sink.frame_with_drops(&ServerMessage::SavePart(part).encode(), Some(drops));
                }
            }
            Drop => drops += 1,
            Leave => sink.left(),
            Exit => sink.frame_with_drops(&[GAME_EXIT], Some(drops)),
            Gone => sink.end(),
        }
    }
    // The drain always cleans up.
    sink.end();
    let seen = (sink.report(), sink.final_image(), fs::read(&sink.path).unwrap());
    fs::remove_dir_all(d).unwrap();
    seen
}

#[test]
fn only_a_save_from_after_the_leave_with_a_confirmed_exit_is_the_last_one() {
    assert!(return_parts(&save(1)).len() > 2);
    let cases: [(&[Step], bool, u8, u32); 16] = [
        (&[Leave, Parts(1, 0, ALL), Exit], true, 1, 1),
        (&[Parts(1, 0, ALL), Leave, Parts(2, 0, ALL), Exit], true, 2, 1),
        // A new save replaces the checkpoint on its way, or comes after it.
        (&[Parts(1, 0, 1), Leave, Parts(2, 0, ALL), Exit], true, 2, 1),
        (&[Parts(1, 0, 1), Leave, Parts(1, 1, ALL), Parts(2, 0, ALL), Exit], true, 2, 2),
        (&[Leave, Parts(1, 0, ALL), Parts(2, 0, ALL), Exit], true, 2, 2),
        (&[Drop, Parts(1, 0, ALL), Leave, Parts(2, 0, ALL), Exit], true, 2, 1),
        // The checkpoint only ended after the leave.
        (&[Parts(1, 0, 1), Leave, Parts(1, 1, ALL), Exit], false, 1, 1),
        (&[Parts(1, 0, 1), Leave, Parts(1, 1, ALL), Gone], false, 1, 1),
        (&[Parts(1, 0, 2), Leave, Parts(1, 2, ALL), Exit], false, 1, 1),
        // Nobody confirmed the exit.
        (&[Leave, Parts(1, 0, ALL), Gone], false, 1, 1),
        (&[Leave, Parts(1, 0, ALL)], false, 1, 1),
        (&[Parts(1, 0, ALL), Leave, Exit], false, 1, 0),
        // What the connection skipped can have been a newer save.
        (&[Leave, Drop, Parts(1, 0, ALL), Exit], false, 1, 1),
        (&[Leave, Parts(1, 0, 1), Drop, Parts(1, 1, ALL), Exit], false, 1, 1),
        (&[Leave, Parts(1, 0, ALL), Drop, Exit], false, 1, 1),
        (&[Leave, Resized(1), Exit], false, 1, 1),
    ];
    for (steps, proven, file, after_leave) in cases {
        let (report, last, written) = play(steps);
        assert_eq!(last, proven.then(|| save(file)), "{steps:?}");
        // The write-back keeps all of them.
        assert_eq!(written, save(file), "{steps:?}");
        assert!(report.after_leave == after_leave && report.ended && report.errors.is_empty(), "{steps:?}: {report:?}");
    }
}

#[test]
fn a_save_that_is_not_whole_takes_the_proof_of_the_one_before() {
    let cases: [(&[Step], Vec<u8>); 3] = [
        (&[Leave, Exit], b"uploaded".to_vec()),
        (&[Leave, Parts(1, 0, 1), Exit], b"uploaded".to_vec()),
        (&[Leave, Parts(1, 0, ALL), Parts(2, 0, 1), Exit], save(1)),
    ];
    for (steps, file) in cases {
        let (_, last, written) = play(steps);
        assert_eq!((last, written), (None, file), "{steps:?}");
    }
}

#[test]
fn a_save_that_could_not_be_written_proves_nothing() {
    let d = dir("final-image-failed");
    let path = d.join("Hero.d2s");
    fs::write(&path, b"uploaded").unwrap();
    let sink = SaveSink::with_target(path, Target::Classic);
    sink.left();
    fs::write(sibling(&sink.path, "tmp"), b"occupied").unwrap();
    for part in return_parts(&save(1)) {
        sink.frame(&ServerMessage::SavePart(part).encode());
    }
    sink.frame(&[GAME_EXIT]);
    assert_eq!((sink.final_image(), sink.report().errors.len()), (None, 1));
    fs::remove_dir_all(d).unwrap();
}
