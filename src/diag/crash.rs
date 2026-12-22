use std::backtrace::Backtrace;
use std::cell::UnsafeCell;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::SystemTime;

use super::{breadcrumbs, redact};

const SIGNAL_PATH_CAPACITY: usize = 512;
const MAX_CRASH_FILES: usize = 10;
const MAX_COLLISION_SUFFIX: u32 = 99;

struct SignalPathSlot {
    state: AtomicU8,
    len: AtomicUsize,
    buf: UnsafeCell<[u8; SIGNAL_PATH_CAPACITY]>,
}

// SAFETY: `buf` is written once while `state == 1` and only read after `state` transitions to `2` with Release/Acquire.
unsafe impl Sync for SignalPathSlot {}

impl SignalPathSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            len: AtomicUsize::new(0),
            buf: UnsafeCell::new([0u8; SIGNAL_PATH_CAPACITY]),
        }
    }

    fn try_store_nul_terminated(&self, path: &Path) {
        let bytes = path.as_os_str().as_encoded_bytes();
        let total = bytes.len() + 1;
        if total > SIGNAL_PATH_CAPACITY || bytes.contains(&0) {
            return;
        }
        if self
            .state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // SAFETY: sole writer holds state == 1 and readers only read when state == 2.
        unsafe {
            let dst = &mut *self.buf.get();
            dst[..bytes.len()].copy_from_slice(bytes);
            dst[bytes.len()] = 0;
        }
        self.len.store(total, Ordering::Relaxed);
        self.state.store(2, Ordering::Release);
    }

    fn get(&self) -> Option<&'static [u8]> {
        if self.state.load(Ordering::Acquire) != 2 {
            return None;
        }
        let n = self.len.load(Ordering::Relaxed);
        // SAFETY: `buf[..n]` is immutable once `state == 2` is observed with Acquire.
        Some(unsafe { &(&*self.buf.get())[..n] })
    }
}

static SETTINGS_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static SIGNAL_CRASH_PATH: SignalPathSlot = SignalPathSlot::new();
static IN_CRASH_REPORT: AtomicBool = AtomicBool::new(false);

fn settings_dir_lock() -> &'static Mutex<Option<PathBuf>> {
    SETTINGS_DIR.get_or_init(|| Mutex::new(None))
}

pub fn set_settings_dir(dir: PathBuf) {
    let _ = breadcrumbs::uptime_ms();
    redact::init_salt();
    let logs_dir = dir.join("logs");
    let _ = fs::create_dir_all(&logs_dir);
    let signal_path = logs_dir.join("crash-signal.log");
    SIGNAL_CRASH_PATH.try_store_nul_terminated(&signal_path);
    let redacted = redact::redact_path(&dir);
    breadcrumbs::update_context(|ctx| {
        ctx.settings_dir = redacted;
    });
    let mut guard = settings_dir_lock().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(dir);
}

pub fn settings_dir() -> Option<PathBuf> {
    settings_dir_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn try_settings_dir() -> Option<PathBuf> {
    let lock = SETTINGS_DIR.get()?;
    match lock.try_lock() {
        Ok(guard) => guard.clone(),
        Err(TryLockError::Poisoned(p)) => p.into_inner().clone(),
        Err(TryLockError::WouldBlock) => None,
    }
}

pub fn signal_crash_path_bytes() -> Option<&'static [u8]> {
    SIGNAL_CRASH_PATH.get()
}

struct ReentrancyGuard;

impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        IN_CRASH_REPORT.store(false, Ordering::Release);
    }
}

fn sanitize_kind(kind: Option<&str>) -> Option<String> {
    let raw = kind?.trim();
    if raw.is_empty() {
        return None;
    }
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn open_unique_crash_file(logs_dir: &Path, base: &str) -> Option<(PathBuf, fs::File)> {
    let first = logs_dir.join(format!("{base}.log"));
    match OpenOptions::new().write(true).create_new(true).open(&first) {
        Ok(file) => return Some((first, file)),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    for suffix in 2..=MAX_COLLISION_SUFFIX {
        let candidate = logs_dir.join(format!("{base}-{suffix}.log"));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Some((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn prune_crash_logs(logs_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("crash-") || !name.ends_with(".log") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((mtime, name.to_owned(), path));
    }
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in files.into_iter().skip(keep) {
        let _ = fs::remove_file(old_path);
    }
}

pub fn write_crash_report(
    kind: Option<&str>,
    headline: &str,
    extra: Option<&str>,
    capture_backtrace: bool,
) -> Option<PathBuf> {
    let dir = try_settings_dir()?;
    write_crash_report_in(&dir.join("logs"), kind, headline, extra, capture_backtrace)
}

pub fn write_crash_report_in(
    logs_dir: &Path,
    kind: Option<&str>,
    headline: &str,
    extra: Option<&str>,
    capture_backtrace: bool,
) -> Option<PathBuf> {
    if IN_CRASH_REPORT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }
    let _guard = ReentrancyGuard;
    write_crash_report_body(logs_dir, kind, headline, extra, capture_backtrace, None)
}

fn write_crash_report_body(
    logs_dir: &Path,
    kind: Option<&str>,
    headline: &str,
    extra: Option<&str>,
    capture_backtrace: bool,
    stamp_override: Option<&str>,
) -> Option<PathBuf> {
    fs::create_dir_all(logs_dir).ok()?;
    let now = breadcrumbs::utc_now();
    let stamp = stamp_override
        .map(str::to_owned)
        .unwrap_or_else(|| breadcrumbs::format_utc_compact(now));
    let clean_kind = sanitize_kind(kind);
    let base = match &clean_kind {
        Some(k) => format!("crash-{stamp}-{k}"),
        None => format!("crash-{stamp}"),
    };
    let (path, mut file) = open_unique_crash_file(logs_dir, &base)?;

    let mut report = String::with_capacity(4096);
    let _ = writeln!(report, "=== d2r-client crash report ===");
    let _ = writeln!(report, "utc: {}", breadcrumbs::format_utc_iso(now));
    let _ = writeln!(report, "uptime_ms: {}", breadcrumbs::try_uptime_ms());
    let _ = writeln!(report, "pid: {}", std::process::id());
    let _ = writeln!(report, "kind: {}", clean_kind.as_deref().unwrap_or("panic"));
    let _ = writeln!(report, "headline: {}", redact::redact_text(headline));
    breadcrumbs::try_dump_state(&mut report);
    if let Some(extra_text) = extra {
        report.push_str("--- extra ---\n");
        report.push_str(&redact::redact_text(extra_text));
        if !extra_text.ends_with('\n') {
            report.push('\n');
        }
    }
    if capture_backtrace {
        report.push_str("--- backtrace ---\n");
        let bt = Backtrace::force_capture().to_string();
        report.push_str(&redact::redact_text(&bt));
        if !bt.ends_with('\n') {
            report.push('\n');
        }
    }

    let _ = file.write_all(report.as_bytes());
    let _ = file.flush();
    drop(file);
    prune_crash_logs(logs_dir, MAX_CRASH_FILES);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_MUTEX: Mutex<()> = Mutex::new(());
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "d2r-diag-crash-{}-{}-{id}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_redacted_crash_report_with_kind_and_backtrace() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let dir = make_temp_dir("basic");
        let path = write_crash_report_in(
            &dir,
            Some("hang"),
            "panic password=secret_pw peer=203.0.113.8:6112",
            Some("extra email=alice@example.com cookie=RAWDATA"),
            true,
        )
        .expect("crash file created");

        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("crash-") && name.ends_with("-hang.log"), "{name}");

        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("=== d2r-client crash report ==="));
        assert!(body.contains("kind: hang"));
        assert!(body.contains("--- backtrace ---"));
        assert!(!body.contains("secret_pw"), "{body}");
        assert!(!body.contains("203.0.113.8"), "{body}");
        assert!(!body.contains("alice@example.com"), "{body}");
        assert!(!body.contains("RAWDATA"), "{body}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collision_suffixes_increment_without_overwriting() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let dir = make_temp_dir("collision");
        let p1 = write_crash_report_body(&dir, None, "first", None, false, Some("20260101-120000"))
            .unwrap();
        let p2 = write_crash_report_body(&dir, None, "second", None, false, Some("20260101-120000"))
            .unwrap();
        let p3 = write_crash_report_body(&dir, None, "third", None, false, Some("20260101-120000"))
            .unwrap();

        assert_eq!(p1.file_name().unwrap(), "crash-20260101-120000.log");
        assert_eq!(p2.file_name().unwrap(), "crash-20260101-120000-2.log");
        assert_eq!(p3.file_name().unwrap(), "crash-20260101-120000-3.log");
        assert!(fs::read_to_string(&p1).unwrap().contains("headline: first"));
        assert!(fs::read_to_string(&p2).unwrap().contains("headline: second"));
        assert!(fs::read_to_string(&p3).unwrap().contains("headline: third"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prunes_to_ten_newest_regular_crash_files_and_ignores_others_and_symlinks() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let dir = make_temp_dir("prune");
        let unrelated = dir.join("notes.log");
        fs::write(&unrelated, "keep me").unwrap();

        #[cfg(unix)]
        let symlink_path = {
            let link = dir.join("crash-00000000-000000-link.log");
            std::os::unix::fs::symlink(&unrelated, &link).unwrap();
            link
        };

        for i in 1..=14u32 {
            let stamp = format!("20260101-0000{:02}", i);
            write_crash_report_body(&dir, None, &format!("run {i}"), None, false, Some(&stamp))
                .unwrap();
        }

        let mut remaining: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                (name.starts_with("crash-")
                    && name.ends_with(".log")
                    && fs::symlink_metadata(e.path()).ok()?.file_type().is_file())
                .then_some(name)
            })
            .collect();
        remaining.sort();
        assert_eq!(remaining.len(), MAX_CRASH_FILES, "{remaining:?}");
        assert!(unrelated.exists());
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&symlink_path).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reentrancy_guard_blocks_recursive_entry() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let dir = make_temp_dir("reentrant");
        IN_CRASH_REPORT.store(true, Ordering::Release);
        let res = write_crash_report_in(&dir, None, "nested", None, false);
        IN_CRASH_REPORT.store(false, Ordering::Release);
        assert!(res.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn signal_path_slot_stores_nul_terminated_bytes_lock_free() {
        let slot = SignalPathSlot::new();
        assert!(slot.get().is_none());
        let p = PathBuf::from("/tmp/example/logs/crash-signal.log");
        slot.try_store_nul_terminated(&p);
        let bytes = slot.get().expect("signal path stored");
        assert_eq!(bytes.last(), Some(&0u8));
        assert_eq!(&bytes[..bytes.len() - 1], b"/tmp/example/logs/crash-signal.log");
    }

    #[test]
    fn try_settings_dir_and_write_crash_report_do_not_block_when_locked() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let _held = settings_dir_lock().lock().unwrap_or_else(|e| e.into_inner());
        assert!(try_settings_dir().is_none());
        assert!(write_crash_report(Some("seh"), "locked", None, false).is_none());
    }
}
