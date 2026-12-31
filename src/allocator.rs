//! The process allocator of the world client.
//!
//! Per-thread heaps avoid contention when loader threads allocate concurrently. The default allocator is
//! rusty_alloc, a pure-Rust implementation of mimalloc v2.4.5 (`rusty_alloc-api` 2.7.0, MIT). It uses
//! free-list-sharded pages and lock-free frees from other threads.
//!
//! `D2R_ALLOC=system` selects the system heap and `D2R_ALLOC=rusty` selects rusty_alloc, the default.
//! `D2R_MIMALLOC` stays as an alias for old scripts: `=0` is the system heap, any other value is the default.
//! `D2R_ALLOC` wins when both are set. The choice is made once, by the first allocation of the process, and never
//! changes (a block is always freed by the allocator that made it).
//!
//! mem-footprint 1212: `D2R_HEAPCENSUS=1` (or a sampling interval in KiB) is read at the same moment and makes
//! every allocation and free report to `heapcensus` (Windows; live heap by size class and sampled call stacks). Off
//! by default; the census flag is one bit of the same mode word, so the unset path stays one load and one compare.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use rusty_alloc_api::RustyAlloc;

pub struct Switch;

const UNSET: u8 = 0;
const RUSTY: u8 = 1;
const SYSTEM: u8 = 2;
/// mem-footprint 1212: the heap census bit of the mode word (`D2R_HEAPCENSUS`).
#[cfg(windows)]
const CENSUS: u8 = 4;
static MODE: AtomicU8 = AtomicU8::new(UNSET);

const fn wide<const N: usize>(s: &str) -> [u16; N] {
    let b = s.as_bytes();
    let mut out = [0u16; N];
    let mut i = 0;
    while i < b.len() {
        out[i] = b[i] as u16;
        i += 1;
    }
    out
}
/// `D2R_ALLOC` with its terminator. The first allocation can precede main, so the names need no heap.
static NAME: [u16; 10] = wide("D2R_ALLOC");
/// `D2R_MIMALLOC` with its terminator: the old name, kept as an alias.
static LEGACY: [u16; 13] = wide("D2R_MIMALLOC");
/// `D2R_HEAPCENSUS` with its terminator (mem-footprint 1212).
#[cfg(windows)]
static CENSUS_NAME: [u16; 15] = wide("D2R_HEAPCENSUS");

/// The census switch's value: `None` off (unset, `0` or not a number), else the number (1 = default interval, n > 1 =
/// n KiB).
#[cfg(windows)]
fn census_value(v: Option<&[u16]>) -> Option<usize> {
    let v = v?;
    let mut n = 0usize;
    for &c in v {
        if !(0x30..=0x39).contains(&c) {
            return None;
        }
        n = n.checked_mul(10)?.checked_add((c - 0x30) as usize)?;
    }
    (n > 0).then_some(n)
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetLastError(code: u32);
    fn GetLastError() -> u32;
    fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
}

/// ASCII case-insensitive comparison of a UTF-16 value with an ASCII word.
fn is_word(value: &[u16], word: &str) -> bool {
    value.len() == word.len() && value.iter().zip(word.bytes()).all(|(&c, w)| c < 0x80 && (c as u8).eq_ignore_ascii_case(&w))
}

/// The allocator for the two variables' values (`None`: not set, or longer than the read buffer).
/// `D2R_ALLOC` wins: `system` is the system heap, `rusty` is rusty_alloc, and any other value is ignored.
/// Otherwise `D2R_MIMALLOC=0` is the system heap. Everything else is rusty_alloc.
fn choose(alloc: Option<&[u16]>, legacy: Option<&[u16]>) -> u8 {
    match alloc {
        Some(v) if is_word(v, "system") => return SYSTEM,
        Some(v) if is_word(v, "rusty") => return RUSTY,
        _ => {}
    }
    match legacy {
        Some(v) if is_word(v, "0") => SYSTEM,
        _ => RUSTY,
    }
}

/// Distinguish an absent key from an empty or overlong override without allocating.
#[cfg(windows)]
fn read_len(name: &[u16], buf: &mut [u16; 8]) -> Option<usize> {
    const ERROR_ENVVAR_NOT_FOUND: u32 = 203;
    // SAFETY: a terminated name and a writable buffer of the stated length.
    unsafe {
        SetLastError(0);
        let n = GetEnvironmentVariableW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32);
        if n == 0 && GetLastError() == ERROR_ENVVAR_NOT_FOUND {
            return None;
        }
        Some(n as usize)
    }
}

/// The value's length in bytes, its start widened into `buf`, without allocating. `name` is ASCII, under 32 units.
#[cfg(unix)]
fn read_len(name: &[u16], buf: &mut [u16; 8]) -> Option<usize> {
    let mut ascii = [0u8; 32];
    for (to, &c) in ascii[..31].iter_mut().zip(name) {
        *to = c as u8;
    }
    // SAFETY: a terminated name; the value is a terminated string, read up to its terminator.
    let value = unsafe {
        let p = libc::getenv(ascii.as_ptr().cast());
        if p.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(p).to_bytes()
    };
    for (to, &b) in buf.iter_mut().zip(value) {
        *to = u16::from(b);
    }
    Some(value.len())
}

/// The value of `name` when it is set, non-empty and fits the buffer.
fn read<'a>(name: &[u16], buf: &'a mut [u16; 8]) -> Option<&'a [u16]> {
    let n = read_len(name, buf)?;
    (n > 0 && n < buf.len()).then(|| &buf[..n])
}

/// [`CENSUS`] when `D2R_HEAPCENSUS` asks for it, with the interval set.
#[cfg(windows)]
fn census_bit() -> u8 {
    let mut c = [0u16; 8];
    let Some(kib) = census_value(read(&CENSUS_NAME, &mut c)) else { return 0 };
    crate::heapcensus::set_interval(crate::heapcensus::interval_for(kib));
    CENSUS
}
#[cfg(not(windows))]
fn census_bit() -> u8 {
    0
}

/// Reports a new block to the census when mode `m` has it on.
#[inline]
fn count_alloc(m: u8, ptr: *mut u8, size: usize) {
    #[cfg(windows)]
    if m & CENSUS != 0 {
        crate::heapcensus::on_alloc(ptr, size);
    }
    #[cfg(not(windows))]
    let _ = (m, ptr, size);
}

/// Reports a freed block to the census when mode `m` has it on.
#[inline]
fn count_free(m: u8, ptr: *mut u8, size: usize) {
    #[cfg(windows)]
    if m & CENSUS != 0 {
        crate::heapcensus::on_free(ptr, size);
    }
    #[cfg(not(windows))]
    let _ = (m, ptr, size);
}

#[cold]
fn decide() -> u8 {
    // No allocation on this path: both values are read into stack buffers.
    let (mut a, mut l) = ([0u16; 8], [0u16; 8]);
    let wanted = choose(read(&NAME, &mut a), read(&LEGACY, &mut l)) | census_bit();
    match MODE.compare_exchange(UNSET, wanted, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => wanted,
        Err(set) => set,
    }
}
#[inline]
fn mode() -> u8 {
    match MODE.load(Ordering::Relaxed) {
        UNSET => decide(),
        m => m,
    }
}

/// mem-footprint 1212: whether rusty_alloc is the process allocator (for `allocator_trim`).
pub fn is_rusty() -> bool {
    mode() & 3 == RUSTY
}

/// rusty_alloc's `purge_delay` option: how long a freed span stays resident, in ms; 0 returns it at once.
const PURGE_DELAY: usize = 15;

/// While a world loads, freed memory goes back to the system at once. A loader thread that falls idle never reaches
/// the end of the delay, so it would keep the pages it freed until its next allocation. Play keeps the delay, which
/// spares the frames the page faults. Call every frame; only a change does work.
pub fn set_loading(loading: bool) {
    static LOADING: AtomicBool = AtomicBool::new(false);
    static DELAY: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    if LOADING.swap(loading, Ordering::Relaxed) != loading && is_rusty() {
        let delay = *DELAY.get_or_init(|| rusty_alloc::options::get(PURGE_DELAY));
        rusty_alloc::options::set(PURGE_DELAY, if loading { 0 } else { delay });
    }
}

/// Whether the heap census (`D2R_HEAPCENSUS`) is on for this process.
#[cfg(windows)]
pub fn census_on() -> bool {
    mode() & CENSUS != 0
}

/// The allocator in use, for the start-up line and the join bench (`JOINBENCH allocator: ...`).
pub fn name() -> &'static str {
    if mode() & 3 == RUSTY { "rusty_alloc (D2R_ALLOC=system: the system heap)" } else { "system heap (D2R_ALLOC=system or D2R_MIMALLOC=0)" }
}

// SAFETY: every call goes to the one allocator chosen by the first allocation; both are sound global allocators. The
// census hooks only count and record addresses; they never touch the blocks.
unsafe impl GlobalAlloc for Switch {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let m = mode();
        // SAFETY: the caller's contract, passed on unchanged.
        let p = unsafe { if m & 3 == RUSTY { RustyAlloc.alloc(layout) } else { System.alloc(layout) } };
        count_alloc(m, p, layout.size());
        p
    }
    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let m = mode();
        count_free(m, ptr, layout.size());
        // SAFETY: the caller's contract; the block came from the same allocator (the mode never changes).
        unsafe { if m & 3 == RUSTY { RustyAlloc.dealloc(ptr, layout) } else { System.dealloc(ptr, layout) } }
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let m = mode();
        // SAFETY: the caller's contract, passed on unchanged.
        let p = unsafe { if m & 3 == RUSTY { RustyAlloc.alloc_zeroed(layout) } else { System.alloc_zeroed(layout) } };
        count_alloc(m, p, layout.size());
        p
    }
    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let m = mode();
        // SAFETY: the caller's contract; the block came from the same allocator (the mode never changes).
        let p = unsafe { if m & 3 == RUSTY { RustyAlloc.realloc(ptr, layout, new_size) } else { System.realloc(ptr, layout, new_size) } };
        // A failed realloc keeps the old block, so only a success moves it.
        if !p.is_null() {
            count_free(m, ptr, layout.size());
            count_alloc(m, p, new_size);
        }
        p
    }
}

/// CPU tests. `cargo test --manifest-path d2r-client/Cargo.toml --features world --bin d2r-client allocator`.
/// The thread-exit tests read rusty_alloc's heap registry (`rusty_alloc::init`, a dev-dependency on the crate under
/// rusty_alloc-api) and measure process commit. Both are process-wide, so each of those tests runs its body in a
/// process of its own (`isolated`), where no other test's threads exist.
/// The test binary itself runs on `Switch` (whichever mode its first allocation chose), so every test here also
/// exercises the switch.
#[cfg(test)]
mod tests {
    use super::*;

    // The short-lived loader leaves a live small page behind. A forced
    // collection adopts it alongside the receiver's next larger size class.
    // Only read the receiver's table, never dereference a cached page.
    #[test]
    #[cfg(all(windows, target_pointer_width = "64"))]
    fn small_pages_stay_consistent_after_loader_exit() {
        isolated("small_pages_stay_consistent_after_loader_exit", || {
            use rusty_alloc::{alloc, init};
            // SAFETY: this is the current thread's initialized heap. No references
            // to its fields are held across allocation, collection or thread exit.
            let (matches, installed) = unsafe {
                let owner = init::heap_box();
                assert!(!owner.is_null());
                let existing = alloc::heap_malloc(owner, 48);
                assert!(!existing.is_null());
                let adopted = std::thread::spawn(|| {
                    let loader = init::heap_box();
                    assert!(!loader.is_null());
                    let p = alloc::heap_malloc(loader, 32);
                    assert!(!p.is_null());
                    p as usize
                }).join().unwrap() as *mut u8;
                alloc::collect(true);
                let heap = (*owner).heap.get();
                let page = rusty_alloc::segment::page_of(rusty_alloc::segment::segment_of(adopted), adopted);
                let installed = (*heap).pages[4].first == page && !(*heap).pages[6].first.is_null();
                let matches = [3usize, 4, 5, 6].map(|words| {
                    let bin = rusty_alloc::bins::bin(words * 8);
                    (*heap).direct[words] == (*heap).pages[bin].first
                });
                // Each live block is released once, after its owning thread
                // has either joined or finished sampling its local queues.
                alloc::free(adopted);
                alloc::free(existing);
                (matches, installed)
            };
            assert!(installed, "expected both live size classes after adoption");
            assert_eq!(matches, [true; 4], "small allocations must select the queue front");
        });
    }

    fn w(s: &str) -> &'static [u16] {
        Vec::leak(s.encode_utf16().collect())
    }

    /// The rusty stress tests run one at a time. (The thread-exit tests, which measure the process, run in a
    /// process of their own: `isolated`.)
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `body` in a process of its own: this test binary again, with only the test `name`.
    ///
    /// The thread-exit tests measure the whole process (registered heaps, commit charge), and a thread of another
    /// test changes both: it allocates, it adopts or abandons segments, and when it starts on a just-ended thread's
    /// TEB address it can be handed that thread's recycled heap box. Isolation keeps both measurements local
    /// to this test. The child inherits the environment, including the allocator mode.
    fn isolated(name: &str, body: impl FnOnce()) {
        const MARKER: &str = "D2R_ALLOC_ISOLATED";
        if std::env::var_os(MARKER).is_some() {
            return body();
        }
        // libtest names a test by its module path without the crate name.
        let path = format!("{}::{name}", module_path!().split_once("::").map_or("", |(_, rest)| rest));
        let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .env(MARKER, "1")
            .args(["--exact", &path, "--test-threads=1", "--nocapture"])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("start the isolated test process");
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        eprint!("{stderr}");
        // A name that matches nothing would also exit 0: require the one result.
        assert!(
            out.status.success() && stdout.contains("test result: ok. 1 passed"),
            "isolated run of {path} failed ({}):
{stdout}{stderr}",
            out.status
        );
    }

    #[test]
    fn freed_memory_returns_at_once_only_while_loading() {
        isolated("freed_memory_returns_at_once_only_while_loading", || {
            let delay = || rusty_alloc::options::get(PURGE_DELAY);
            let play = delay();
            set_loading(true);
            assert_eq!(delay(), if is_rusty() { 0 } else { play });
            set_loading(false);
            assert_eq!(delay(), play);
        });
    }

    #[test]
    fn choice_table() {
        let (sys, rusty, zero, one, junk) = (w("system"), w("RUSTY"), w("0"), w("1"), w("mimalloc"));
        assert_eq!(choose(None, None), RUSTY, "default");
        assert_eq!(choose(Some(sys), None), SYSTEM);
        assert_eq!(choose(Some(w("System")), None), SYSTEM, "case-insensitive");
        assert_eq!(choose(Some(rusty), None), RUSTY);
        assert_eq!(choose(None, Some(zero)), SYSTEM, "old alias =0");
        assert_eq!(choose(None, Some(one)), RUSTY, "old alias, any other value");
        assert_eq!(choose(Some(rusty), Some(zero)), RUSTY, "D2R_ALLOC wins");
        assert_eq!(choose(Some(sys), Some(one)), SYSTEM, "D2R_ALLOC wins");
        assert_eq!(choose(Some(junk), Some(zero)), SYSTEM, "an unknown value falls through to the alias");
        assert_eq!(choose(Some(junk), None), RUSTY, "an unknown value falls through to the default");
        assert_eq!(choose(Some(w("systemx")), None), RUSTY, "whole word only");
        assert_eq!(choose(Some(&[0x0130u16, 0x73][..]), None), RUSTY, "non-ASCII never matches");
    }

    #[cfg(windows)]
    #[test]
    fn census_switch_values() {
        assert_eq!(census_value(None), None);
        assert_eq!(census_value(Some(w("0"))), None);
        assert_eq!(census_value(Some(w("1"))), Some(1));
        assert_eq!(census_value(Some(w("256"))), Some(256));
        assert_eq!(census_value(Some(w("on"))), None, "only numbers");
        assert_eq!(census_value(Some(w("-1"))), None);
    }

    #[test]
    fn env_read_without_allocation_limits() {
        // A long value does not fit the 8-unit buffer and reads as unset.
        let mut b = [0u16; 8];
        let name = wide::<32>("D2R_ALLOC_TEST_UNSET_XYZ");
        assert_eq!(read(&name, &mut b), None);
    }

    /// The process default and the off switch, read by the first allocation of a new process.
    #[test]
    fn the_switch_selects_the_allocator_of_a_new_process() {
        const CHILD: &str = "D2R_ALLOC_SWITCH_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return println!("allocator={}", if is_rusty() { "rusty" } else { "system" });
        }
        let path = format!("{}::the_switch_selects_the_allocator_of_a_new_process", module_path!().split_once("::").map_or("", |(_, rest)| rest));
        for (value, wanted) in [(None, "rusty"), (Some("system"), "system"), (Some("rusty"), "rusty"), (Some("systematically"), "rusty")] {
            let mut run = std::process::Command::new(std::env::current_exe().unwrap());
            run.env(CHILD, "1").env_remove("D2R_MIMALLOC").env_remove("D2R_ALLOC").args(["--exact", &path, "--nocapture"]);
            if let Some(v) = value {
                run.env("D2R_ALLOC", v);
            }
            let out = run.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains(&format!("allocator={wanted}")), "D2R_ALLOC={value:?}: {text}");
        }
    }

    #[test]
    fn mode_is_decided_once() {
        let m = mode();
        assert!(m & 3 == RUSTY || m & 3 == SYSTEM);
        for _ in 0..1000 {
            assert_eq!(mode(), m);
        }
        assert!(!name().is_empty());
    }

    /// rusty_alloc as a multithreaded global allocator: every thread allocates, many blocks are freed on another
    /// thread (the lock-free cross-thread free path), and sizes cover small, medium, large and over-aligned blocks.
    #[test]
    fn rusty_cross_thread_stress() {
        let _serial = serial();
        const THREADS: usize = 14; // the loader thread count of the measured join
        let sizes = [1usize, 8, 16, 24, 100, 1024, 4096, 65_536, 300_000, 4 << 20];
        let aligns = [1usize, 8, 16, 64, 4096];
        let (tx, rx) = std::sync::mpsc::channel::<(usize, usize, usize, u8)>();
        let workers: Vec<_> = (0..THREADS)
            .map(|t| {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let mut own = Vec::new();
                    for i in 0..2000 {
                        let size = sizes[(i + t) % sizes.len()];
                        let align = aligns[(i * 7 + t) % aligns.len()];
                        let layout = Layout::from_size_align(size, align).unwrap();
                        let tag = (t * 31 + i) as u8;
                        // SAFETY: non-zero size; the block is written within its size and freed with its layout.
                        unsafe {
                            let p = if i % 3 == 0 { RustyAlloc.alloc_zeroed(layout) } else { RustyAlloc.alloc(layout) };
                            assert!(!p.is_null(), "alloc {size}/{align}");
                            assert_eq!(p as usize % align, 0, "alignment {align}");
                            if i % 3 == 0 {
                                assert!(std::slice::from_raw_parts(p, size).iter().all(|&b| b == 0), "zeroed");
                            }
                            p.write_bytes(tag, size);
                            if i % 2 == 0 {
                                tx.send((p as usize, size, align, tag)).unwrap(); // freed by the main thread
                            } else if i % 5 == 1 {
                                let grown = RustyAlloc.realloc(p, layout, size * 2 + 1);
                                assert!(!grown.is_null());
                                assert!(std::slice::from_raw_parts(grown, size).iter().all(|&b| b == tag), "realloc keeps data");
                                RustyAlloc.dealloc(grown, Layout::from_size_align(size * 2 + 1, align).unwrap());
                            } else {
                                own.push((p, layout, tag));
                            }
                        }
                    }
                    for (p, layout, tag) in own {
                        // SAFETY: allocated above with this layout and not freed yet.
                        unsafe {
                            assert!(std::slice::from_raw_parts(p, layout.size()).iter().all(|&b| b == tag), "no overlap");
                            RustyAlloc.dealloc(p, layout);
                        }
                    }
                })
            })
            .collect();
        drop(tx);
        let mut foreign = 0usize;
        for (p, size, align, tag) in rx {
            // SAFETY: sent once by its allocating thread, which never touches it again.
            unsafe {
                let p = p as *mut u8;
                assert!(std::slice::from_raw_parts(p, size).iter().all(|&b| b == tag), "no overlap");
                RustyAlloc.dealloc(p, Layout::from_size_align(size, align).unwrap());
            }
            foreign += 1;
        }
        for h in workers {
            h.join().unwrap();
        }
        assert_eq!(foreign, THREADS * 1000);
    }

    /// Threads that end while other threads still free their blocks (the abandoned-segment path).
    #[test]
    fn rusty_blocks_outlive_their_thread() {
        let _serial = serial();
        let layout = Layout::from_size_align(256, 16).unwrap();
        let blocks: Vec<usize> = (0..8)
            .map(|t| {
                std::thread::spawn(move || {
                    // SAFETY: non-zero size; freed below with the same layout.
                    (0..500).map(|_| unsafe { RustyAlloc.alloc(layout) as usize }).inspect(|&p| assert_ne!(p, 0)).collect::<Vec<_>>()
                })
                .join()
                .map(|v| (t, v))
                .unwrap()
            })
            .flat_map(|(_, v)| v)
            .collect();
        for p in blocks {
            // SAFETY: each block allocated once above, by a thread that has ended.
            unsafe { RustyAlloc.dealloc(p as *mut u8, layout) }
        }
    }

    #[cfg(windows)]
    #[repr(C)]
    #[derive(Default)]
    struct MemoryCounters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[cfg(windows)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemoryCounters, cb: u32) -> i32;
        fn FlsAlloc(callback: Option<unsafe extern "system" fn(*const std::ffi::c_void)>) -> u32;
        fn FlsSetValue(index: u32, value: *const std::ffi::c_void) -> i32;
    }

    /// The number of heaps in rusty_alloc's registry. A thread's heap leaves it when the thread's exit hook abandons
    /// the heap; a heap left behind by an ended thread stays.
    fn live_heaps() -> usize {
        let mut n = 0;
        rusty_alloc::init::for_each_heap(&mut |_| n += 1);
        n
    }

    #[cfg(windows)]
    /// Whether the heap box `hb` is still registered and owned by thread `tid`.
    fn heap_registered(hb: usize, tid: usize) -> bool {
        let mut found = false;
        rusty_alloc::init::for_each_heap(&mut |h| {
            // `Heap::delayed` points at the first field of its own box, so it is the box address.
            if h.delayed as usize == hb {
                // SAFETY: the walk holds the registry lock and `hb` is registered, so the box is live; `owner_tid` is
                // written only before registration.
                found |= unsafe { (*(hb as *const rusty_alloc::init::HeapBox)).owner_tid } == tid;
            }
        });
        found
    }

    #[cfg(windows)]
    /// What a thread-exit callback saw and made (`exit_probe`): 1 when rusty_alloc's exit hook had already run on
    /// the thread (its heap slot was back at the sentinel), 2 when it had not; then the block it allocated, the heap
    /// box that allocation used and the thread id rusty_alloc gives the thread.
    static PROBE: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];
    #[cfg(windows)]
    const PROBE_BLOCK: usize = 64 << 10;
    #[cfg(windows)]
    const PROBE_FILL: u8 = 0x5A;

    #[cfg(windows)]
    /// Runs inside a thread-exit callback. It must not panic (an FLS callback is `extern "system"`), so it only
    /// records; the test thread checks.
    fn exit_probe() {
        use std::sync::atomic::Ordering::SeqCst;
        let hook_ran = rusty_alloc::init::heap_box_fast() == rusty_alloc::init::empty_heap_box_ptr();
        PROBE[0].store(if hook_ran { 1 } else { 2 }, SeqCst);
        // SAFETY: non-zero size; filled within the block; freed once by the test thread.
        let p = unsafe { RustyAlloc.alloc(Layout::from_size_align(PROBE_BLOCK, 16).unwrap()) };
        if !p.is_null() {
            // SAFETY: a live block of PROBE_BLOCK bytes.
            unsafe { p.write_bytes(PROBE_FILL, PROBE_BLOCK) };
        }
        PROBE[1].store(p as usize, SeqCst);
        PROBE[2].store(rusty_alloc::init::heap_box_fast() as usize, SeqCst);
        PROBE[3].store(rusty_alloc::init::thread_id(), SeqCst);
    }

    #[cfg(windows)]
    /// The probe's record, reset for the next run: (hook ran: 1 yes / 2 no / 0 never called, block, heap box, tid).
    fn take_probe() -> (usize, usize, usize, usize) {
        use std::sync::atomic::Ordering::SeqCst;
        let r = (PROBE[0].swap(0, SeqCst), PROBE[1].swap(0, SeqCst), PROBE[2].swap(0, SeqCst), PROBE[3].swap(0, SeqCst));
        if r.1 != 0 {
            // SAFETY: allocated once by `exit_probe` on a thread that has ended; read within the block, freed once.
            unsafe {
                let p = r.1 as *mut u8;
                assert!(std::slice::from_raw_parts(p, PROBE_BLOCK).iter().all(|&b| b == PROBE_FILL), "block intact");
                RustyAlloc.dealloc(p, Layout::from_size_align(PROBE_BLOCK, 16).unwrap());
            }
        }
        r
    }

    /// The root cause of the thread-exit leak, deterministically. rusty_alloc's exit hook is the FLS
    /// callback of a slot it creates at the process's first allocation. Windows runs a dying thread's FLS callbacks in
    /// one ascending pass over the slot indices and hands indices out lowest-free first (Wine's `RtlProcessFlsData` /
    /// `RtlFlsAlloc`, which mirror Windows), so a slot created later has its callback run after rusty_alloc's hook.
    /// Since Rust 1.98 std runs every `thread_local!` destructor from such a callback (rust-lang/rust#148799). An
    /// allocation there finds the slot reset to the sentinel and creates a new heap; unpatched rusty_alloc 2.7.0 stores
    /// it in the slot whose callback has already run, and the heap (with every segment it adopted) stays registered to
    /// a dead thread. The patched crate tears it down in a final TLS callback (`.CRT$XLY`), which the loader runs after
    /// the FLS pass. Part 1 forces the order with an FLS slot of its own, created long after rusty_alloc's; part 2 is
    /// the real-world path, a std `thread_local!` destructor (its key's order against rusty_alloc's slot depends on
    /// which was created first, so that part asserts only what the order makes testable).
    #[cfg(windows)]
    #[test]
    fn rusty_heap_created_after_exit_hook_is_released() {
        isolated("rusty_heap_created_after_exit_hook_is_released", heap_created_after_exit_hook_is_released);
    }

    #[cfg(windows)]
    fn heap_created_after_exit_hook_is_released() {
        let layout = Layout::from_size_align(256, 16).unwrap();
        // rusty_alloc's exit slot exists once any thread has a rusty heap: make sure, then create ours after it.
        // SAFETY: non-zero size; freed with the same layout.
        unsafe { RustyAlloc.dealloc(RustyAlloc.alloc(layout), layout) };
        unsafe extern "system" fn late(_value: *const std::ffi::c_void) {
            exit_probe();
        }
        // SAFETY: a callback of the FLS callback type. The slot is never freed (FlsFree would call it again).
        let slot = unsafe { FlsAlloc(Some(late)) };
        assert_ne!(slot, u32::MAX, "FlsAlloc");
        std::thread::spawn(move || {
            // SAFETY: non-zero size; freed with the same layout. The thread's heap (and its exit hook) come first.
            unsafe { RustyAlloc.dealloc(RustyAlloc.alloc(layout), layout) };
            // SAFETY: a slot of this process; any non-null value arms its callback for this thread.
            assert_ne!(unsafe { FlsSetValue(slot, std::ptr::dangling()) }, 0, "FlsSetValue");
        })
        .join()
        .unwrap();
        let (hook_ran, block, hb, tid) = take_probe();
        assert_ne!(hook_ran, 0, "the FLS callback of a slot set by the thread ran at its exit");
        assert_eq!(
            hook_ran, 1,
            "FLS order: rusty_alloc's exit hook had not run before the callback of a slot created after its own;              the root-cause hypothesis (ascending FLS pass) does not hold on this Windows"
        );
        assert!(block != 0 && hb != 0 && tid != 0, "the callback allocated from a new heap");
        assert!(!heap_registered(hb, tid), "a heap created after rusty_alloc's exit hook outlived its thread (FLS slot)");

        // Part 2: the same allocation from a std `thread_local!` destructor.
        struct Probe;
        impl Drop for Probe {
            fn drop(&mut self) {
                exit_probe();
            }
        }
        thread_local! {
            static PROBE_TLS: Probe = const { Probe };
        }
        std::thread::spawn(move || {
            // SAFETY: non-zero size; freed with the same layout.
            unsafe { RustyAlloc.dealloc(RustyAlloc.alloc(layout), layout) };
            PROBE_TLS.with(|_| {}); // registers the destructor
        })
        .join()
        .unwrap();
        let (hook_ran, block, hb, tid) = take_probe();
        assert_ne!(hook_ran, 0, "the std TLS destructor ran at thread exit");
        assert!(block != 0 && hb != 0 && tid != 0, "the destructor allocated");
        eprintln!(
            "alloc: std TLS destructors run {} rusty_alloc's exit hook",
            if hook_ran == 1 { "after" } else { "before" }
        );
        if hook_ran == 1 {
            assert!(!heap_registered(hb, tid), "a heap created by a std TLS destructor after rusty_alloc's exit hook outlived its thread");
        }
    }
    /// The process's anonymous memory in bytes, resident or swapped.
    #[cfg(not(windows))]
    fn commit() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let kib = |key: &str| status.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<usize>().ok()).unwrap();
        (kib("RssAnon:") + kib("VmSwap:")) << 10
    }

    /// The process commit charge in bytes (`PagefileUsage`).
    #[cfg(windows)]
    fn commit() -> usize {
        let mut c = MemoryCounters { cb: size_of::<MemoryCounters>() as u32, ..Default::default() };
        // SAFETY: the pseudo handle of this process and a counters struct of the stated size.
        assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) }, 0);
        c.pagefile_usage
    }

    /// The classic thread-exit trap of a global allocator on Windows: a std `thread_local!` whose destructor frees
    /// and allocates while its thread ends. rusty_alloc's own exit hook is an FLS callback (`FlsAlloc`). Its fast-path
    /// slots are const-initialised and have no destructor, so reading them never allocates. std (1.98 and later) runs
    /// its TLS destructors from its own FLS callback, usually after rusty_alloc's hook (see
    /// `rusty_heap_created_after_exit_hook_is_released`): a new allocation there re-creates a heap for the dying
    /// thread, which the patched rusty_alloc tears down in its final `.CRT$XLY` hook. Every block must stay valid and
    /// freeable on another thread, and thousands of such exits must not leave a heap behind per thread.
    ///
    /// Run in isolation and measure registered heaps before warm-up. Reuse of thread addresses can hide a leak
    /// once new threads start adopting old heaps. Measure process commit after `collect(true)` so lazy reclamation
    /// of abandoned segments does not count as a leak.
    #[test]
    fn rusty_tls_destructor_allocates_at_thread_exit() {
        isolated("rusty_tls_destructor_allocates_at_thread_exit", tls_destructor_allocates_at_thread_exit);
    }

    fn tls_destructor_allocates_at_thread_exit() {
        use std::cell::RefCell;
        use std::sync::Mutex;
        const BLOCK: usize = 64 << 10;
        const FILL: u8 = 0xA5;
        static LATE_BLOCKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        fn layout() -> Layout {
            Layout::from_size_align(BLOCK, 16).unwrap()
        }
        struct Late(Vec<usize>);
        impl Drop for Late {
            fn drop(&mut self) {
                for p in self.0.drain(..) {
                    // SAFETY: allocated by this thread with this layout, freed once.
                    unsafe { RustyAlloc.dealloc(p as *mut u8, layout()) }
                }
                // SAFETY: non-zero size; written within the block; `b` is freed here, `a` by the main thread.
                unsafe {
                    let (a, b) = (RustyAlloc.alloc(layout()), RustyAlloc.alloc(layout()));
                    assert!(!a.is_null() && !b.is_null(), "allocation inside a TLS destructor");
                    a.write_bytes(FILL, BLOCK);
                    b.write_bytes(!FILL, BLOCK);
                    RustyAlloc.dealloc(b, layout());
                    LATE_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()).push(a as usize);
                }
            }
        }
        thread_local! {
            static LATE: RefCell<Option<Late>> = const { RefCell::new(None) };
        }
        let round = |threads: usize| {
            for _ in 0..threads / 16 {
                let batch: Vec<_> = (0..16)
                    .map(|_| {
                        std::thread::spawn(|| {
                            // SAFETY: non-zero size; freed by `Late::drop` with the same layout.
                            let held = (0..4).map(|_| unsafe { RustyAlloc.alloc(layout()) as usize }).collect::<Vec<_>>();
                            assert!(held.iter().all(|&p| p != 0));
                            LATE.with(|l| *l.borrow_mut() = Some(Late(held)));
                        })
                    })
                    .collect();
                // Join returns once the thread has fully ended, after its TLS destructors and FLS callbacks.
                for h in batch {
                    h.join().unwrap();
                }
            }
            let blocks = std::mem::take(&mut *LATE_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()));
            assert_eq!(blocks.len(), threads, "every TLS destructor ran and allocated");
            for p in blocks {
                // SAFETY: allocated in a destructor of a thread that has ended; read within the block, freed once.
                unsafe {
                    assert!(std::slice::from_raw_parts(p as *const u8, BLOCK).iter().all(|&b| b == FILL), "block intact");
                    RustyAlloc.dealloc(p as *mut u8, layout());
                }
            }
        };
        const WARM_UP: usize = 256;
        const EXITS: usize = 4096;
        let heaps_before = live_heaps();
        round(WARM_UP); // segments and caches reach their steady state
        // Take every abandoned segment into this thread's heap and free the empty ones, so that the sample holds no
        // memory that is only waiting for its next user.
        rusty_alloc::alloc::collect(true);
        let before = commit();
        round(EXITS);
        let heaps_after = live_heaps();
        assert!(
            heaps_after <= heaps_before + 2,
            "{} heaps outlived their threads over {} thread exits ({heaps_before} -> {heaps_after} registered)",
            heaps_after.saturating_sub(heaps_before),
            WARM_UP + EXITS
        );
        rusty_alloc::alloc::collect(true);
        let grown = commit().saturating_sub(before);
        assert!(
            grown < 96 << 20,
            "commit grew by {} MiB over {EXITS} thread exits, after a forced collect",
            grown >> 20
        );
    }
}
