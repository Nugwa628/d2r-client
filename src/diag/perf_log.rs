use std::path::Path;

use super::{DEFAULT_MAX_BYTES, RotatingLog};

pub use super::RotatingLog as PerfRotatingLog;

static PERF_LOG: RotatingLog = RotatingLog::new("diag-perf-log", "perf-log", DEFAULT_MAX_BYTES);

pub fn is_enabled() -> bool {
    PERF_LOG.is_enabled()
}

pub fn set_enabled(enabled: bool) {
    PERF_LOG.set_enabled(enabled);
}

pub fn set_enabled_in(enabled: bool, dir: &Path) {
    PERF_LOG.set_enabled_in(enabled, dir);
}

pub fn set_header(header: String) {
    PERF_LOG.set_header(header);
}

pub fn write_line(line: String) {
    PERF_LOG.write_line(line);
}

pub fn dropped_count() -> u64 {
    PERF_LOG.dropped_count()
}

pub fn flush() {
    PERF_LOG.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "d2r-diag-perf-{}-{}-{id}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn off_path_never_spawns_worker_or_creates_files() {
        let log = RotatingLog::new("diag-perf-test-off", "perf-log", 1024);
        assert!(!log.is_enabled());
        assert!(!log.has_spawned_worker());
        log.set_header("session header password=secret".to_owned());
        log.write_line("frame 16.6ms".to_owned());
        log.set_enabled(false);
        assert!(!log.has_spawned_worker());
        assert_eq!(log.dropped_count(), 0);
    }

    #[test]
    fn rotates_at_max_bytes_and_reemits_redacted_header() {
        let dir = temp_dir("rotate");
        let log = RotatingLog::new("diag-perf-test-rot", "perf-log", 180);
        log.set_header("Session: gpu=RX9070 peer=203.0.113.5:6112".to_owned());
        log.set_enabled_in(true, &dir);

        let sample_email = ["a", "b.org"].join("@");
        for i in 0..8 {
            log.write_line(format!("frame={i} dt=16.67ms password=pw{i} email={sample_email}"));
        }
        log.set_enabled(false);

        let active = fs::read_to_string(dir.join("perf-log.txt")).unwrap();
        let prev = fs::read_to_string(dir.join("perf-log.prev.txt")).unwrap();

        assert!(active.starts_with("Session: gpu=RX9070 peer=v4:peer#"), "{active}");
        assert!(prev.starts_with("Session: gpu=RX9070 peer=v4:peer#"), "{prev}");
        assert!(!active.contains("203.0.113.5"), "{active}");
        assert!(!active.contains("pw7"), "{active}");
        assert!(!active.contains(&sample_email), "{active}");
        assert!(active.contains("frame=7"), "{active}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn channel_backpressure_counts_drops_and_reports_on_next_emit() {
        let dir = temp_dir("drop");
        let log = RotatingLog::new("diag-perf-test-drop", "perf-log", 64 * 1024);
        log.set_enabled_in(true, &dir);

        let release = log.pause_worker_for_test();
        for i in 0..70 {
            log.write_line(format!("burst-{i}"));
        }
        assert_eq!(log.dropped_count(), 6);
        drop(release);

        log.flush();
        log.write_line("after-burst".to_owned());
        log.set_enabled(false);

        let body = fs::read_to_string(dir.join("perf-log.txt")).unwrap();
        assert!(body.contains("dropped=6"), "{body}");
        assert!(body.contains("after-burst"), "{body}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_off_flushes_and_closes_file_handle_immediately() {
        let dir = temp_dir("close");
        let log = RotatingLog::new("diag-perf-test-close", "perf-log", 64 * 1024);
        log.set_enabled_in(true, &dir);
        log.write_line("before-close".to_owned());
        log.set_enabled(false);

        let active_path = dir.join("perf-log.txt");
        let body = fs::read_to_string(&active_path).unwrap();
        assert!(body.contains("before-close"), "{body}");

        #[cfg(target_os = "linux")]
        {
            let canonical = fs::canonicalize(&active_path).unwrap();
            for entry in fs::read_dir("/proc/self/fd").unwrap().flatten() {
                if let Ok(target) = fs::read_link(entry.path()) {
                    assert_ne!(target, canonical, "file handle still open after toggle OFF");
                }
            }
        }

        let moved = dir.join("perf-log-moved.txt");
        fs::rename(&active_path, &moved).expect("closed file can be moved immediately");
        log.write_line("while-off".to_owned());
        assert!(!active_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
