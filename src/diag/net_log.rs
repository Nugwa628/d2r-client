use std::path::Path;

use super::{DEFAULT_MAX_BYTES, RotatingLog};

pub use super::RotatingLog as NetRotatingLog;

static NET_LOG: RotatingLog = RotatingLog::new("diag-net-log", "net-log", DEFAULT_MAX_BYTES);

pub fn is_enabled() -> bool {
    NET_LOG.is_enabled()
}

pub fn set_enabled(enabled: bool) {
    NET_LOG.set_enabled(enabled);
}

pub fn set_enabled_in(enabled: bool, dir: &Path) {
    NET_LOG.set_enabled_in(enabled, dir);
}

pub fn set_header(header: String) {
    NET_LOG.set_header(header);
}

pub fn write_line(line: String) {
    NET_LOG.write_line(line);
}

pub fn dropped_count() -> u64 {
    NET_LOG.dropped_count()
}

pub fn flush() {
    NET_LOG.flush();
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
            "d2r-diag-net-{}-{}-{id}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn net_log_writes_redacted_lines_and_rotates_to_prev() {
        let dir = temp_dir("rotate");
        let log = RotatingLog::new("diag-net-test", "net-log", 160);
        log.set_header("NetSession: gw=realm.example.com:6112".to_owned());
        log.set_enabled_in(true, &dir);

        for i in 0..6 {
            log.write_line(format!(
                "pkt={i} peer=198.51.100.44:4000 join_ticket=deadbeef{i} local=127.0.0.1:6112"
            ));
        }
        log.set_enabled(false);

        let active = fs::read_to_string(dir.join("net-log.txt")).unwrap();
        let prev = fs::read_to_string(dir.join("net-log.prev.txt")).unwrap();

        assert!(active.starts_with("NetSession: gw=realm.example.com:6112\n"), "{active}");
        assert!(prev.starts_with("NetSession: gw=realm.example.com:6112\n"), "{prev}");
        assert!(!active.contains("198.51.100.44"), "{active}");
        assert!(!active.contains("deadbeef"), "{active}");
        assert!(active.contains("local=loopback:6112"), "{active}");
        assert!(active.contains("v4:peer#"), "{active}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn net_log_off_path_is_inert() {
        let log = RotatingLog::new("diag-net-test-off", "net-log", DEFAULT_MAX_BYTES);
        assert!(!log.is_enabled());
        assert!(!log.has_spawned_worker());
        log.write_line("ignored".to_owned());
        assert!(!log.has_spawned_worker());
    }
}
