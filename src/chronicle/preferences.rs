//! Client-wide reward switches. Discovery progress belongs to the server.
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use crate::unix_fs_compat::{MetadataExt, OpenOptionsExt};

use serde_json::{Map, Value};

const NAME: &str = "chronicle-preferences.json";
const KEYS: [&str; 3] = ["Uniques Reward", "Sets Reward", "Runewords Reward"];
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const REPARSE_POINT: u32 = 0x400;

#[cfg(not(test))]
fn directory() -> io::Result<PathBuf> {
    let dir = d2r_ui::options::store::file::settings_dir()
        .ok_or_else(|| io::Error::other("No client settings directory"))?;
    std::path::absolute(dir)
}

// Test processes never resolve the user's settings directory. The opt-in
// fixture runs both sessions on one thread and owns a fresh scratch folder.
#[cfg(test)]
thread_local! {
    static SCRATCH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn directory() -> io::Result<PathBuf> {
    SCRATCH.with_borrow(Clone::clone).ok_or_else(|| io::Error::other("No synthetic settings"))
}

#[cfg(test)]
pub(super) fn synthetic_active() -> bool {
    SCRATCH.with_borrow(Option::is_some)
}

#[cfg(test)]
pub(crate) fn with_synthetic_preferences(dir: PathBuf, run: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SCRATCH.set(None);
        }
    }
    assert!(dir.is_absolute() && !dir.try_exists().unwrap());
    assert!(SCRATCH.with_borrow(Option::is_none));
    fs::create_dir(&dir).unwrap();
    SCRATCH.set(Some(dir));
    let _reset = Reset;
    run();
}

pub(super) fn read() -> [bool; 3] {
    directory().and_then(|dir| read_in(&dir)).unwrap_or_default()
}

pub(super) fn update(index: usize, enabled: bool) -> io::Result<[bool; 3]> {
    update_in(&directory()?, index, enabled)
}

// Serialize the entire read/modify/rename across clients. Lock a stable
// sibling because the settings file itself is atomically replaced.
#[cfg(windows)]
pub(crate) fn writer(dir: &Path) -> io::Result<File> {
    let path = dir.join("chronicle-preferences.lock");
    for attempt in 0..=10 {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(&path)
        {
            Err(error) if error.raw_os_error() == Some(32) && attempt < 10 => {
                // ERROR_SHARING_VIOLATION. Bound contention on the play thread.
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(error) => return Err(error),
            Ok(file) => {
                let meta = file.metadata()?;
                if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
                    return Err(io::Error::other("Unsafe Chronicle preferences lock"));
                }
                return Ok(file);
            }
        }
    }
    unreachable!()
}

// Unix: the same stable sibling, opened relative to the pinned directory fd (never following symlinks or blocking on
// FIFOs) and held by an advisory exclusive lock for the life of the returned file.
#[cfg(unix)]
fn writer_at(dir_fd: &File) -> io::Result<File> {
    for attempt in 0..=10 {
        let file = crate::unix_fs_compat::openat_file(
            dir_fd,
            "chronicle-preferences.lock",
            libc::O_RDWR | libc::O_CREAT,
            0o600,
        )?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::other("Unsafe Chronicle preferences lock"));
        }
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if attempt < 10 => {
                // Another client holds the lock. Bound contention on the play thread.
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(ErrorKind::WouldBlock, "Chronicle preferences are being written by another client"));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    unreachable!()
}

#[cfg(unix)]
pub(crate) fn writer(dir: &Path) -> io::Result<File> {
    let guards = pin(dir, true)?;
    writer_at(guards.last().unwrap())
}

pub(crate) fn update_in(dir: &Path, index: usize, enabled: bool) -> io::Result<[bool; 3]> {
    let guards = pin(dir, true)?;
    #[cfg(unix)]
    let dir_fd = guards.last().unwrap();
    #[cfg(windows)]
    let _writer = writer(dir)?;
    #[cfg(unix)]
    let _writer = writer_at(dir_fd)?;
    #[cfg(windows)]
    let mut fields = load(&dir.join(NAME))?;
    #[cfg(unix)]
    let mut fields = load_at(dir_fd)?;
    fields.insert(KEYS[index].into(), Value::Bool(enabled));
    #[cfg(windows)]
    {
        discard_stale_staging(dir)?;
        save(dir, &dir.join(NAME), &fields)?;
    }
    #[cfg(unix)]
    {
        discard_stale_staging_at(dir_fd)?;
        save_at(dir_fd, &fields)?;
    }
    let _ = guards;
    Ok(switches(&fields))
}

#[cfg(unix)]
fn staging_name() -> String {
    format!("{NAME}.{}.tmp", std::process::id())
}

#[cfg(unix)]
fn discard_stale_staging_at(dir_fd: &File) -> io::Result<()> {
    match crate::unix_fs_compat::unlinkat_file(dir_fd, &staging_name()) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(any(windows, test))]
fn staging(dir: &Path) -> PathBuf {
    dir.join(format!("{NAME}.{}.tmp", std::process::id()))
}

// Only call this while holding the writer lock. No other writer can own our
// staging name then, so an existing file is left by a process that crashed or
// lost power before its rename under a now reused process ID. Remove the entry
// itself (never a link target); exclusive creation still refuses anything else.
#[cfg(windows)]
fn discard_stale_staging(dir: &Path) -> io::Result<()> {
    match fs::remove_file(staging(dir)) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Walk from the root, holding each component against replacement until the
// operation completes. Never create a missing directory on a read.
#[cfg(unix)]
fn pin(dir: &Path, create: bool) -> io::Result<Vec<File>> {
    crate::unix_fs_compat::pin_dir_unix(dir, create, "Unsafe Chronicle preferences directory")
}

#[cfg(windows)]
fn pin(dir: &Path, create: bool) -> io::Result<Vec<File>> {
    let mut guards = Vec::new();
    for path in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let open = || {
            OpenOptions::new()
                .access_mode(0x80) // FILE_READ_ATTRIBUTES
                .share_mode(1 | 2) // read and write, deny delete
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(path)
        };
        let handle = match open() {
            Err(e) if create && e.kind() == ErrorKind::NotFound => {
                match fs::create_dir(path) {
                    Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                    _ => open()?,
                }
            }
            result => result?,
        };
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(io::Error::other("Unsafe Chronicle preferences directory"));
        }
        guards.push(handle);
    }
    Ok(guards)
}

#[cfg(unix)]
fn load_at(dir_fd: &File) -> io::Result<Map<String, Value>> {
    let file = match crate::unix_fs_compat::openat_file(dir_fd, NAME, libc::O_RDONLY, 0) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other("Unsafe Chronicle preferences file"));
    }
    match serde_json::from_reader(io::BufReader::new(file)) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err(io::Error::new(ErrorKind::InvalidData, "Expected a preferences object")),
        Err(e) => Err(io::Error::new(ErrorKind::InvalidData, e)),
    }
}

#[cfg(any(windows, test))]
fn load(path: &Path) -> io::Result<Map<String, Value>> {
    let file = match OpenOptions::new().read(true).custom_flags(OPEN_REPARSE_POINT).open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other("Unsafe Chronicle preferences file"));
    }
    // Fail closed on damaged documents so an update cannot discard unknown keys.
    match serde_json::from_reader(io::BufReader::new(file)) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err(io::Error::new(ErrorKind::InvalidData, "Expected a preferences object")),
        Err(e) => Err(io::Error::new(ErrorKind::InvalidData, e)),
    }
}

pub(crate) fn read_in(dir: &Path) -> io::Result<[bool; 3]> {
    let guards = pin(dir, false)?;
    #[cfg(windows)]
    let fields = load(&dir.join(NAME))?;
    #[cfg(unix)]
    let fields = load_at(guards.last().unwrap())?;
    let _ = guards;
    Ok(switches(&fields))
}

fn switches(fields: &Map<String, Value>) -> [bool; 3] {
    KEYS.map(|key| fields.get(key).and_then(Value::as_bool).unwrap_or(false))
}

#[cfg(test)]
fn write_in(dir: &Path, enabled: [bool; 3]) -> io::Result<()> {
    let guards = pin(dir, true)?;
    #[cfg(windows)]
    let mut fields = load(&dir.join(NAME))?;
    #[cfg(unix)]
    let mut fields = load_at(guards.last().unwrap())?;
    for (key, value) in KEYS.into_iter().zip(enabled) {
        fields.insert(key.into(), Value::Bool(value));
    }

    #[cfg(windows)]
    let res = save(dir, &dir.join(NAME), &fields);
    #[cfg(unix)]
    let res = save_at(guards.last().unwrap(), &fields);
    let _ = guards;
    res
}

#[cfg(unix)]
fn save_at(dir_fd: &File, fields: &Map<String, Value>) -> io::Result<()> {
    let tmp = staging_name();
    let mut file = crate::unix_fs_compat::openat_file(
        dir_fd,
        &tmp,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )?;
    let result = (|| {
        file.write_all(&serde_json::to_vec_pretty(fields)?)?;
        file.sync_all()?;
        drop(file);
        crate::unix_fs_compat::renameat_file(dir_fd, &tmp, NAME)?;
        dir_fd.sync_all()
    })();
    if result.is_err() {
        let _ = crate::unix_fs_compat::unlinkat_file(dir_fd, &tmp);
    }
    result
}

#[cfg(windows)]
fn save(dir: &Path, path: &Path, fields: &Map<String, Value>) -> io::Result<()> {
    // Exclusive creation avoids following or truncating an existing staging file.
    let tmp = staging(dir);
    let mut file = File::create_new(&tmp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec_pretty(fields)?)?;
        file.sync_all()?;
        drop(file);
        move_through(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

// Unix: rename(2) replaces the destination atomically; syncing the parent directory then makes the swap durable,
// so power loss cannot revert it (the counterpart of MOVEFILE_WRITE_THROUGH).
#[cfg(all(unix, test))]
fn move_through(source: &Path, path: &Path) -> io::Result<()> {
    fs::rename(source, path)?;
    let parent = path.parent().ok_or_else(|| io::Error::other("Chronicle preferences path has no folder"))?;
    File::open(parent)?.sync_all()
}

#[cfg(windows)]
fn move_through(source: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }
    let from = wide(source);
    let to = wide(path);
    // MOVEFILE_REPLACE_EXISTING (1) | MOVEFILE_WRITE_THROUGH (8) flushes the
    // atomic directory swap before returning so power loss cannot revert it.
    // SAFETY: both NUL-terminated buffers stay live across the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 1 | 8) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Another client holds the writer lock: Windows reports a sharing violation (32), Unix a lock that would block.
    fn is_busy(error: &io::Error) -> bool {
        if cfg!(windows) { error.raw_os_error() == Some(32) } else { error.kind() == ErrorKind::WouldBlock }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "chronicle-prefs-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lost_preferences_do_not_override_confirmed_rewards_or_restore_after_reset() {
        use crate::chronicle::{Cache, ChronicleView, Kind, Progress};
        use d2_gs::stash::{BACKLIGHT, FOOTPRINTS, PORTAL};

        let root = Scratch::new();
        let dir = root.0.join("settings");
        with_synthetic_preferences(dir.clone(), || {
            for (kind, bit) in [
                (Kind::Unique, BACKLIGHT),
                (Kind::Set, FOOTPRINTS),
                (Kind::Runeword, PORTAL),
            ] {
                let fresh = || Cache {
                    local: Some(5),
                    unlocked: Some([true; 3]),
                    ..Default::default()
                };
                let mut cache = fresh();
                let mut view = ChronicleView {
                    generation: 1,
                    pending: false,
                    progress: Progress::default(),
                };
                let mut one = [false; 3];
                one[kind.index()] = true;
                let enable = cache.plan(&view, Some((1, kind, true))).unwrap();
                cache.sent(enable);
                cache.rewards(5, bit);
                assert_eq!(cache.enabled(), [false; 3]);
                assert_eq!(read(), [false; 3]);
                cache.finish(true);
                assert_eq!(cache.enabled(), one);
                assert_eq!(read(), one);

                // Lose only the synthetic file while the server mask is live.
                fs::remove_file(dir.join(NAME)).unwrap();
                assert_eq!(read(), [false; 3]);
                assert_eq!(cache.enabled(), one);
                view.progress.enabled = cache.enabled();
                let disable = cache.plan(&view, Some((1, kind, false))).unwrap();
                cache.sent(disable);
                cache.finish(false);
                assert_eq!(cache.enabled(), one);
                assert!(!dir.join(NAME).exists());

                let mut next = fresh();
                view.progress.enabled = next.enabled();
                assert_eq!(view.progress.enabled, [false; 3]);
                assert!(next.plan(&view, None).is_none());
                next.rewards(5, bit);
                assert_eq!(next.enabled(), one);
                next.rewards(5, 0);
                assert_eq!(next.enabled(), [false; 3]);
                assert!(!dir.join(NAME).exists());
            }
        });
    }

    #[test]
    fn paired_refusal_preserves_confirmed_preference_but_not_a_live_mask_on_reopen() {
        use crate::chronicle::{Cache, ChronicleView, Kind, Progress};
        use d2_gs::stash::PORTAL;

        let root = Scratch::new();
        let dir = root.0.join("settings");
        with_synthetic_preferences(dir.clone(), || {
            let path = dir.join(NAME);
            let fresh = || Cache {
                local: Some(31),
                unlocked: Some([true; 3]),
                ..Default::default()
            };
            let off = ChronicleView {
                generation: 1,
                pending: false,
                progress: Progress::default(),
            };
            let portal = [false, false, true];
            // Two independent sessions read the same initial client settings.
            let (mut a, mut b) = (fresh(), fresh());
            assert!(a.plan(&off, None).is_none());
            assert!(b.plan(&off, None).is_none());
            let unique = a.plan(&off, Some((1, Kind::Unique, true))).unwrap();
            let word = b.plan(&off, Some((1, Kind::Runeword, true))).unwrap();
            a.sent(unique);
            b.sent(word);
            b.rewards(31, PORTAL);
            assert_eq!(b.enabled(), [false; 3]);
            assert!(!path.try_exists().unwrap());
            b.finish(true);
            assert_eq!(b.enabled(), portal);
            assert_eq!(read_in(&dir).unwrap(), portal);
            let saved = fs::read(&path).unwrap();
            // The late refusal must not write A's stale settings over B's edit.
            a.finish(false);
            assert_eq!(a.enabled(), [false; 3]);
            assert_eq!(fs::read(&path).unwrap(), saved);
            drop((a, b));

            // Recreate both caches. Read preferences through plan, never seed masks.
            let (mut a, mut b) = (fresh(), fresh());
            for cache in [&mut a, &mut b] {
                assert_eq!(cache.enabled(), [false; 3]);
                let restore = cache.plan(&off, None).unwrap();
                assert_eq!(cache.desired, Some(portal));
                assert_eq!(restore.kind, Kind::Runeword);
                assert!(restore.enabled && !restore.user);
                cache.sent(restore);
            }
            a.finish(false);
            assert!(a.plan(&off, None).is_none());
            b.finish(true);
            assert_eq!(b.enabled(), [false; 3]);
            b.rewards(31, PORTAL);
            assert_eq!(b.enabled(), portal);
            assert_eq!(a.enabled(), [false; 3]);
            assert_eq!(fs::read(&path).unwrap(), saved);

            // Refusal suppresses retries for this session only.
            let mut next = fresh();
            assert_eq!(next.enabled(), [false; 3]);
            assert_eq!(next.plan(&off, None).unwrap().kind, Kind::Runeword);
        });
    }

    #[test]
    fn synthetic_settings_are_scoped_and_reloaded_from_disk() {
        let root = Scratch::new();
        let dir = root.0.join("settings");
        assert!(!synthetic_active());
        with_synthetic_preferences(dir.clone(), || {
            assert_eq!(read(), [false; 3]);
            update(0, true).unwrap();
            assert_eq!(read(), [true, false, false]);
            write_in(&dir, [false, true, true]).unwrap();
            assert_eq!(read(), [false, true, true]);
        });
        assert!(!synthetic_active());
        assert_eq!(read(), [false; 3]);
    }

    #[test]
    fn concurrent_clients_merge_only_the_confirmed_switch() {
        let root = Scratch::new();
        let dir = &root.0;
        let path = dir.join(NAME);
        fs::write(&path, br#"{"other":17}"#).unwrap();
        let first = writer(dir).unwrap();
        assert!(is_busy(&update_in(dir, 1, true).unwrap_err()));
        assert_eq!(load(&path).unwrap().len(), 1);
        drop(first);
        assert_eq!(update_in(dir, 0, true).unwrap(), [true, false, false]);
        assert_eq!(update_in(dir, 1, true).unwrap(), [true, true, false]);
        assert_eq!(update_in(dir, 0, false).unwrap(), [false, true, false]);
        assert_eq!(read_in(dir).unwrap(), [false, true, false]);
        assert_eq!(load(&path).unwrap()["other"], 17);
    }

    #[test]
    fn defaults_order_and_unknown_fields() {
        let root = Scratch::new();
        let dir = root.0.join("settings");
        assert_eq!(read_in(&dir).unwrap_or_default(), [false; 3]);
        assert!(!dir.exists());
        write_in(&dir, [true, false, false]).unwrap();
        let path = dir.join(NAME);
        assert_eq!(load(&path).unwrap()["Uniques Reward"], true);
        fs::write(&path, br#"{"Sets Reward":true,"Uniques Reward":"bad","other":{"a":[1,2]}}"#).unwrap();
        assert_eq!(read_in(&dir).unwrap(), [false, true, false]);
        write_in(&dir, [false, false, true]).unwrap();
        assert_eq!(read_in(&dir).unwrap(), [false, false, true]);
        let fields = load(&path).unwrap();
        assert_eq!(fields["Runewords Reward"], true);
        assert_eq!(fields["other"], serde_json::json!({"a":[1,2]}));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn failed_updates_leave_existing_files_intact() {
        let root = Scratch::new();
        let path = root.0.join(NAME);
        for invalid in ["{", "[]", "null"] {
            fs::write(&path, invalid).unwrap();
            assert!(write_in(&root.0, [true; 3]).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
        fs::write(&path, "{}").unwrap();
        let tmp = root.0.join(format!("{NAME}.{}.tmp", std::process::id()));
        fs::write(&tmp, "occupied").unwrap();
        assert!(write_in(&root.0, [true; 3]).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{}");
        assert_eq!(fs::read_to_string(tmp).unwrap(), "occupied");
    }

    #[test]
    fn stale_staging_from_a_reused_process_id_does_not_block_confirmed_switches() {
        // A crash or power loss between staging and rename leaves the file. A
        // later client that reuses the process ID must still save confirmations.
        let root = Scratch::new();
        let dir = &root.0;
        let path = dir.join(NAME);
        fs::write(&path, br#"{"Sets Reward":true,"other":17}"#).unwrap();
        let tmp = staging(dir);
        fs::write(&tmp, "left by a lost process").unwrap();
        assert_eq!(update_in(dir, 2, true).unwrap(), [false, true, true]);
        assert!(!tmp.try_exists().unwrap());
        let fields = load(&path).unwrap();
        assert_eq!((fields["Runewords Reward"].as_bool(), fields["other"].as_u64()), (Some(true), Some(17)));
        assert_eq!(update_in(dir, 1, false).unwrap(), [false, false, true]);
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["chronicle-preferences.json", "chronicle-preferences.lock"]);

        // Never remove a directory at the staging name, and keep the settings.
        fs::create_dir(&tmp).unwrap();
        let saved = fs::read(&path).unwrap();
        assert!(update_in(dir, 0, true).is_err());
        assert!(tmp.is_dir());
        assert_eq!(fs::read(&path).unwrap(), saved);
        fs::remove_dir(&tmp).unwrap();

        // A held writer still refuses before touching another client's staging.
        fs::write(&tmp, "staged by the lock owner").unwrap();
        let held = writer(dir).unwrap();
        assert!(is_busy(&update_in(dir, 0, true).unwrap_err()));
        assert_eq!(fs::read_to_string(&tmp).unwrap(), "staged by the lock owner");
        drop(held);
        assert_eq!(update_in(dir, 0, true).unwrap(), [true, false, true]);
        assert!(!tmp.try_exists().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn rejects_junction_ancestors() {
        let root = Scratch::new();
        let target = root.0.join("target");
        let link = root.0.join("link");
        fs::create_dir(&target).unwrap();
        crate::open_game::test_junction::create(&link, &target);
        let dir = link.join("settings");
        assert!(read_in(&dir).is_err());
        assert!(write_in(&dir, [true; 3]).is_err());
        assert!(!target.join("settings").exists());
        fs::remove_dir(link).unwrap();
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let base = fs::canonicalize(std::env::temp_dir()).unwrap();
            let dir = base.join(format!("chronicle-unix-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn move_through_replaces_the_destination_and_removes_the_source() {
        let d = Dir::new("move");
        let (from, to) = (d.0.join("staged.tmp"), d.0.join(NAME));
        fs::write(&to, b"old").unwrap();
        fs::write(&from, b"new").unwrap();
        move_through(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), b"new");
        // A missing source fails and leaves the destination as it was.
        assert!(move_through(&d.0.join("gone.tmp"), &to).is_err());
        assert_eq!(fs::read(&to).unwrap(), b"new");
        // A first save into an empty folder needs no destination.
        let fresh = d.0.join("fresh");
        fs::create_dir(&fresh).unwrap();
        fs::write(fresh.join("s.tmp"), b"1").unwrap();
        move_through(&fresh.join("s.tmp"), &fresh.join(NAME)).unwrap();
        assert_eq!(fs::read(fresh.join(NAME)).unwrap(), b"1");
    }

    #[test]
    fn update_and_read_round_trip_through_the_pinned_folder_and_leave_only_the_lock() {
        let d = Dir::new("update");
        let dir = d.0.join("settings");
        assert_eq!(update_in(&dir, 1, true).unwrap(), [false, true, false]);
        assert_eq!(update_in(&dir, 2, true).unwrap(), [false, true, true]);
        assert_eq!(read_in(&dir).unwrap(), [false, true, true]);
        let mut names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["chronicle-preferences.json", "chronicle-preferences.lock"]);
    }

    #[test]
    fn the_writer_lock_is_exclusive_bounded_and_released_on_drop() {
        let d = Dir::new("writer");
        let first = writer(&d.0).unwrap();
        let started = std::time::Instant::now();
        let refused = writer(&d.0).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::WouldBlock);
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "the wait is bounded");
        // An update cannot run under another client's lock either.
        assert_eq!(update_in(&d.0, 0, true).unwrap_err().kind(), ErrorKind::WouldBlock);
        drop(first);
        drop(writer(&d.0).unwrap());
        assert_eq!(update_in(&d.0, 0, true).unwrap(), [true, false, false]);
    }

    #[test]
    fn relative_dotdot_and_symlinked_folders_are_refused() {
        let d = Dir::new("pin");
        let real = d.0.join("real");
        fs::create_dir(&real).unwrap();
        let link = d.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(update_in(Path::new("relative"), 0, true).is_err());
        assert!(read_in(&real.join("..").join("real")).is_err());
        assert!(update_in(&link, 0, true).is_err());
        assert!(read_in(&link).is_err());
        assert!(update_in(&link.join("sub"), 0, true).is_err());
        assert!(fs::read_dir(&real).unwrap().next().is_none(), "nothing is written through the link");
    }
}
