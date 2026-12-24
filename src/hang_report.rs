use std::io::Write;
#[cfg(test)]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::diag;

const MIN_REPORT_INTERVAL_MS: u64 = 60_000;

static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
mod win_stacks {
    use std::ffi::c_void;
    use std::io::Write;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::joinbench::sampler::{self, ThreadStack};

    const ENV: &str = "D2R_HANG_STACKS";

    static INSTALLER: AtomicU32 = AtomicU32::new(0);
    static TARGET: OnceLock<String> = OnceLock::new();

    type Handle = *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn GetCurrentThreadId() -> u32;
        fn LoadLibraryW(name: *const u16) -> Handle;
        fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
    }

    type SymSetOptions = unsafe extern "system" fn(u32) -> u32;
    type SymInitializeW = unsafe extern "system" fn(Handle, *const u16, i32) -> i32;
    type SymFromAddrW = unsafe extern "system" fn(Handle, u64, *mut u64, *mut SymbolInfo) -> i32;
    type SymGetLineFromAddrW64 =
        unsafe extern "system" fn(Handle, u64, *mut u32, *mut LineInfo) -> i32;

    #[repr(C)]
    struct SymbolInfo {
        size_of_struct: u32,
        type_index: u32,
        reserved: [u64; 2],
        index: u32,
        size: u32,
        mod_base: u64,
        flags: u32,
        value: u64,
        address: u64,
        register: u32,
        scope: u32,
        tag: u32,
        name_len: u32,
        max_name_len: u32,
        name: [u16; 1],
    }

    #[repr(C)]
    struct SymbolBuffer {
        info: SymbolInfo,
        more: [u16; NAME_CHARS],
    }

    const NAME_CHARS: usize = 1024;

    #[repr(C)]
    struct LineInfo {
        size_of_struct: u32,
        key: *mut c_void,
        line_number: u32,
        file_name: *mut u16,
        address: u64,
    }

    struct Symbols {
        process: Handle,
        from_addr: SymFromAddrW,
        line: Option<SymGetLineFromAddrW64>,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Symbols {
        fn open() -> Option<Self> {
            // SAFETY: plain library and symbol lookups; each function pointer is checked before its transmute.
            unsafe {
                let dll = LoadLibraryW(wide("dbghelp.dll").as_ptr());
                if dll.is_null() {
                    return None;
                }
                let find = |name: &[u8]| {
                    let p = GetProcAddress(dll, name.as_ptr());
                    (!p.is_null()).then_some(p)
                };
                let options: SymSetOptions = std::mem::transmute(find(b"SymSetOptions\0")?);
                let initialize: SymInitializeW = std::mem::transmute(find(b"SymInitializeW\0")?);
                let from_addr: SymFromAddrW = std::mem::transmute(find(b"SymFromAddrW\0")?);
                let line = find(b"SymGetLineFromAddrW64\0")
                    .map(|p| std::mem::transmute::<*mut c_void, SymGetLineFromAddrW64>(p));
                // SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES | SYMOPT_FAIL_CRITICAL_ERRORS | SYMOPT_NO_PROMPTS
                options(0x2 | 0x4 | 0x10 | 0x200 | 0x8_0000);
                let folder = std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(|p| p.display().to_string()))
                    .unwrap_or_default();
                let process = GetCurrentProcess();
                if initialize(process, wide(&folder).as_ptr(), 1) == 0 {
                    return None;
                }
                Some(Self { process, from_addr, line })
            }
        }

        fn describe(&self, address: u64) -> Option<String> {
            // SAFETY: the buffer is SYMBOL_INFOW with NAME_CHARS more characters after its own name slot.
            unsafe {
                let mut buffer: Box<SymbolBuffer> = Box::new(std::mem::zeroed());
                buffer.info.size_of_struct = 88;
                buffer.info.max_name_len = NAME_CHARS as u32;
                let mut displacement = 0u64;
                if (self.from_addr)(self.process, address, &mut displacement, &mut buffer.info) == 0
                {
                    return None;
                }
                let len = (buffer.info.name_len as usize).min(NAME_CHARS);
                let name_ptr = std::ptr::addr_of!(buffer.info.name).cast::<u16>();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, len));
                let mut text = format!("{name}+0x{displacement:x}");
                if let Some(line) = self.line {
                    let mut info: LineInfo = std::mem::zeroed();
                    info.size_of_struct = std::mem::size_of::<LineInfo>() as u32;
                    let mut column = 0u32;
                    if line(self.process, address, &mut column, &mut info) != 0
                        && !info.file_name.is_null()
                    {
                        let mut n = 0;
                        while *info.file_name.add(n) != 0 {
                            n += 1;
                        }
                        let file =
                            String::from_utf16_lossy(std::slice::from_raw_parts(info.file_name, n));
                        text.push_str(&format!(" [{file}:{}]", info.line_number));
                    }
                }
                Some(text)
            }
        }
    }

    pub(super) fn configure_from_env() {
        let Some(target) = std::env::var(ENV)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v != "0")
        else {
            return;
        };
        // SAFETY: no arguments.
        INSTALLER.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
        let _ = TARGET.set(target);
        eprintln!("d2r-client: the frame watchdog writes every thread's stack when it fires ({ENV})");
    }

    pub(super) fn capture_and_emit() -> Option<String> {
        let target = TARGET.get()?;
        let stacks = sampler::snapshot();
        let symbols = Symbols::open();
        let text = render(&stacks, INSTALLER.load(Ordering::Relaxed), |address| {
            let module = sampler::module_of(address);
            let place = module.as_ref().map_or_else(
                || format!("0x{address:x}"),
                |(base, path)| {
                    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
                    format!("{file}+0x{:x}", address - base)
                },
            );
            match symbols.as_ref().and_then(|s| s.describe(address)) {
                Some(symbol) => format!("{place} {symbol}"),
                None => place,
            }
        });
        if target == "1" {
            let _ = std::io::stderr().write_all(text.as_bytes());
        } else {
            match std::fs::write(target, text.as_bytes()) {
                Ok(()) => eprintln!("906 hang report: {} thread stacks in {target}", stacks.len()),
                Err(e) => {
                    eprintln!("906 hang report: {target}: {e}; the stacks follow on stderr");
                    let _ = std::io::stderr().write_all(text.as_bytes());
                }
            }
        }
        Some(text)
    }

    pub(super) fn render(
        stacks: &[ThreadStack],
        installer: u32,
        mut place: impl FnMut(u64) -> String,
    ) -> String {
        let mut order: Vec<&ThreadStack> = stacks.iter().collect();
        order.sort_by_key(|s| (s.tid != installer, s.tid));
        let mut out = String::new();
        for s in order {
            let role = if s.tid == installer { " (window thread)" } else { "" };
            out.push_str(&format!("T {} {:?}{role}: {} frames\n", s.tid, s.name, s.addresses.len()));
            for (depth, &address) in s.addresses.iter().enumerate() {
                out.push_str(&format!("  #{depth} {}\n", place(address)));
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_window_thread_comes_first_and_every_frame_is_listed() {
            let stacks = vec![
                ThreadStack { tid: 7, name: "worker".into(), addresses: vec![0x10, 0x20] },
                ThreadStack { tid: 9, name: String::new(), addresses: vec![0x30] },
            ];
            let text = render(&stacks, 9, |a| format!("m+0x{a:x}"));
            assert_eq!(
                text,
                "T 9 \"\" (window thread): 1 frames\n  #0 m+0x30\nT 7 \"worker\": 2 frames\n  #0 m+0x10\n  #1 m+0x20\n"
            );
        }

        #[test]
        fn a_snapshot_walks_other_threads_and_names_this_module() {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
            let parked = std::thread::Builder::new()
                .name("hang report parked".into())
                .spawn(move || {
                    let _ = ready_tx.send(());
                    let _ = rx.recv();
                })
                .unwrap();
            ready_rx.recv().unwrap();
            let stacks = sampler::snapshot();
            let parked_stack = stacks
                .iter()
                .find(|s| s.name == "hang report parked")
                .expect("the parked thread is listed");
            assert!(!parked_stack.addresses.is_empty(), "the parked thread has a walked stack");
            let here = a_snapshot_walks_other_threads_and_names_this_module as usize as u64;
            let (_, path) = sampler::module_of(here).expect("this function lies in a loaded module");
            assert!(path.to_ascii_lowercase().ends_with(".exe"), "{path}");
            drop(tx);
            parked.join().unwrap();
        }
    }
}

pub fn install() {
    #[cfg(windows)]
    win_stacks::configure_from_env();
    d2r_render::world_limits::set_hang_report(report);
}

fn should_emit_hang_report(last_ms: &AtomicU64, now_ms: u64, min_interval_ms: u64) -> bool {
    let stamp = now_ms.max(1);
    loop {
        let prev = last_ms.load(Ordering::Acquire);
        if prev != 0 && stamp.saturating_sub(prev) < min_interval_ms {
            return false;
        }
        if last_ms
            .compare_exchange(prev, stamp, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
}

fn format_hang_headline(now_ms: u64, heartbeat_ms: u64, limit_s: u64) -> String {
    if heartbeat_ms != 0 {
        let stall_ms = now_ms.saturating_sub(heartbeat_ms);
        let stall_s = stall_ms / 1000;
        format!(
            "frame watchdog timeout: stalled for {stall_s}s ({stall_ms}ms, limit {limit_s}s, heartbeat_ms={heartbeat_ms})"
        )
    } else {
        format!("frame watchdog timeout (limit {limit_s}s)")
    }
}

#[cfg(test)]
fn write_hang_report_in(
    logs_dir: &Path,
    now_ms: u64,
    heartbeat_ms: u64,
    extra_stacks: Option<&str>,
) -> Option<PathBuf> {
    let headline = format_hang_headline(now_ms, heartbeat_ms, d2r_render::world_limits::FRAME_HANG_S);
    diag::write_crash_report_in(logs_dir, Some("hang"), &headline, extra_stacks, false)
}

/// The process ends right after it.
fn report() {
    write_report();
    diag::async_output::flush_report();
}

fn write_report() {
    if !should_emit_hang_report(
        &LAST_REPORT_MS,
        diag::uptime_ms().saturating_add(1),
        MIN_REPORT_INTERVAL_MS,
    ) {
        return;
    }

    #[cfg(windows)]
    let extra_stacks = win_stacks::capture_and_emit();
    #[cfg(not(windows))]
    let extra_stacks: Option<String> = None;

    let now_ms = (d2r_render::world_limits::t_ms().max(0.0) as u64).saturating_add(1);
    let heartbeat_ms = d2r_render::world_limits::heartbeat_ms();
    let headline = format_hang_headline(now_ms, heartbeat_ms, d2r_render::world_limits::FRAME_HANG_S);
    if let Some(path) =
        diag::write_crash_report(Some("hang"), &headline, extra_stacks.as_deref(), false)
    {
        let _ = writeln!(
            std::io::stderr(),
            "d2r-client: hang report written to {}",
            diag::redact_path(&path)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_blocks_bursts_and_allows_after_interval() {
        let slot = AtomicU64::new(0);
        assert!(should_emit_hang_report(&slot, 1_000, MIN_REPORT_INTERVAL_MS));
        assert!(!should_emit_hang_report(&slot, 1_500, MIN_REPORT_INTERVAL_MS));
        assert!(!should_emit_hang_report(&slot, 60_999, MIN_REPORT_INTERVAL_MS));
        assert!(should_emit_hang_report(&slot, 61_000, MIN_REPORT_INTERVAL_MS));
        assert!(!should_emit_hang_report(&slot, 90_000, MIN_REPORT_INTERVAL_MS));
    }

    #[test]
    fn hang_headline_includes_stall_duration_when_armed() {
        let armed = format_hang_headline(125_500, 1_000, 120);
        assert_eq!(
            armed,
            "frame watchdog timeout: stalled for 124s (124500ms, limit 120s, heartbeat_ms=1000)"
        );
        let unarmed = format_hang_headline(500, 0, 120);
        assert_eq!(unarmed, "frame watchdog timeout (limit 120s)");
    }

    #[test]
    fn hang_report_writes_crash_hang_log_with_extra_stacks() {
        let dir = std::env::temp_dir().join(format!("d2r-hang-report-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let path = write_hang_report_in(
            &dir,
            130_000,
            2_000,
            Some("T 1 \"main\" (window thread): 1 frames\n  #0 d2r-client.exe+0x100\n"),
        )
        .expect("hang report written");

        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("crash-") && name.ends_with("-hang.log"), "{name}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("kind: hang"), "{body}");
        assert!(body.contains("stalled for 128s (128000ms"), "{body}");
        assert!(
            body.contains("--- context ---") || body.contains("context: <uninitialized>"),
            "{body}"
        );
        assert!(body.contains("--- extra ---"), "{body}");
        assert!(body.contains("d2r-client.exe+0x100"), "{body}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
