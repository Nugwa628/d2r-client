use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::redact;

pub const RING_CAPACITY: usize = 256;
pub const MAX_MESSAGE_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Category {
    Lifecycle = 1,
    Screen = 2,
    Area = 3,
    Net = 4,
    Quic = 5,
    Server = 6,
    Gpu = 7,
    Surface = 8,
    Portal = 9,
    Mod = 10,
    Perf = 11,
}

impl Category {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lifecycle => "LIFECYCLE",
            Self::Screen => "SCREEN",
            Self::Area => "AREA",
            Self::Net => "NET",
            Self::Quic => "QUIC",
            Self::Server => "SERVER",
            Self::Gpu => "GPU",
            Self::Surface => "SURFACE",
            Self::Portal => "PORTAL",
            Self::Mod => "MOD",
            Self::Perf => "PERF",
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Level {
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millis: u16,
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i32, u8, u8) {
    let z = days_since_unix_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m as u8, d as u8)
}

pub fn utc_from_system_time(t: SystemTime) -> UtcDateTime {
    let (total_secs, millis) = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_millis() as u16),
        Err(err) => {
            let d = err.duration();
            let secs = d.as_secs() as i64;
            let sub = d.subsec_millis() as u16;
            if sub == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1000 - sub)
            }
        }
    };
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = (sod / 3600) as u8;
    let minute = ((sod % 3600) / 60) as u8;
    let second = (sod % 60) as u8;
    UtcDateTime { year, month, day, hour, minute, second, millis }
}

pub fn utc_now() -> UtcDateTime {
    utc_from_system_time(SystemTime::now())
}

pub fn format_utc_iso(dt: UtcDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, dt.millis
    )
}

pub fn format_utc_compact(dt: UtcDateTime) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    )
}

pub fn utc_iso_now() -> String {
    format_utc_iso(utc_now())
}

pub fn utc_compact_now() -> String {
    format_utc_compact(utc_now())
}

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

pub fn uptime_ms() -> u64 {
    let elapsed = PROCESS_START.get_or_init(Instant::now).elapsed().as_millis();
    u64::try_from(elapsed).unwrap_or(u64::MAX)
}

pub fn try_uptime_ms() -> u64 {
    PROCESS_START
        .get()
        .map_or(0, |start| u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breadcrumb {
    pub utc: UtcDateTime,
    pub uptime_ms: u64,
    pub category: Category,
    pub level: Level,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    pub version: String,
    pub os_arch: String,
    pub features: String,
    pub settings_dir: String,
    pub mods: String,
    pub transport: String,
    pub screen: String,
    pub act: u32,
    pub area_id: u32,
    pub area_name: String,
    pub gateway: String,
    pub region: String,
    pub gpu_adapter: String,
    pub gpu_backend: String,
    pub display_mode: String,
}

impl Context {
    pub fn redact_in_place(&mut self) {
        self.version = redact::redact_text(&self.version);
        self.os_arch = redact::redact_text(&self.os_arch);
        self.features = redact::redact_text(&self.features);
        if !self.settings_dir.is_empty() {
            let home_scrubbed = redact::redact_path(Path::new(&self.settings_dir));
            self.settings_dir = redact::redact_text(&home_scrubbed);
        }
        self.mods = redact::redact_text(&self.mods);
        self.transport = redact::redact_text(&self.transport);
        self.screen = redact::redact_text(&self.screen);
        self.area_name = redact::redact_text(&self.area_name);
        self.gateway = redact::redact_text(&self.gateway);
        self.region = redact::redact_text(&self.region);
        self.gpu_adapter = redact::redact_text(&self.gpu_adapter);
        self.gpu_backend = redact::redact_text(&self.gpu_backend);
        self.display_mode = redact::redact_text(&self.display_mode);
    }

    fn write_to(&self, out: &mut String) {
        let _ = writeln!(out, "version: {}", self.version);
        let _ = writeln!(out, "os_arch: {}", self.os_arch);
        let _ = writeln!(out, "features: {}", self.features);
        let _ = writeln!(out, "settings_dir: {}", self.settings_dir);
        let _ = writeln!(out, "mods: {}", self.mods);
        let _ = writeln!(out, "transport: {}", self.transport);
        let _ = writeln!(out, "screen: {}", self.screen);
        let _ = writeln!(out, "act: {}", self.act);
        let _ = writeln!(out, "area_id: {}", self.area_id);
        let _ = writeln!(out, "area_name: {}", self.area_name);
        let _ = writeln!(out, "gateway: {}", self.gateway);
        let _ = writeln!(out, "region: {}", self.region);
        let _ = writeln!(out, "gpu_adapter: {}", self.gpu_adapter);
        let _ = writeln!(out, "gpu_backend: {}", self.gpu_backend);
        let _ = writeln!(out, "display_mode: {}", self.display_mode);
    }
}

pub struct BreadcrumbRing {
    entries: VecDeque<Breadcrumb>,
    total_recorded: u64,
}

impl BreadcrumbRing {
    pub const fn new() -> Self {
        Self { entries: VecDeque::new(), total_recorded: 0 }
    }

    pub fn push(&mut self, cat: Category, level: Level, msg: &str) -> Breadcrumb {
        let entry = Breadcrumb {
            utc: utc_now(),
            uptime_ms: uptime_ms(),
            category: cat,
            level,
            message: sanitize_message(msg),
        };
        if self.entries.len() == RING_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        self.total_recorded = self.total_recorded.wrapping_add(1);
        entry
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    pub fn iter(&self) -> impl Iterator<Item = &Breadcrumb> {
        self.entries.iter()
    }

    fn write_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "breadcrumbs ({} entries, {} total):",
            self.entries.len(),
            self.total_recorded
        );
        for entry in &self.entries {
            let _ = writeln!(
                out,
                "  {} +{}ms {} {} {}",
                format_utc_iso(entry.utc),
                entry.uptime_ms,
                entry.level,
                entry.category,
                entry.message
            );
        }
    }
}

impl Default for BreadcrumbRing {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn sanitize_message(msg: &str) -> String {
    let redacted = redact::redact_text(msg);
    let single_line: String = redacted
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    truncate_utf8(&single_line, MAX_MESSAGE_BYTES).to_owned()
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

static SHADOW_ACT: AtomicU32 = AtomicU32::new(0);
static SHADOW_AREA: AtomicU32 = AtomicU32::new(0);
static SHADOW_SCREEN_ID: AtomicU32 = AtomicU32::new(0);
static SHADOW_LAST_EVENT_TAG: AtomicU32 = AtomicU32::new(0);
static EVENT_SEQ: AtomicU32 = AtomicU32::new(0);

static CONTEXT: OnceLock<Mutex<Context>> = OnceLock::new();
static RING: OnceLock<Mutex<BreadcrumbRing>> = OnceLock::new();

fn context_lock() -> &'static Mutex<Context> {
    CONTEXT.get_or_init(|| Mutex::new(Context::default()))
}

fn ring_lock() -> &'static Mutex<BreadcrumbRing> {
    RING.get_or_init(|| Mutex::new(BreadcrumbRing::new()))
}

pub fn shadow_fields() -> (u32, u32, u32, u32) {
    (
        SHADOW_ACT.load(Ordering::Relaxed),
        SHADOW_AREA.load(Ordering::Relaxed),
        SHADOW_SCREEN_ID.load(Ordering::Relaxed),
        SHADOW_LAST_EVENT_TAG.load(Ordering::Relaxed),
    )
}

pub fn update_context(f: impl FnOnce(&mut Context)) {
    let mut guard = context_lock().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard);
    guard.redact_in_place();
    SHADOW_ACT.store(guard.act, Ordering::Relaxed);
    SHADOW_AREA.store(guard.area_id, Ordering::Relaxed);
}

pub fn set_screen(id: u32, name: &str) {
    SHADOW_SCREEN_ID.store(id, Ordering::Relaxed);
    let mut guard = context_lock().lock().unwrap_or_else(|e| e.into_inner());
    guard.screen = redact::redact_text(name);
}

pub fn set_area(act: u32, area_id: u32, name: &str) {
    SHADOW_ACT.store(act, Ordering::Relaxed);
    SHADOW_AREA.store(area_id, Ordering::Relaxed);
    let mut guard = context_lock().lock().unwrap_or_else(|e| e.into_inner());
    guard.act = act;
    guard.area_id = area_id;
    guard.area_name = redact::redact_text(name);
}

fn record_inner(cat: Category, level: Level, msg: &str) -> Breadcrumb {
    let seq = EVENT_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let tag = ((cat as u32) << 24) | ((level as u32) << 16) | (seq & 0xffff);
    SHADOW_LAST_EVENT_TAG.store(tag, Ordering::Relaxed);
    let mut guard = ring_lock().lock().unwrap_or_else(|e| e.into_inner());
    guard.push(cat, level, msg)
}

pub fn record(cat: Category, level: Level, msg: &str) {
    let _ = record_inner(cat, level, msg);
}

pub fn emit_stderr(cat: Category, level: Level, msg: &str) {
    let entry = record_inner(cat, level, msg);
    let line = format!(
        "[diag] {} {} {} {}\n",
        format_utc_iso(entry.utc),
        entry.level,
        entry.category,
        entry.message
    );
    let _ = std::io::stderr().write_all(line.as_bytes());
}

fn try_dump_from(
    ctx_mutex: Option<&Mutex<Context>>,
    ring_mutex: Option<&Mutex<BreadcrumbRing>>,
    out: &mut String,
) {
    let (act, area, screen_id, tag) = shadow_fields();
    let _ = writeln!(
        out,
        "shadow: act={act} area={area} screen_id={screen_id} last_event_tag=0x{tag:08x}"
    );
    match ctx_mutex {
        None => out.push_str("context: <uninitialized>\n"),
        Some(m) => match m.try_lock() {
            Ok(ctx) => {
                out.push_str("--- context ---\n");
                ctx.write_to(out);
            }
            Err(TryLockError::Poisoned(p)) => {
                out.push_str("--- context (poisoned) ---\n");
                p.into_inner().write_to(out);
            }
            Err(TryLockError::WouldBlock) => {
                out.push_str("context: <locked>\n");
            }
        },
    }
    match ring_mutex {
        None => out.push_str("breadcrumbs: <uninitialized>\n"),
        Some(m) => match m.try_lock() {
            Ok(ring) => {
                out.push_str("--- breadcrumbs ---\n");
                ring.write_to(out);
            }
            Err(TryLockError::Poisoned(p)) => {
                out.push_str("--- breadcrumbs (poisoned) ---\n");
                p.into_inner().write_to(out);
            }
            Err(TryLockError::WouldBlock) => {
                out.push_str("breadcrumbs: <locked>\n");
            }
        },
    }
}

pub fn try_dump_state(out: &mut String) {
    try_dump_from(CONTEXT.get(), RING.get(), out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_conversion_handles_epoch_leap_and_recent_dates() {
        let epoch = utc_from_system_time(UNIX_EPOCH);
        assert_eq!(format_utc_iso(epoch), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc_compact(epoch), "19700101-000000");

        // 2024-02-29T23:59:59.456Z = 19782 * 86400 + 86399 seconds
        let leap = UNIX_EPOCH + Duration::new(19_782 * 86_400 + 86_399, 456_000_000);
        let dt = utc_from_system_time(leap);
        assert_eq!(format_utc_iso(dt), "2024-02-29T23:59:59.456Z");
        assert_eq!(format_utc_compact(dt), "20240229-235959");
    }

    #[test]
    fn ring_buffer_wraps_at_256_and_truncates_utf8_safely() {
        let mut ring = BreadcrumbRing::new();
        for i in 0..300 {
            ring.push(Category::Net, Level::Info, &format!("msg-{i} password=secret{i}"));
        }
        assert_eq!(ring.len(), RING_CAPACITY);
        assert_eq!(ring.total_recorded(), 300);
        let first = ring.iter().next().unwrap();
        let last = ring.iter().last().unwrap();
        assert!(first.message.starts_with("msg-44 "), "{}", first.message);
        assert!(last.message.starts_with("msg-299 "), "{}", last.message);
        assert!(!last.message.contains("secret299"), "{}", last.message);

        // 3-byte UTF-8 characters crossing the 256-byte cap must truncate cleanly on a char boundary.
        let wide = "€".repeat(100);
        let entry = ring.push(Category::Perf, Level::Warn, &wide);
        assert!(entry.message.len() <= MAX_MESSAGE_BYTES);
        assert_eq!(entry.message.len(), 255);
        assert!(entry.message.is_char_boundary(entry.message.len()));
    }

    #[test]
    fn try_dump_never_deadlocks_when_mutexes_are_held() {
        let ctx = Mutex::new(Context::default());
        let ring = Mutex::new(BreadcrumbRing::new());
        let _ctx_guard = ctx.lock().unwrap();
        let _ring_guard = ring.lock().unwrap();
        let mut out = String::new();
        try_dump_from(Some(&ctx), Some(&ring), &mut out);
        assert!(out.contains("context: <locked>"), "{out}");
        assert!(out.contains("breadcrumbs: <locked>"), "{out}");
    }

    #[test]
    fn try_dump_reports_uninitialized_without_initializing_once_locks() {
        let mut out = String::new();
        try_dump_from(None, None, &mut out);
        assert!(out.contains("context: <uninitialized>"), "{out}");
        assert!(out.contains("breadcrumbs: <uninitialized>"), "{out}");
    }

    #[test]
    fn shadow_fields_and_context_redaction_update() {
        set_screen(7, "lobby password=nope");
        set_area(2, 40, "Lut Gholein 203.0.113.5:6112");
        record(Category::Area, Level::Info, "entered area token=abc123");
        let (act, area, screen_id, tag) = shadow_fields();
        assert_eq!(act, 2);
        assert_eq!(area, 40);
        assert_eq!(screen_id, 7);
        assert_ne!(tag, 0);

        let mut dump = String::new();
        try_dump_state(&mut dump);
        assert!(!dump.contains("nope"), "{dump}");
        assert!(!dump.contains("203.0.113.5"), "{dump}");
        assert!(!dump.contains("abc123"), "{dump}");
    }
}
