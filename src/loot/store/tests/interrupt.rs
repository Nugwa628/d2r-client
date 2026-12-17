//! Child of loot::store::tests. Every directory is a private synthetic Scratch.
use super::*;

const MANUAL: &[u8] = b"\xef\xbb\xbf{ \"name\":\"Manual\", \"rules\":[] }\r\n";
const PRIOR: &[u8] = br#"{"enabled":false,"advanced_enabled":true,"future":17}"#;
const EDIT: &[u8] = br#"{"enabled":true,"advanced_enabled":true,"future":29}"#;

fn disk(dir: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    fs::read_dir(dir).unwrap().map(|entry| {
        let entry = entry.unwrap();
        (entry.file_name(), fs::read(entry.path()).unwrap())
    }).collect()
}

fn draft(dir: &Path) -> Settings {
    let mut s = load_in(dir).unwrap();
    s.native.name = "Fresh".into();
    s.enabled = true;
    s.advanced_enabled = false;
    s.profiles.push(Profile { name: "Spare".into(), ..Default::default() });
    s
}

fn committed(dir: &Path, expected: &[u8], future: Option<u64>) {
    assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), expected);
    let reopened = load_in(dir).unwrap();
    assert_eq!(reopened.native, Profile::parse(expected).unwrap());
    assert!(reopened.enabled && !reopened.advanced_enabled);
    assert_eq!(reopened.profiles.len(), 1);
    assert_eq!(reopened.profiles[0].name, "Spare");
    let raw = fs::read(dir.join(FLAGS)).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(json["enabled"], true);
    assert_eq!(json["advanced_enabled"], false);
    assert_eq!(json["profiles"][0]["name"], "Spare");
    assert_eq!(json.get("future").map(|v| v.as_u64().unwrap()), future);
}

#[test]
fn manual_change_after_staging_never_publishes_a_mixed_pair() {
    // Change one file between snapshot and publication, with the other file
    // unchanged. The late flags edit must also undo a newly published profile.
    for (profile, switches, change_profile) in [
        (None, None, true),
        (None, None, false),
        (None, Some(PRIOR), false),
        (Some(MANUAL), Some(PRIOR), false),
        (Some(MANUAL), Some(PRIOR), true),
    ] {
        let root = Scratch::new();
        let dir = &root.0;
        if let Some(bytes) = profile { fs::write(dir.join(PROFILE), bytes).unwrap(); }
        if let Some(bytes) = switches { fs::write(dir.join(FLAGS), bytes).unwrap(); }
        let s = draft(dir);
        let native = stage(dir, PROFILE, &s.native.encode().unwrap()).unwrap();
        let prefs = stage(dir, FLAGS, br#"{"enabled":true,"advanced_enabled":false}"#).unwrap();
        let other = br#"{"name":"External","rules":[]}"#;
        if change_profile {
            fs::write(dir.join(PROFILE), other).unwrap();
        } else {
            fs::write(dir.join(FLAGS), EDIT).unwrap();
        }
        let failure = publish_pair(dir, profile, switches, Some(native), prefs).unwrap_err();
        assert_eq!(failure, STALE);
        let kept = if change_profile { Some(other.as_slice()) } else { profile };
        let kept_flags = if change_profile { switches } else { Some(EDIT) };
        assert_eq!(read(&dir.join(PROFILE)).unwrap().as_deref(), kept);
        assert_eq!(read(&dir.join(FLAGS)).unwrap().as_deref(), kept_flags);
        let before = disk(dir);
        assert_eq!(before.len(), usize::from(kept.is_some()) + usize::from(kept_flags.is_some()));
        assert_eq!(save_in(dir, &s).unwrap_err(), STALE);
        assert_eq!(disk(dir), before);
    }
}

// Holds a file with a Windows share mode, which has no Unix counterpart.
#[cfg(windows)]
#[test]
fn flags_only_stale_edit_and_retry_preserve_manual_bytes_and_both_switches() {
    let root = Scratch::new();
    let dir = &root.0;
    fs::write(dir.join(PROFILE), MANUAL).unwrap();
    fs::write(dir.join(FLAGS), PRIOR).unwrap();
    let mut s = draft(dir);
    s.native = Profile::parse(MANUAL).unwrap();
    let stale = s.clone();
    let held = OpenOptions::new().read(true).share_mode(1).open(dir.join(FLAGS)).unwrap();
    let before = disk(dir);
    assert_ne!(save_in(dir, &s).unwrap_err(), STALE);
    assert_eq!(disk(dir), before);
    drop(held);
    save_in(dir, &s).unwrap();
    committed(dir, MANUAL, Some(17));
    let saved = disk(dir);
    assert_eq!(saved.len(), 2);
    assert_eq!(save_in(dir, &stale).unwrap_err(), STALE);
    assert_eq!(disk(dir), saved);
    fs::write(dir.join(FLAGS), EDIT).unwrap();
    let manual = disk(dir);
    assert_eq!(save_in(dir, &s).unwrap_err(), STALE);
    assert_eq!(disk(dir), manual);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    FlagsStaged, BothStaged, Marked, ProfileVisible, FlagsMoved, BothVisible,
    PriorDiscarded, Retired, RolledBack, ManualAfterProfile,
}

// Close all handles at a specific namespace boundary. Keep staged files just
// as process exit would. The delete-on-close writer lock must disappear.
fn stop(dir: &Path, s: &Settings, cut: Cut) {
    use Cut::*;
    let _lock = writer(dir).unwrap();
    let mut next = read(&dir.join(FLAGS)).unwrap().as_deref().map(flags).transpose().unwrap().unwrap_or_default();
    next.enabled = s.enabled;
    next.advanced_enabled = s.advanced_enabled;
    next.profiles.clone_from(&s.profiles);
    let mut prefs = stage(dir, FLAGS, &serde_json::to_vec(&next).unwrap()).unwrap();
    prefs.keep = true;
    if cut == FlagsStaged { return; }
    let mut native = stage(dir, PROFILE, &s.native.encode().unwrap()).unwrap();
    native.keep = true;
    if cut == BothStaged { return; }
    let marker = begin_first_save(dir).unwrap();
    if cut == Marked { return; }
    publish_one(dir, PROFILE, None, &native).unwrap();
    if cut == ProfileVisible { return; }
    if cut == ManualAfterProfile {
        fs::write(dir.join(FLAGS), EDIT).unwrap();
        return;
    }
    if cut == RolledBack {
        handle::discard(&native.file).unwrap();
        return;
    }
    let old = open_input(&dir.join(FLAGS), true).unwrap();
    if let Some(file) = &old {
        handle::move_to(file, &recovery_path(dir, FLAGS)).unwrap();
    }
    if cut == FlagsMoved { return; }
    handle::move_to(&prefs.file, &dir.join(FLAGS)).unwrap();
    if cut == BothVisible { return; }
    if let Some(file) = old {
        handle::discard(&file).unwrap();
    }
    if cut == PriorDiscarded { return; }
    finish_first_save(dir, Some(marker)).unwrap();
}

#[test]
fn first_save_namespace_boundaries_never_admit_a_mixed_pair() {
    use Cut::*;
    for prior in [None, Some(PRIOR)] {
        for cut in [FlagsStaged, BothStaged, Marked, ProfileVisible, FlagsMoved, BothVisible,
                    PriorDiscarded, Retired, RolledBack, ManualAfterProfile] {
            if prior.is_none() && matches!(cut, FlagsMoved | PriorDiscarded) { continue; }
            let root = Scratch::new();
            let dir = &root.0;
            if let Some(bytes) = prior { fs::write(dir.join(FLAGS), bytes).unwrap(); }
            let s = draft(dir);
            let fresh = s.native.encode().unwrap();
            stop(dir, &s, cut);
            assert!(!dir.join(LOCK).try_exists().unwrap());
            let snapshot = disk(dir);
            if matches!(cut, FlagsStaged | BothStaged) {
                let old = load_in(dir).unwrap();
                assert_eq!(old.native, Profile::default());
                assert!(!old.enabled && old.profiles.is_empty());
                assert_eq!(old.advanced_enabled, prior.is_some());
                assert_eq!(read(&dir.join(FLAGS)).unwrap().as_deref(), prior);
                assert_eq!(disk(dir), snapshot);
                continue;
            }
            if cut == Retired {
                committed(dir, &fresh, prior.map(|_| 17));
                assert_eq!(snapshot.len(), 2);
                continue;
            }
            assert_eq!(fs::read(dir.join(FIRST_SAVE)).unwrap(), FIRST_RECORD);
            let visible = !matches!(cut, Marked | RolledBack);
            assert_eq!(read(&dir.join(PROFILE)).unwrap().as_deref(), visible.then_some(fresh.as_slice()));
            let backed_up = matches!(cut, FlagsMoved | BothVisible);
            assert_eq!(read(&recovery_path(dir, FLAGS)).unwrap().as_deref(), prior.filter(|_| backed_up));
            let switches = read(&dir.join(FLAGS)).unwrap();
            match cut {
                FlagsMoved => assert!(switches.is_none()),
                ManualAfterProfile => assert_eq!(switches.as_deref(), Some(EDIT)),
                BothVisible | PriorDiscarded => {
                    let stored = flags(switches.as_deref().unwrap()).unwrap();
                    assert!(stored.enabled && !stored.advanced_enabled);
                    assert_eq!(stored.profiles, s.profiles);
                }
                _ => assert_eq!(switches.as_deref(), prior),
            }
            for _ in 0..2 {
                let error = load_in(dir).unwrap_err();
                assert!(error.contains("Interrupted first"), "{cut:?} {error}");
                assert_eq!(save_in(dir, &s).unwrap_err(), error);
                assert_eq!(save_in(dir, &Settings::default()).unwrap_err(), error);
                assert_eq!(disk(dir), snapshot, "{cut:?}");
            }
        }
    }
}

#[test]
fn flags_only_interrupted_replacement_keeps_previous_and_manual_profile() {
    for installed in [false, true] {
        let root = Scratch::new();
        let dir = &root.0;
        fs::write(dir.join(PROFILE), MANUAL).unwrap();
        fs::write(dir.join(FLAGS), PRIOR).unwrap();
        let mut s = load_in(dir).unwrap();
        s.enabled = true;
        s.advanced_enabled = false;
        let next = br#"{"enabled":true,"advanced_enabled":false,"future":17}"#;
        {
            let _lock = writer(dir).unwrap();
            let _active = checked(&dir.join(PROFILE), Some(MANUAL), false).unwrap();
            let mut prefs = stage(dir, FLAGS, next).unwrap();
            prefs.keep = true;
            let old = checked(&dir.join(FLAGS), Some(PRIOR), true).unwrap().unwrap();
            handle::move_to(&old, &recovery_path(dir, FLAGS)).unwrap();
            if installed { handle::move_to(&prefs.file, &dir.join(FLAGS)).unwrap(); }
        }
        let before = disk(dir);
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), MANUAL);
        assert_eq!(fs::read(recovery_path(dir, FLAGS)).unwrap(), PRIOR);
        assert_eq!(read(&dir.join(FLAGS)).unwrap().as_deref(), installed.then_some(next.as_slice()));
        assert!(!dir.join(FIRST_SAVE).try_exists().unwrap());
        let error = load_in(dir).unwrap_err();
        assert!(error.contains("interrupted loot save"));
        assert_eq!(save_in(dir, &s).unwrap_err(), error);
        assert_eq!(disk(dir), before);
    }
}

#[test]
fn failed_load_cannot_adopt_a_first_save_or_overwrite_a_later_revision() {
    let root = Scratch::new();
    let dir = &root.0.join("settings");
    let mut creator = draft(dir);
    let mut adopter = draft(dir);
    assert!(!dir.exists());
    fs::create_dir(dir).unwrap();
    let guard = writer(dir).unwrap();
    let blocked = load_in(dir);
    assert!(blocked.is_err());
    let mut fallback = blocked.unwrap_or_default();
    drop(guard);

    save_in(dir, &creator).unwrap();
    let profile = creator.native.encode().unwrap();
    committed(dir, &profile, None);
    let first = disk(dir);
    fallback.native = creator.native.clone();
    fallback.enabled = creator.enabled;
    fallback.advanced_enabled = creator.advanced_enabled;
    fallback.profiles = creator.profiles.clone();
    save_in(dir, &fallback).unwrap();
    assert!(fallback.baseline.borrow().is_none());
    fallback.enabled = false;
    assert_eq!(save_in(dir, &fallback).unwrap_err(), STALE);
    assert_eq!(disk(dir), first);

    // Deny replacement while the identical editor adopts the existing pair.
    let hold = |name: &str| OpenOptions::new().read(true).share_mode(1).open(dir.join(name)).unwrap();
    let held = (hold(PROFILE), hold(FLAGS));
    save_in(dir, &adopter).unwrap();
    drop(held);
    assert_eq!(disk(dir), first);
    let mut stale = adopter.clone();
    adopter.advanced_enabled = true;
    save_in(dir, &adopter).unwrap();
    assert!(load_in(dir).unwrap().advanced_enabled);
    let newer = disk(dir);
    for editor in [&mut fallback, &mut creator, &mut stale] {
        editor.native.name = "Late".into();
        assert_eq!(save_in(dir, editor).unwrap_err(), STALE);
        assert_eq!(disk(dir), newer);
    }
}

#[test]
fn first_save_commits_profile_and_switches_before_accepting_further_edits() {
    for prior in [None, Some(PRIOR)] {
        let root = Scratch::new();
        let dir = &root.0;
        if let Some(bytes) = prior { fs::write(dir.join(FLAGS), bytes).unwrap(); }
        let mut s = draft(dir);
        let fresh = s.native.encode().unwrap();
        save_in(dir, &s).unwrap();
        committed(dir, &fresh, prior.map(|_| 17));
        assert_eq!(disk(dir).len(), 2);
        s.enabled = false;
        s.advanced_enabled = true;
        save_in(dir, &s).unwrap();
        let again = load_in(dir).unwrap();
        assert!(!again.enabled && again.advanced_enabled);
        assert_eq!(again.profiles, s.profiles);
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), fresh);
        assert_eq!(disk(dir).len(), 2);
    }
}

#[test]
fn identical_first_save_adopts_only_an_observed_empty_store() {
    for existing_dir in [false, true] {
        let root = Scratch::new();
        let dir = &root.0.join("settings");
        if existing_dir {
            fs::create_dir(dir).unwrap();
        }
        let mut local = draft(dir);
        let mut winner = draft(dir);
        let mut divergent = local.clone();
        divergent.advanced_enabled = true;
        let mut fallback = Settings::default();
        fallback.native = local.native.clone();
        fallback.enabled = local.enabled;
        fallback.profiles = local.profiles.clone();
        save_in(dir, &winner).unwrap();
        let first = disk(dir);
        assert_eq!(save_in(dir, &divergent).unwrap_err(), STALE);
        save_in(dir, &fallback).unwrap();
        fallback.enabled = false;
        assert_eq!(save_in(dir, &fallback).unwrap_err(), STALE);
        save_in(dir, &local).unwrap();
        assert_eq!(disk(dir), first);

        local.enabled = false;
        save_in(dir, &local).unwrap();
        assert!(!load_in(dir).unwrap().enabled);
        let second = disk(dir);
        winner.native.name = "Diverged".into();
        assert_eq!(save_in(dir, &winner).unwrap_err(), STALE);
        assert_eq!(disk(dir), second);
    }
}
