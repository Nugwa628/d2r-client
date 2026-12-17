//! Stop the client at the GPU runner time limit.
//!
//! `gpu_run.py --stop-env` passes a fresh path as `D2R_STOP_FILE` and creates the file at the cap.
//! Only when this variable is set does the world host's stop watcher start. The watcher
//! (`world_host::stop`) lets library loops (catalogue, pairs, seed) see the
//! request through `d2r_assets::stop`. A second thread then posts WM_CLOSE to this process's visible windows,
//! the same close as the window's close button, and repeats it every 2 s, at
//! most 30 times, until the process ends. Unset: nothing starts. AUTHORED test policy.

use std::time::Duration;

pub const ENV: &str = "D2R_STOP_FILE";

/// Starts the watcher and the closer when the variable is set (at most once per process).
pub fn watch() {
    use d2r_render::world_host::stop;
    let Some(path) = stop::resolve(None, std::env::var(ENV).ok().as_deref()) else { return };
    stop::watch(path);
    let _ = std::thread::Builder::new().name("stop-close".into()).spawn(|| {
        while !stop::requested() {
            std::thread::sleep(Duration::from_millis(250));
        }
        for i in 0..30 {
            let sent = close_own_windows();
            eprintln!("d2r-client stop: stop requested; WM_CLOSE to {sent} window(s) of this process (try {})", i + 1);
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

/// Without Win32 windows to enumerate (not Windows) nothing is posted: 0. The window's own close path ends the process.
#[cfg(not(windows))]
pub fn close_own_windows() -> usize {
    0
}

/// Posts WM_CLOSE to every visible top-level window of this process; the count. Also the end of a stage recording
/// (fx-stage HOOK, `offline_stage`).
#[cfg(windows)]
pub fn close_own_windows() -> usize {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: a window handle given by EnumWindows; `lparam` is the counter below, alive for the call.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() && IsWindowVisible(hwnd) != 0 && PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
                *(lparam as *mut usize) += 1;
            }
        }
        1
    }
    let mut sent = 0usize;
    // SAFETY: `each` only touches `sent` through `lparam` during this synchronous call.
    unsafe { EnumWindows(Some(each), &mut sent as *mut usize as LPARAM) };
    sent
}
