//! Clean shutdown and user-facing diagnostic dialog when the graphics device is lost.

pub const HUNG: i32 = 87;
pub const FULL: i32 = 88;

pub fn code_of(removed: Option<u32>) -> i32 {
    const OUT_OF_MEMORY: u32 = 0x8007_000E;
    if matches!(removed, Some(0 | OUT_OF_MEMORY)) { FULL } else { HUNG }
}

pub fn notice(code: i32) -> Option<&'static str> {
    match code {
        HUNG => Some("The graphics card stopped responding, so the game had to close.\n\nPlease start the client again. If it keeps happening, restart the PC first."),
        FULL => Some("The graphics card ran out of memory, so the game had to close.\n\nPlease start the client again. Closing other programs that use the graphics card can help."),
        _ => None,
    }
}

pub fn ending(event_loop: &winit::event_loop::ActiveEventLoop) -> bool {
    let ending = cfg!(all(windows, feature = "world")) && lost::seen();
    if ending {
        event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(50)));
    }
    ending
}

pub fn hold() {
    while lost::seen() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(not(all(windows, feature = "world")))]
mod lost {
    pub fn seen() -> bool {
        false
    }
    pub fn watch() {}
}
pub use lost::watch;

#[cfg(all(windows, feature = "world"))]
mod lost {
    use d2r_render::card_lost;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    const DEADLINE: Duration = Duration::from_secs(8);
    const LEAVE: Duration = Duration::from_secs(2);
    const LEAVE_ON_ITS_WAY: Duration = Duration::from_millis(500);

    static WATCHED: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    pub fn seen() -> bool {
        WATCHED.load(Relaxed) && card_lost::is_lost()
    }

    pub fn watch() {
        if WATCHED.load(Relaxed) {
            return;
        }
        let started = std::thread::Builder::new().name("graphics card lost".into()).spawn(|| end(&card_lost::wait()));
        WATCHED.store(started.is_ok(), Relaxed);
    }

    fn terminate(code: i32) -> ! {
        // SAFETY: current process pseudo-handle; terminates immediately without running driver detach handlers.
        unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::abort()
    }

    fn end(why: &str) {
        let started = Instant::now();
        let _ = std::thread::Builder::new().name("graphics card lost, latest end".into()).spawn(move || {
            std::thread::sleep(DEADLINE);
            terminate(super::HUNG);
        });
        println!("graphics card lost: {why}; releasing device and exiting");
        let left = crate::presentation::leave_game(LEAVE);
        if left == Some(true) {
            std::thread::sleep(LEAVE_ON_ITS_WAY);
        }
        println!("graphics card lost: {}", match left {
            Some(true) => "left the game cleanly",
            Some(false) => "network thread did not finish leaving in time",
            None => "no game was open",
        });
        d2r_render::loss::block(why);
        let _ = d2r_render::loss::take_lines();
        for line in d2r_render::loss::record() {
            println!("graphics card record: {line}");
        }
        let code = super::code_of(d2r_render::loss::removed_reason());
        if code == super::HUNG {
            d2r_render::dred::remember(&d2r_render::dred::default_dir());
        }
        println!("graphics card lost: exiting {:.0} ms after loss, code {code}", started.elapsed().as_secs_f64() * 1e3);
        eprintln!("d2r-client: FATAL the graphics card was lost ({why}); exiting with code {code}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        if std::env::var_os(crate::stablepath::CHILD).is_none() {
            tell_from_another_process(code);
        }
        terminate(code)
    }

    fn tell_from_another_process(code: i32) {
        // Clear HANDLE_FLAG_INHERIT on standard handles so the notice child does not keep launcher pipes open.
        for which in [-10i32, -11, -12] {
            // SAFETY: current process standard handle (or invalid handle, which is ignored).
            unsafe { SetHandleInformation(GetStdHandle(which as u32), 1, 0) };
        }
        let quiet = std::process::Stdio::null;
        let started = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe).arg(super::NOTICE_VERB).arg(code.to_string()).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn()
        });
        if let Err(e) = started {
            eprintln!("d2r-client: no message is shown: {e}");
        }
    }
}

const NOTICE_VERB: &str = "graphics-card-lost";

pub fn notice_run() -> bool {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(NOTICE_VERB) {
        return false;
    }
    if let Some(code) = args.next().and_then(|c| c.parse().ok()) {
        show(code);
    }
    true
}

pub fn show(code: i32) {
    let Some(text) = notice(code) else { return };
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const MB_OK: u32 = 0x0000_0000;
        const MB_ICONERROR: u32 = 0x0000_0010;
        const MB_SETFOREGROUND: u32 = 0x0001_0000;
        const MB_TOPMOST: u32 = 0x0004_0000;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (text, caption) = (wide(text), wide("d2r-client"));
        // SAFETY: both strings are NUL-terminated and live across the call; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST) };
    }
    #[cfg(not(windows))]
    eprintln!("d2r-client: {text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_card_exit_codes_and_notices() {
        assert_eq!(code_of(Some(0x887A_0006)), HUNG);
        assert_eq!(code_of(Some(0x887A_0005)), HUNG);
        assert_eq!(code_of(None), HUNG);
        assert_eq!(code_of(Some(0)), FULL);
        assert_eq!(code_of(Some(0x8007_000E)), FULL);
        assert!(notice(HUNG).unwrap().contains("stopped responding"));
        assert!(notice(FULL).unwrap().contains("ran out of memory"));
        for code in [0, 1, 75, 101] {
            assert_eq!(notice(code), None);
        }
    }
}
