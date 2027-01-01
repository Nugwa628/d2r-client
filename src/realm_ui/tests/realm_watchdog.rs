use super::super::{allow_realm_join, note_presented, note_realm_wait, note_skipped_acquire};
use d2r_render::world_limits::{heartbeat_beat, heartbeat_ms};
use std::time::Duration;

#[test]
fn queued_join_requires_the_live_healthy_realm_before_handoff() {
    let mut error = None;
    assert!(!allow_realm_join(false, &mut error, || panic!("game owns the lease")));
    assert!(error.is_none());
    assert!(allow_realm_join(true, &mut error, || Ok(())));
    assert!(!allow_realm_join(true, &mut error, || Err("lost while waiting".into())));
    assert!(!allow_realm_join(true, &mut error, || panic!("already failed")));
    assert_eq!(error.as_deref(), Some("lost while waiting"));
}

#[test]
fn realm_wait_keeps_an_armed_watchdog_alive_until_the_first_image() {
    heartbeat_beat();
    for state in [(false, false), (false, true), (true, true)] {
        let armed = heartbeat_ms();
        std::thread::sleep(Duration::from_millis(20));
        assert!(note_realm_wait(false, false, Some(state)));
        assert!(heartbeat_ms() > armed);
    }
    assert!(!note_realm_wait(false, false, Some((true, false))));
    assert!(!note_realm_wait(false, false, None));
    assert!(note_realm_wait(true, false, None));
    assert!(note_realm_wait(false, true, None));
}

#[test]
#[ignore = "requires a fresh process with no armed frame watchdog"]
fn pending_realm_does_not_arm_the_watchdog() {
    assert_eq!(heartbeat_ms(), 0);
    assert!(!note_realm_wait(false, false, Some((false, true))));
    assert!(!note_skipped_acquire(Ok(())).unwrap());
    assert_eq!(heartbeat_ms(), 0);
}

#[test]
fn skipped_acquires_refresh_without_a_loss_but_stop_on_device_failure() {
    heartbeat_beat();
    for _ in 0..3 {
        let before = heartbeat_ms();
        std::thread::sleep(Duration::from_millis(20));
        assert!(note_skipped_acquire(Ok(())).unwrap());
        assert!(heartbeat_ms() > before);
    }
    note_presented();
    assert!(!note_realm_wait(false, false, Some((true, false))));
    for _ in 0..2 {
        assert_eq!(note_skipped_acquire(Err("device lost".into())), Err("device lost".into()));
    }
}

/// A realm screen without a 3D frame (a closed session) still presents; each present keeps the armed watchdog fed.
#[test]
fn a_presented_realm_frame_refreshes_the_armed_frame_watchdog() {
    heartbeat_beat();
    let armed = heartbeat_ms();
    assert_ne!(armed, 0);
    std::thread::sleep(Duration::from_millis(30));
    note_presented();
    assert!(heartbeat_ms() >= armed + 30, "{} after {armed}", heartbeat_ms());
}
