use std::sync::atomic::{AtomicBool, Ordering};

static INSTALLED: AtomicBool = AtomicBool::new(false);

const SIGNAL_PAYLOAD_CAP: usize = 256;

#[cfg_attr(not(unix), allow(dead_code))]
struct StackBuf {
    buf: [u8; SIGNAL_PAYLOAD_CAP],
    len: usize,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl StackBuf {
    const fn new() -> Self {
        Self { buf: [0u8; SIGNAL_PAYLOAD_CAP], len: 0 }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        let avail = SIGNAL_PAYLOAD_CAP.saturating_sub(self.len);
        let n = bytes.len().min(avail);
        let mut i = 0;
        while i < n {
            self.buf[self.len + i] = bytes[i];
            i += 1;
        }
        self.len += n;
    }

    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_u32_dec(&mut self, mut val: u32) {
        if val == 0 {
            self.push_bytes(b"0");
            return;
        }
        let mut tmp = [0u8; 10];
        let mut pos = tmp.len();
        while val > 0 {
            pos -= 1;
            tmp[pos] = b'0' + (val % 10) as u8;
            val /= 10;
        }
        self.push_bytes(&tmp[pos..]);
    }

    fn push_i32_dec(&mut self, val: i32) {
        if val < 0 {
            self.push_bytes(b"-");
        }
        self.push_u32_dec(val.unsigned_abs());
    }

    fn push_u32_hex8(&mut self, val: u32) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            let shift = (7 - i) * 4;
            tmp[i] = HEX[((val >> shift) & 0x0f) as usize];
            i += 1;
        }
        self.push_bytes(&tmp);
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
fn format_signal_payload(
    sig: i32,
    sig_name: &str,
    act: u32,
    area: u32,
    screen_id: u32,
    last_event_tag: u32,
) -> StackBuf {
    let mut out = StackBuf::new();
    out.push_str("d2r-client fatal signal=");
    out.push_str(sig_name);
    out.push_str("(");
    out.push_i32_dec(sig);
    out.push_str(") act=");
    out.push_u32_dec(act);
    out.push_str(" area=");
    out.push_u32_dec(area);
    out.push_str(" screen_id=");
    out.push_u32_dec(screen_id);
    out.push_str(" last_event_tag=0x");
    out.push_u32_hex8(last_event_tag);
    out.push_str("\n");
    out
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn exception_code_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_0006 => "IN_PAGE_ERROR",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0025 => "NONCONTINUABLE_EXCEPTION",
        0xC000_0026 => "INVALID_DISPOSITION",
        0xC000_008C => "ARRAY_BOUNDS_EXCEEDED",
        0xC000_008D => "FLT_DENORMAL_OPERAND",
        0xC000_008E => "FLT_DIVIDE_BY_ZERO",
        0xC000_008F => "FLT_INEXACT_RESULT",
        0xC000_0090 => "FLT_INVALID_OPERATION",
        0xC000_0091 => "FLT_OVERFLOW",
        0xC000_0092 => "FLT_STACK_CHECK",
        0xC000_0093 => "FLT_UNDERFLOW",
        0xC000_0094 => "INT_DIVIDE_BY_ZERO",
        0xC000_0095 => "INT_OVERFLOW",
        0xC000_0096 => "PRIV_INSTRUCTION",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0409 => "STACK_BUFFER_OVERRUN",
        0xE06D_7363 => "CPP_EH_EXCEPTION",
        _ => "UNKNOWN",
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn format_seh_headline(code: u32, flags: u32, addr: u64, tid: u32) -> String {
    format!(
        "SEH {} (0x{code:08X}) at 0x{addr:016x} flags=0x{flags:08X} tid={tid}",
        exception_code_name(code)
    )
}

#[cfg(unix)]
mod platform {
    use super::{format_signal_payload, AtomicBool, Ordering};
    use crate::diag::{breadcrumbs, crash};

    static IN_SIGNAL: AtomicBool = AtomicBool::new(false);

    const FATAL_SIGNALS: [libc::c_int; 5] = [
        libc::SIGSEGV,
        libc::SIGABRT,
        libc::SIGBUS,
        libc::SIGFPE,
        libc::SIGILL,
    ];

    const fn signal_name(sig: libc::c_int) -> &'static str {
        match sig {
            libc::SIGSEGV => "SIGSEGV",
            libc::SIGABRT => "SIGABRT",
            libc::SIGBUS => "SIGBUS",
            libc::SIGFPE => "SIGFPE",
            libc::SIGILL => "SIGILL",
            _ => "UNKNOWN",
        }
    }

    fn write_all_fd(fd: libc::c_int, bytes: &[u8]) {
        let mut offset = 0usize;
        let mut retries = 0u8;
        while offset < bytes.len() && retries < 16 {
            let rem = &bytes[offset..];
            // SAFETY: `rem` is valid for its length and `libc::write` is async-signal-safe.
            let n = unsafe {
                libc::write(fd, rem.as_ptr().cast::<libc::c_void>(), rem.len())
            };
            if n > 0 {
                offset = offset.saturating_add(n as usize);
            } else if n == 0 {
                break;
            } else {
                retries += 1;
            }
        }
    }

    extern "C" fn unix_signal_handler(sig: libc::c_int) {
        if !IN_SIGNAL.swap(true, Ordering::AcqRel) {
            let (act, area, screen_id, tag) = breadcrumbs::shadow_fields();
            let payload = format_signal_payload(sig, signal_name(sig), act, area, screen_id, tag);
            let bytes = payload.as_bytes();
            crate::diag::async_output::crash();
            write_all_fd(libc::STDERR_FILENO, bytes);
            if let Some(path_bytes) = crash::signal_crash_path_bytes() {
                if path_bytes.last() == Some(&0) {
                    // SAFETY: `path_bytes` is a static NUL-terminated path; `open`/`write`/`close` are async-signal-safe.
                    let fd = unsafe {
                        libc::open(
                            path_bytes.as_ptr().cast::<libc::c_char>(),
                            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW,
                            0o600 as libc::c_uint,
                        )
                    };
                    if fd >= 0 {
                        write_all_fd(fd, bytes);
                        // SAFETY: `fd` is an open descriptor returned by `open` above.
                        unsafe { libc::close(fd) };
                    }
                }
            }
        }
        // SAFETY: `signal(SIG_DFL)` and `raise` are async-signal-safe and preserve the default crash disposition.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    pub fn install() {
        for sig in FATAL_SIGNALS {
            // SAFETY: zero-initialized `sigaction` with a valid `extern "C"` handler and `SA_RESETHAND | SA_NODEFER`.
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = unix_signal_handler as *const () as libc::sighandler_t;
                libc::sigemptyset(&mut sa.sa_mask);
                sa.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER;
                let _ = libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;

    use super::{format_seh_headline, AtomicBool, Ordering};
    use crate::diag::crash;

    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    static IN_SEH: AtomicBool = AtomicBool::new(false);

    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *mut ExceptionRecord,
        exception_address: *mut c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *mut ExceptionRecord,
        context_record: *mut c_void,
    }

    type TopLevelExceptionFilter =
        Option<unsafe extern "system" fn(*mut ExceptionPointers) -> i32>;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(filter: TopLevelExceptionFilter) -> TopLevelExceptionFilter;
        fn GetCurrentThreadId() -> u32;
    }

    unsafe extern "system" fn unhandled_exception_filter(info: *mut ExceptionPointers) -> i32 {
        if IN_SEH.swap(true, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let tid = unsafe { GetCurrentThreadId() };
        let headline = if !info.is_null() {
            // SAFETY: Windows passes a valid `EXCEPTION_POINTERS` to the unhandled exception filter.
            let record = unsafe { (*info).exception_record };
            if !record.is_null() {
                // SAFETY: non-null `EXCEPTION_RECORD` is valid for the duration of the filter callback.
                let rec = unsafe { &*record };
                format_seh_headline(
                    rec.exception_code,
                    rec.exception_flags,
                    rec.exception_address as usize as u64,
                    tid,
                )
            } else {
                format!("SEH UNKNOWN (null exception record) tid={tid}")
            }
        } else {
            format!("SEH UNKNOWN (null exception pointers) tid={tid}")
        };
        crate::diag::async_output::crash();
        let _ = crash::write_crash_report(Some("seh"), &headline, None, false);
        eprintln!("d2r-client fatal {headline}");
        EXCEPTION_CONTINUE_SEARCH
    }

    pub fn install() {
        // SAFETY: registers our `extern "system"` unhandled exception filter with kernel32.
        unsafe {
            SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
        }
    }
}

#[cfg(not(any(unix, target_os = "windows")))]
mod platform {
    pub fn install() {}
}

pub fn install() {
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = crate::diag::breadcrumbs::uptime_ms();
    crate::diag::redact::init_salt();
    platform::install();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_signal_formatter_encodes_ascii_values_without_allocating() {
        let zero = format_signal_payload(11, "SIGSEGV", 0, 0, 0, 0);
        assert_eq!(
            std::str::from_utf8(zero.as_bytes()).unwrap(),
            "d2r-client fatal signal=SIGSEGV(11) act=0 area=0 screen_id=0 last_event_tag=0x00000000\n"
        );

        let max = format_signal_payload(6, "SIGABRT", 5, 132, u32::MAX, 0x0a03_cafe);
        assert_eq!(
            std::str::from_utf8(max.as_bytes()).unwrap(),
            "d2r-client fatal signal=SIGABRT(6) act=5 area=132 screen_id=4294967295 last_event_tag=0x0a03cafe\n"
        );

        let neg = format_signal_payload(-1, "UNKNOWN", 1, 2, 3, 0xdead_beef);
        assert_eq!(
            std::str::from_utf8(neg.as_bytes()).unwrap(),
            "d2r-client fatal signal=UNKNOWN(-1) act=1 area=2 screen_id=3 last_event_tag=0xdeadbeef\n"
        );
    }

    #[test]
    fn stack_buf_truncates_safely_at_capacity() {
        let mut buf = StackBuf::new();
        for _ in 0..32 {
            buf.push_str("0123456789abcdef");
        }
        assert_eq!(buf.as_bytes().len(), SIGNAL_PAYLOAD_CAP);
    }

    #[test]
    fn seh_headline_names_known_and_unknown_exception_codes() {
        assert_eq!(
            format_seh_headline(0xC000_0005, 0, 0x0000_7ff7_1234_5678, 42),
            "SEH ACCESS_VIOLATION (0xC0000005) at 0x00007ff712345678 flags=0x00000000 tid=42"
        );
        assert_eq!(
            format_seh_headline(0xC000_00FD, 1, 0x1000, 9),
            "SEH STACK_OVERFLOW (0xC00000FD) at 0x0000000000001000 flags=0x00000001 tid=9"
        );
        assert_eq!(
            format_seh_headline(0x1234_5678, 0, 0, 1),
            "SEH UNKNOWN (0x12345678) at 0x0000000000000000 flags=0x00000000 tid=1"
        );
    }

    #[test]
    fn install_is_idempotent() {
        install();
        install();
        assert!(INSTALLED.load(Ordering::Acquire));
    }

    #[cfg(unix)]
    #[test]
    fn unix_signal_handler_writes_crash_signal_log_in_subprocess() {
        use std::os::unix::process::ExitStatusExt;

        const CHILD_ENV: &str = "D2R_TEST_UNIX_SIGNAL_CHILD";
        const DIR_ENV: &str = "D2R_TEST_UNIX_SIGNAL_DIR";

        if std::env::var_os(CHILD_ENV).is_some() {
            let dir = std::path::PathBuf::from(std::env::var_os(DIR_ENV).expect("dir env"));
            crate::diag::set_settings_dir(dir);
            crate::diag::set_screen(9, "world");
            crate::diag::set_area(4, 108, "Chaos Sanctuary");
            crate::diag::record(
                crate::diag::Category::Lifecycle,
                crate::diag::Level::Error,
                "about to abort",
            );
            install();
            // SAFETY: intentionally triggers SIGABRT in an isolated child test process.
            unsafe { libc::raise(libc::SIGABRT) };
            std::process::exit(99);
        }

        let dir = std::env::temp_dir().join(format!("d2r-diag-sig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "diag::os_crash::tests::unix_signal_handler_writes_crash_signal_log_in_subprocess",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(DIR_ENV, &dir)
            .output()
            .expect("spawn signal child");

        assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("d2r-client fatal signal=SIGABRT(")
                && stderr.contains("act=4 area=108 screen_id=9"),
            "stderr={stderr}"
        );

        let log_path = dir.join("logs").join("crash-signal.log");
        let body = std::fs::read_to_string(&log_path).expect("crash-signal.log written");
        assert!(body.contains("d2r-client fatal signal=SIGABRT("), "{body}");
        assert!(body.contains("act=4 area=108 screen_id=9 last_event_tag=0x"), "{body}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
