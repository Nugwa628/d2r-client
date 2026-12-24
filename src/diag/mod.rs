pub mod async_output;
pub mod breadcrumbs;
pub mod crash;
pub mod net_log;
pub mod os_crash;
pub mod perf_log;
pub mod redact;

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use breadcrumbs::{
    Breadcrumb, BreadcrumbRing, Category, Context, Level, UtcDateTime, emit_stderr,
    format_utc_compact, format_utc_iso, record, set_area, set_screen, shadow_fields,
    try_dump_state, try_uptime_ms, update_context, uptime_ms, utc_compact_now,
    utc_from_system_time, utc_iso_now, utc_now,
};
pub use crash::{
    set_settings_dir, settings_dir, signal_crash_path_bytes, try_settings_dir, write_crash_report,
    write_crash_report_in,
};
pub use redact::{redact_ip, redact_path, redact_socket_addr, redact_text};

pub const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const CHANNEL_CAPACITY: usize = 64;
const CONTROL_ACK_TIMEOUT: Duration = Duration::from_millis(500);

enum DataMsg {
    Line {
        text: String,
        dropped_before: u64,
    },
    Wake,
    #[cfg(test)]
    Pause {
        entered: SyncSender<()>,
        release: Receiver<()>,
    },
}

struct ControlState {
    desired_open: bool,
    dir: Option<PathBuf>,
    header: Option<String>,
    header_gen: u64,
    desired_gen: u64,
    applied_gen: u64,
    actual_open: bool,
    flush_req: u64,
    flush_done: u64,
}

impl ControlState {
    fn new() -> Self {
        Self {
            desired_open: false,
            dir: None,
            header: None,
            header_gen: 0,
            desired_gen: 0,
            applied_gen: 0,
            actual_open: false,
            flush_req: 0,
            flush_done: 0,
        }
    }
}

struct SharedControl {
    state: Mutex<ControlState>,
    condvar: Condvar,
    dropped_total: AtomicU64,
}

impl SharedControl {
    fn new() -> Self {
        Self {
            state: Mutex::new(ControlState::new()),
            condvar: Condvar::new(),
            dropped_total: AtomicU64::new(0),
        }
    }

    fn snapshot_open_and_header(&self) -> (bool, Option<PathBuf>, Option<String>, u64) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (st.desired_open, st.dir.clone(), st.header.clone(), st.header_gen)
    }

    fn snapshot_targets(&self) -> (u64, bool, u64) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (st.desired_gen, st.desired_open, st.flush_req)
    }

    fn complete_targets(&self, applied_gen: u64, actual_open: bool, flush_done: u64) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if applied_gen > st.applied_gen {
            st.applied_gen = applied_gen;
        }
        st.actual_open = actual_open;
        if flush_done > st.flush_done {
            st.flush_done = flush_done;
        }
        let settled = st.desired_gen == st.applied_gen && st.flush_req == st.flush_done;
        self.condvar.notify_all();
        settled
    }

    fn mark_closed(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.actual_open = false;
        st.applied_gen = st.desired_gen;
        st.flush_done = st.flush_req;
        self.condvar.notify_all();
    }
}

struct ActiveFile {
    dir: PathBuf,
    writer: BufWriter<File>,
    written_bytes: u64,
    emitted_header_gen: u64,
}

struct WriterState {
    file_stem: &'static str,
    max_bytes: u64,
    control: Arc<SharedControl>,
    target_dir: Option<PathBuf>,
    header: Option<String>,
    header_gen: u64,
    active: Option<ActiveFile>,
}

impl WriterState {
    fn new(file_stem: &'static str, max_bytes: u64, control: Arc<SharedControl>) -> Self {
        Self {
            file_stem,
            max_bytes,
            control,
            target_dir: None,
            header: None,
            header_gen: 0,
            active: None,
        }
    }

    fn is_open(&self) -> bool {
        self.active.is_some()
    }

    fn active_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.txt", self.file_stem))
    }

    fn prev_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.prev.txt", self.file_stem))
    }

    fn sync_open_and_header(&mut self) {
        let (desired_open, dir, header, header_gen) = self.control.snapshot_open_and_header();
        if header_gen != self.header_gen {
            self.header = header;
            self.header_gen = header_gen;
        }
        if desired_open {
            if let Some(dir) = dir {
                let needs_open = self.active.as_ref().is_none_or(|a| a.dir != dir);
                if needs_open {
                    let _ = self.open_dir(&dir);
                }
            }
        }
        self.emit_header_if_needed();
    }

    fn handle_data(&mut self, msg: DataMsg) {
        match msg {
            DataMsg::Line { text, dropped_before } => {
                self.write_entry(&text, dropped_before);
            }
            DataMsg::Wake => {}
            #[cfg(test)]
            DataMsg::Pause { entered, release } => {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
    }

    fn open_dir(&mut self, dir: &Path) -> bool {
        if let Some(active) = self.active.as_ref() {
            if active.dir == dir {
                return true;
            }
        }
        self.close_active();
        self.target_dir = Some(dir.to_path_buf());
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
        let path = self.active_path(dir);
        let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else {
            return false;
        };
        let written_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.active = Some(ActiveFile {
            dir: dir.to_path_buf(),
            writer: BufWriter::new(file),
            written_bytes,
            emitted_header_gen: 0,
        });
        self.emit_header_if_needed();
        self.flush();
        true
    }

    fn emit_header_if_needed(&mut self) {
        let Some(header) = self.header.as_deref().filter(|h| !h.is_empty()) else {
            return;
        };
        let needs_emit = self
            .active
            .as_ref()
            .is_some_and(|a| a.emitted_header_gen < self.header_gen);
        if !needs_emit {
            return;
        }
        let header_len = header.len() as u64;
        let needs_rotate = self.active.as_ref().is_some_and(|a| {
            a.written_bytes > 0 && a.written_bytes.saturating_add(header_len) > self.max_bytes
        });
        if needs_rotate {
            if !self.rotate() {
                return;
            }
            if self
                .active
                .as_ref()
                .is_some_and(|a| a.emitted_header_gen >= self.header_gen)
            {
                return;
            }
        }
        let header_bytes = self.header.as_deref().unwrap_or_default().as_bytes();
        if let Some(active) = self.active.as_mut() {
            if active.writer.write_all(header_bytes).is_ok() {
                active.written_bytes = active.written_bytes.saturating_add(header_bytes.len() as u64);
                active.emitted_header_gen = self.header_gen;
            }
        }
    }

    fn rotate(&mut self) -> bool {
        let Some(mut old) = self.active.take() else {
            return false;
        };
        let _ = old.writer.flush();
        let dir = old.dir;
        let old_written = old.written_bytes;
        let old_header_gen = old.emitted_header_gen;
        drop(old.writer);

        let active_path = self.active_path(&dir);
        let prev_path = self.prev_path(&dir);
        let prev_removed = match fs::remove_file(&prev_path) {
            Ok(()) => true,
            Err(err) if err.kind() == ErrorKind::NotFound => true,
            Err(_) => false,
        };
        let renamed = prev_removed && fs::rename(&active_path, &prev_path).is_ok();

        if renamed {
            let Ok(file) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&active_path)
            else {
                return false;
            };
            let mut writer = BufWriter::new(file);
            let mut written_bytes = 0u64;
            let mut emitted_header_gen = 0u64;
            if let Some(h) = self.header.as_deref().filter(|h| !h.is_empty()) {
                if writer.write_all(h.as_bytes()).is_ok() {
                    written_bytes += h.len() as u64;
                    emitted_header_gen = self.header_gen;
                }
            }
            self.active = Some(ActiveFile {
                dir,
                writer,
                written_bytes,
                emitted_header_gen,
            });
            true
        } else {
            // Reopen in append mode when rename fails (e.g. Windows AV/editor lock) so existing logs are preserved.
            let Ok(file) = OpenOptions::new().create(true).append(true).open(&active_path) else {
                return false;
            };
            let written_bytes = file.metadata().map(|m| m.len()).unwrap_or(old_written);
            self.active = Some(ActiveFile {
                dir,
                writer: BufWriter::new(file),
                written_bytes,
                emitted_header_gen: old_header_gen,
            });
            true
        }
    }

    fn write_entry(&mut self, raw_line: &str, dropped_before: u64) {
        if self.active.is_none() {
            if let Some(dir) = self.target_dir.clone() {
                let _ = self.open_dir(&dir);
            }
        }
        if self.active.is_none() {
            self.control.dropped_total.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut payload = String::new();
        if dropped_before > 0 {
            payload.push_str(&format!("[diag] dropped={dropped_before}\n"));
        }
        let clean = redact::redact_text(raw_line);
        payload.push_str(&clean);
        if !payload.ends_with('\n') {
            payload.push('\n');
        }
        let incoming = payload.len() as u64;
        let needs_rotate = self.active.as_ref().is_some_and(|a| {
            a.written_bytes > 0 && a.written_bytes.saturating_add(incoming) > self.max_bytes
        });
        if needs_rotate && !self.rotate() {
            self.control.dropped_total.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let Some(active) = self.active.as_mut() {
            if active.writer.write_all(payload.as_bytes()).is_ok() {
                active.written_bytes = active.written_bytes.saturating_add(incoming);
            } else {
                self.control.dropped_total.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn flush(&mut self) {
        if let Some(active) = self.active.as_mut() {
            let _ = active.writer.flush();
        }
    }

    fn close_active(&mut self) {
        if let Some(mut active) = self.active.take() {
            let _ = active.writer.flush();
            drop(active.writer);
        }
    }
}

fn normalize_header(raw: &str) -> String {
    let mut clean = redact::redact_text(raw);
    if !clean.is_empty() && !clean.ends_with('\n') {
        clean.push('\n');
    }
    clean
}

pub struct RotatingLog {
    thread_name: &'static str,
    file_stem: &'static str,
    max_bytes: u64,
    enabled: AtomicBool,
    dropped_pending: AtomicU64,
    control: OnceLock<Arc<SharedControl>>,
    sender: OnceLock<Option<SyncSender<DataMsg>>>,
}

impl RotatingLog {
    pub const fn new(thread_name: &'static str, file_stem: &'static str, max_bytes: u64) -> Self {
        Self {
            thread_name,
            file_stem,
            max_bytes,
            enabled: AtomicBool::new(false),
            dropped_pending: AtomicU64::new(0),
            control: OnceLock::new(),
            sender: OnceLock::new(),
        }
    }

    fn control(&self) -> &Arc<SharedControl> {
        self.control.get_or_init(|| Arc::new(SharedControl::new()))
    }

    fn nudge_worker(&self) {
        if let Some(Some(tx)) = self.sender.get() {
            let _ = tx.try_send(DataMsg::Wake);
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn has_spawned_worker(&self) -> bool {
        self.sender.get().is_some_and(Option::is_some)
    }

    pub fn dropped_count(&self) -> u64 {
        self.control
            .get()
            .map_or(0, |c| c.dropped_total.load(Ordering::Relaxed))
    }

    pub fn set_header(&self, header: String) {
        let clean = normalize_header(&header);
        let control = self.control();
        {
            let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.header.as_deref() != Some(clean.as_str()) {
                st.header = Some(clean);
                st.header_gen += 1;
            }
        }
        self.nudge_worker();
    }

    pub fn set_enabled(&self, enabled: bool) {
        if !enabled {
            self.disable_and_close();
            return;
        }
        let Some(dir) = crash::settings_dir() else {
            return;
        };
        self.set_enabled_in(true, &dir);
    }

    pub fn set_enabled_in(&self, enabled: bool, dir: &Path) {
        if !enabled {
            self.disable_and_close();
            return;
        }
        let Some(tx) = self.ensure_worker() else {
            return;
        };
        let control = self.control();
        let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
        st.desired_open = true;
        st.dir = Some(dir.to_path_buf());
        st.desired_gen += 1;
        let target_gen = st.desired_gen;
        let _ = tx.try_send(DataMsg::Wake);

        let deadline = Instant::now() + CONTROL_ACK_TIMEOUT;
        while st.applied_gen < target_gen {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = control
                .condvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout.timed_out() {
                break;
            }
        }
        self.enabled
            .store(st.desired_open && st.actual_open, Ordering::Release);
    }

    pub fn write_line(&self, line: String) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(Some(tx)) = self.sender.get() else {
            return;
        };
        let pending = self.dropped_pending.swap(0, Ordering::AcqRel);
        match tx.try_send(DataMsg::Line {
            text: line,
            dropped_before: pending,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.control().dropped_total.fetch_add(1, Ordering::Relaxed);
                self.dropped_pending.fetch_add(pending + 1, Ordering::AcqRel);
            }
        }
    }

    pub fn flush(&self) {
        let Some(Some(tx)) = self.sender.get() else {
            return;
        };
        let control = self.control();
        let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
        st.flush_req += 1;
        let target_flush = st.flush_req;
        let _ = tx.try_send(DataMsg::Wake);

        let deadline = Instant::now() + CONTROL_ACK_TIMEOUT;
        while st.flush_done < target_flush {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = control
                .condvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn disable_and_close(&self) {
        self.enabled.store(false, Ordering::Release);
        let Some(Some(tx)) = self.sender.get() else {
            if let Some(control) = self.control.get() {
                let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
                st.desired_open = false;
            }
            return;
        };
        let control = self.control();
        let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
        st.desired_open = false;
        st.desired_gen += 1;
        let target_gen = st.desired_gen;
        let _ = tx.try_send(DataMsg::Wake);

        let deadline = Instant::now() + CONTROL_ACK_TIMEOUT;
        while st.applied_gen < target_gen {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = control
                .condvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout.timed_out() {
                break;
            }
        }
        self.enabled
            .store(st.desired_open && st.actual_open, Ordering::Release);
    }

    fn ensure_worker(&self) -> Option<&SyncSender<DataMsg>> {
        let control = Arc::clone(self.control());
        self.sender
            .get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
                let file_stem = self.file_stem;
                let max_bytes = self.max_bytes;
                std::thread::Builder::new()
                    .name(self.thread_name.to_owned())
                    .spawn(move || run_worker(rx, control, file_stem, max_bytes))
                    .ok()
                    .map(|_| tx)
            })
            .as_ref()
    }

    #[cfg(test)]
    pub(crate) fn pause_worker_for_test(&self) -> SyncSender<()> {
        let tx = self.ensure_worker().expect("worker started");
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        tx.send(DataMsg::Pause {
            entered: entered_tx,
            release: release_rx,
        })
        .expect("pause command sent");
        entered_rx.recv_timeout(CONTROL_ACK_TIMEOUT).expect("worker paused");
        release_tx
    }
}

fn run_worker(
    rx: Receiver<DataMsg>,
    control: Arc<SharedControl>,
    file_stem: &'static str,
    max_bytes: u64,
) {
    let mut state = WriterState::new(file_stem, max_bytes, Arc::clone(&control));
    while let Ok(first) = rx.recv() {
        state.sync_open_and_header();
        state.handle_data(first);
        loop {
            let (snap_gen, snap_open, snap_flush) = control.snapshot_targets();
            let mut drained_any = false;
            while let Ok(more) = rx.try_recv() {
                drained_any = true;
                state.sync_open_and_header();
                state.handle_data(more);
            }
            if !snap_open {
                state.close_active();
                state.target_dir = None;
            } else {
                state.sync_open_and_header();
                state.flush();
            }
            if control.complete_targets(snap_gen, state.is_open(), snap_flush) && !drained_any {
                break;
            }
        }
    }
    state.close_active();
    control.mark_closed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("d2r-diag-mod-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn set_header_after_enable_writes_to_empty_file_and_rotations() {
        let dir = temp_dir("hdr");
        let log = RotatingLog::new("diag-mod-hdr", "hdr-log", 120);
        log.set_enabled_in(true, &dir);
        log.set_header("Header: display=1920x1080 token=secret".to_owned());
        for i in 0..5 {
            log.write_line(format!("sample-{i}-abcdefghijklmnopqrstuvwxyz"));
        }
        log.set_enabled(false);

        let active = fs::read_to_string(dir.join("hdr-log.txt")).unwrap();
        let prev = fs::read_to_string(dir.join("hdr-log.prev.txt")).unwrap();
        assert!(active.starts_with("Header: display=1920x1080 token=<redacted>\n"), "{active}");
        assert!(prev.starts_with("Header: display=1920x1080 token=<redacted>\n"), "{prev}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_to_on_reemits_header_on_non_empty_file_and_on_header_update() {
        let dir = temp_dir("reemit");
        let log = RotatingLog::new("diag-mod-reemit", "reemit-log", 64 * 1024);
        log.set_header("Header: session=one".to_owned());
        log.set_enabled_in(true, &dir);
        log.write_line("line-1".to_owned());
        log.set_enabled(false);

        log.set_enabled_in(true, &dir);
        log.write_line("line-2".to_owned());
        log.flush();
        log.set_header("Header: session=two".to_owned());
        log.write_line("line-3".to_owned());
        log.set_enabled(false);

        let body = fs::read_to_string(dir.join("reemit-log.txt")).unwrap();
        assert_eq!(body.matches("Header: session=one\n").count(), 2, "{body}");
        assert_eq!(body.matches("Header: session=two\n").count(), 1, "{body}");
        assert!(body.contains("line-1\nHeader: session=one\nline-2\n"), "{body}");
        assert!(body.contains("Header: session=two\nline-3\n"), "{body}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_ops_never_block_on_full_data_channel_and_close_unconditionally() {
        let dir = temp_dir("full-ctrl");
        let log = RotatingLog::new("diag-mod-full", "full-log", 64 * 1024);
        log.set_enabled_in(true, &dir);

        let release = log.pause_worker_for_test();
        for i in 0..70 {
            log.write_line(format!("burst-{i}"));
        }
        assert_eq!(log.dropped_count(), 6);

        let t0 = Instant::now();
        log.set_header("Header: updated-while-full".to_owned());
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "set_header blocked on full channel: {:?}",
            t0.elapsed()
        );

        let t1 = Instant::now();
        log.set_enabled(false);
        assert!(!log.is_enabled());
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "set_enabled(false) deadlocked on full channel: {:?}",
            t1.elapsed()
        );

        drop(release);
        log.flush();

        let active_path = dir.join("full-log.txt");
        let body = fs::read_to_string(&active_path).unwrap();
        assert!(body.contains("burst-63"), "{body}");
        let moved = dir.join("full-log-moved.txt");
        fs::rename(&active_path, &moved).expect("worker closed handle unconditionally after unpause");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_failure_preserves_active_log_and_recovers_once_unblocked() {
        let dir = temp_dir("rot-resilience");
        let blocker = dir.join("res-log.prev.txt");
        fs::create_dir_all(&blocker).unwrap();
        fs::write(blocker.join("keep"), "block-remove").unwrap();

        let log = RotatingLog::new("diag-mod-rot-res", "res-log", 80);
        log.set_header("Header: resilient".to_owned());
        log.set_enabled_in(true, &dir);
        for i in 0..5 {
            log.write_line(format!("entry-{i}-0123456789abcdef0123456789"));
        }
        log.flush();

        let preserved = fs::read_to_string(dir.join("res-log.txt")).unwrap();
        assert!(preserved.contains("entry-0-"), "active log was truncated on failed rotate: {preserved}");
        assert!(preserved.contains("entry-4-"), "{preserved}");

        fs::remove_dir_all(&blocker).unwrap();
        log.write_line("after-unblock".to_owned());
        log.set_enabled(false);

        let active = fs::read_to_string(dir.join("res-log.txt")).unwrap();
        let prev = fs::read_to_string(dir.join("res-log.prev.txt")).unwrap();
        assert!(prev.contains("entry-0-"), "{prev}");
        assert!(active.starts_with("Header: resilient\n"), "{active}");
        assert!(active.contains("after-unblock"), "{active}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emit_stderr_records_redacted_breadcrumb() {
        emit_stderr(Category::Lifecycle, Level::Info, "boot password=hidden_boot_pw");
        let mut dump = String::new();
        for _ in 0..64 {
            dump.clear();
            try_dump_state(&mut dump);
            if !dump.contains("breadcrumbs: <locked>") {
                break;
            }
            std::thread::yield_now();
        }
        assert!(!dump.contains("hidden_boot_pw"), "{dump}");
        assert!(dump.contains("boot password=<redacted>"), "{dump}");
    }
}
