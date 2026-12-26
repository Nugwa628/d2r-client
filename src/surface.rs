//! A surface reconfiguration that survives a submit on another thread.
//!
//! `Surface::configure` waits for the GPU to finish its work and then requires an empty queue. A loader thread that
//! submits in that moment (uploads, effect pipelines) makes it fail with "Failed to wait for GPU to come idle before
//! reconfiguring the Surface". The error went to the device's uncaptured-error handler, whose events are sticky:
//! every later world frame failed, the loading screen never ended and the frame watchdog closed the client after
//! 120 s. A failed configuration leaves the old one in place, so retry the call.

/// The text of the one error that is retried (wgpu-core `ConfigureSurfaceError::GpuWaitTimeout`).
const RACE: &str = "come idle before reconfiguring";
/// HOST POLICY: how long the retries may take in all before the earlier configuration is kept.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Returns true when a surface configuration has non-zero width and height.
/// Passing `0x0` (for example while a window is minimized) fails wgpu validation.
pub fn extent_valid(width: u32, height: u32) -> bool {
    width > 0 && height > 0
}

/// Configures `surface`; true when the configuration is in place. A failure for any other reason reaches the
/// device's error handler as before. Skips configuration safely when the extent is `0x0` (minimized).
pub fn configure(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> bool {
    #[cfg(d2r_world_host)]
    d2r_render::world_host::frame_end::wait();
    if !extent_valid(config.width, config.height) {
        return false;
    }
    let begun = std::time::Instant::now();
    let mut tries = 0u32;
    loop {
        tries += 1;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        surface.configure(device, config);
        match pollster::block_on(scope.pop()) {
            None => {
                if tries > 1 {
                    println!("d2r-client surface: configured at try {tries} after {:.0} ms (a loader thread submitted during the earlier tries)", begun.elapsed().as_secs_f64() * 1e3);
                }
                return true;
            }
            Some(e) if e.to_string().contains(RACE) => {
                if begun.elapsed() >= BUDGET {
                    println!("d2r-client surface: not configured after {tries} tries in {:.1} s (loader threads keep submitting); the earlier configuration stays, the next frame asks again", begun.elapsed().as_secs_f64());
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Some(e) if retry_any_on() => {
                // Any other configure error was made once more outside the scope and not named. wgpu-core
                // drops the surface's earlier presentation before the platform swap chain is made (and when an
                // acquired frame is still alive), so a failure there leaves the surface unconfigured, and the next
                // `get_current_texture` returns `Validation`.
                // The error is now named (first and last try) and retried within the same budget; only the last try goes
                // outside the scope, as before. `D2R_SURFACE_RETRY_ANY=0`: the earlier single retry.
                let text = e.to_string();
                if tries == 1 || begun.elapsed() >= BUDGET {
                    eprintln!("d2r-client surface pfcrash: configure try {tries} failed ({:.0} ms): {}", begun.elapsed().as_secs_f64() * 1e3, text.replace('\n', " | "));
                }
                if begun.elapsed() >= BUDGET {
                    surface.configure(device, config);
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            Some(_) => {
                // Not the submit race: made once more outside the scope, so the device's handler sees it as before.
                surface.configure(device, config);
                return false;
            }
        }
    }
}

/// Other configure errors are named and retried (see [`configure`]); `D2R_SURFACE_RETRY_ANY=0` off.
fn retry_any_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| retry_any_for(std::env::var("D2R_SURFACE_RETRY_ANY").ok().as_deref()))
}

fn retry_any_for(v: Option<&str>) -> bool {
    v.map(str::trim) != Some("0")
}

#[cfg(test)]
mod behavior_tests {
    #[test]
    fn retry_any_switch() {
        assert!(super::retry_any_for(None));
        assert!(!super::retry_any_for(Some("0")));
    }

    #[test]
    fn zero_extent_surface_configure_is_rejected() {
        assert!(!super::extent_valid(0, 0));
        assert!(!super::extent_valid(0, 1080));
        assert!(!super::extent_valid(1920, 0));
        assert!(super::extent_valid(1, 1));
        assert!(super::extent_valid(1920, 1080));
    }

    /// Direct `Surface::configure` calls outside this file, with the reason each one may stay.
    const DIRECT: [(&str, usize, &str); 2] = [
        ("cinema.rs", 2, "its own device, which no loader thread shares"),
        ("realm_ui.rs", 1, "only with the retry switched off (surface_ready_on)"),
    ];

    /// Calls of `configure` on something named `..surface` (comments and line breaks do not hide one).
    fn direct_calls(text: &str) -> usize {
        let code: String = text.lines().map(|l| l.split("//").next().unwrap_or("")).flat_map(str::split_whitespace).collect();
        code.match_indices(".configure(").filter(|(at, _)| code[..*at].ends_with("surface")).count()
    }

    #[test]
    fn a_direct_surface_configure_is_named_and_explained() {
        assert_eq!(direct_calls("self.surface\n    .configure(&d, &c); // surface.configure(x)\ncrate::surface::configure(&s, &d, &c);"), 1);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut dirs, mut found, mut files) = (vec![root.clone()], Vec::new(), 0);
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files += 1;
                    let name = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                    let n = direct_calls(&std::fs::read_to_string(&path).unwrap());
                    if n > 0 && name != "surface.rs" {
                        found.push((name, n));
                    }
                }
            }
        }
        found.sort();
        assert!(files > 50, "sources not found");
        let allowed: Vec<_> = DIRECT.iter().map(|(name, n, _)| (name.to_string(), *n)).collect();
        assert_eq!(found, allowed, "use crate::surface::configure (it retries when a loader thread submits), or explain the call in DIRECT");
    }
}

/// Display sleep and changes in display mode, scaling or input can temporarily invalidate the surface.
/// By default the window logs the wgpu error, skips frames and retries configuration with backoff.
/// `D2R_SURFACE_RECOVER=0`: the error closes the window, as before.
pub fn recover_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| recover_for(std::env::var("D2R_SURFACE_RECOVER").ok().as_deref()))
}

fn recover_for(v: Option<&str>) -> bool {
    v.map(str::trim) != Some("0")
}

/// The acquire inside a Validation error scope (switch on), so a failed acquire is named here and does
/// not reach the device's uncaptured-error handler (whose health mark is sticky for the world device).
pub fn acquire_named(surface: &wgpu::Surface<'_>, device: &wgpu::Device) -> (wgpu::CurrentSurfaceTexture, Option<String>) {
    acquire_fast(surface, device, true)
}

/// Acquires the next swapchain texture, avoiding the per-frame `push_error_scope` +
/// `pollster::block_on(scope.pop())` roundtrip on healthy steady-state frames when `scoped == false`.
/// Transitions (first frame, resize, occlusion, focus change, or active surface recovery) pass
/// `scoped == true` so any unconfigured-surface validation error is still captured and named.
pub fn acquire_fast(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    scoped: bool,
) -> (wgpu::CurrentSurfaceTexture, Option<String>) {
    #[cfg(d2r_world_host)]
    d2r_render::world_host::frame_end::wait();
    if !scoped || !recover_on() {
        return (surface.get_current_texture(), None);
    }
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let texture = surface.get_current_texture();
    let error = pollster::block_on(scope.pop()).map(|e| e.to_string().replace('\n', " | "));
    (texture, error)
}

/// Returns whether the next acquire should wrap `get_current_texture` in a Validation error scope.
/// Override via `D2R_ACQUIRE_SCOPE=always|1` (force every frame) or `D2R_ACQUIRE_SCOPE=never|0`.
pub fn acquire_scope_needed(healthy: bool, recovering: bool) -> bool {
    static MODE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let env = MODE.get_or_init(|| std::env::var("D2R_ACQUIRE_SCOPE").ok()).as_deref();
    acquire_scope_for(recover_on(), healthy, recovering, env)
}

pub(crate) fn acquire_scope_for(recover: bool, healthy: bool, recovering: bool, env: Option<&str>) -> bool {
    if !recover {
        return false;
    }
    match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "always" | "on" | "true") => true,
        Some("0" | "never" | "off" | "false") => false,
        _ => !healthy || recovering,
    }
}

fn frame_latency_env() -> Option<&'static str> {
    static ENV: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ENV.get_or_init(|| std::env::var("D2R_FRAME_LATENCY").ok()).as_deref()
}

/// Requests at least `3` (`min_image_count = 4`, driver-clamped by `wgpu-core`) on Wayland because fullscreen direct scanout holds both the scanned-out and queued atomic-flip buffers (2 buffers), avoiding swapchain starvation and enabling CPU/GPU pipelining.
pub(crate) fn default_frame_latency(is_wayland: bool, default: u32) -> u32 {
    if is_wayland { default.max(3) } else { default }
}

pub(crate) fn frame_latency_for_platform(env: Option<&str>, is_wayland: bool, default: u32) -> u32 {
    frame_latency_for(env, default_frame_latency(is_wayland, default))
}

/// Resolves `D2R_FRAME_LATENCY` (1..=3) for `window`, using the Wayland-aware default latency when unset.
pub fn frame_latency_for_window(window: &winit::window::Window, default: u32) -> u32 {
    frame_latency_for_platform(
        frame_latency_env(),
        crate::display::is_wayland_window(window),
        default,
    )
}

pub(crate) fn frame_latency_for(env: Option<&str>, default: u32) -> u32 {
    env.and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(default)
        .clamp(1, 3)
}

/// One scoped configuration (no retry budget: the recovery loop below paces the tries, so a sleeping
/// display never holds the event loop). `Err` carries the wgpu error text.
pub fn configure_once(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> Result<(), String> {
    #[cfg(d2r_world_host)]
    d2r_render::world_host::frame_end::wait();
    if !extent_valid(config.width, config.height) {
        return Err("surface extent is zero (minimized)".into());
    }
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(device, config);
    match pollster::block_on(scope.pop()) {
        None => Ok(()),
        Some(e) => Err(e.to_string().replace('\n', " | ")),
    }
}

/// A window surface that cannot be drawn to. Reconfiguration tries back off from 100 ms, doubling to
/// 2 s (HOST POLICY); every distinct error text is named once (at most 8).
#[derive(Debug)]
pub struct SurfaceLoss {
    since: std::time::Instant,
    tries: u32,
    next_try: std::time::Instant,
    named: Vec<String>,
    recovered: bool,
}

impl SurfaceLoss {
    const FIRST: std::time::Duration = std::time::Duration::from_millis(100);
    const CAP: std::time::Duration = std::time::Duration::from_secs(2);

    pub fn new(now: std::time::Instant) -> Self {
        crate::diag::emit_stderr(
            crate::diag::Category::Surface,
            crate::diag::Level::Warn,
            "surface_loss begin",
        );
        if crate::diag::perf_log::is_enabled() {
            crate::diag::perf_log::write_line(format!(
                "{} +{}ms EVENT surface_loss begin",
                crate::diag::utc_iso_now(),
                crate::diag::uptime_ms(),
            ));
        }
        Self { since: now, tries: 0, next_try: now, named: Vec::new(), recovered: false }
    }
    /// The wait after `tries` failed reconfigurations.
    pub(crate) fn backoff(tries: u32) -> std::time::Duration {
        Self::FIRST.saturating_mul(1u32 << tries.min(5)).min(Self::CAP)
    }
    /// A reconfiguration is due.
    pub fn due(&self, now: std::time::Instant) -> bool {
        now >= self.next_try
    }
    /// One reconfiguration was tried and the surface is still unavailable; returns the wait until the next try.
    pub fn failed(&mut self, now: std::time::Instant) -> std::time::Duration {
        let wait = Self::backoff(self.tries);
        self.tries = self.tries.saturating_add(1);
        self.next_try = now + wait;
        wait
    }
    /// The wait until the next reconfiguration (zero when due).
    pub fn wait(&self, now: std::time::Instant) -> std::time::Duration {
        self.next_try.saturating_duration_since(now)
    }
    /// True the first time `text` is seen (so it is logged once); at most 8 texts are kept.
    pub fn first_time(&mut self, text: &str) -> bool {
        if self.named.iter().any(|t| t == text) || self.named.len() >= 8 {
            return false;
        }
        self.named.push(text.to_string());
        crate::diag::record(
            crate::diag::Category::Surface,
            crate::diag::Level::Warn,
            &format!("surface_loss error: {text}"),
        );
        true
    }
    pub fn record_recovery(&mut self, now: std::time::Instant) {
        if self.recovered {
            return;
        }
        self.recovered = true;
        let ms = self.elapsed(now).as_millis();
        let tries = self.tries;
        let msg = format!("surface_loss recovered after {ms}ms tries={tries}");
        crate::diag::emit_stderr(crate::diag::Category::Surface, crate::diag::Level::Info, &msg);
        if crate::diag::perf_log::is_enabled() {
            crate::diag::perf_log::write_line(format!(
                "{} +{}ms EVENT {msg}",
                crate::diag::utc_iso_now(),
                crate::diag::uptime_ms(),
            ));
        }
    }
    pub fn tries(&self) -> u32 {
        self.tries
    }
    pub fn elapsed(&self, now: std::time::Instant) -> std::time::Duration {
        now.saturating_duration_since(self.since)
    }
}

#[cfg(test)]
mod loss_tests {
    use super::SurfaceLoss;
    use std::time::{Duration, Instant};

    #[test]
    fn recover_switch() {
        assert!(super::recover_for(None));
        assert!(super::recover_for(Some("1")));
        assert!(!super::recover_for(Some(" 0")));
    }

    #[test]
    fn acquire_scope_skips_healthy_steady_state_frames_and_guards_transitions() {
        // Steady-state healthy frame skips validation scope roundtrip.
        assert!(!super::acquire_scope_for(true, true, false, None));
        // Unhealthy (startup/resize/focus/occlusion) or active recovery wraps in validation scope.
        assert!(super::acquire_scope_for(true, false, false, None));
        assert!(super::acquire_scope_for(true, true, true, None));
        // Explicit overrides work as expected.
        assert!(super::acquire_scope_for(true, true, false, Some("always")));
        assert!(!super::acquire_scope_for(true, false, true, Some("never")));
        assert!(!super::acquire_scope_for(false, false, true, None));
    }

    #[test]
    fn frame_latency_clamps_override_within_valid_range() {
        assert_eq!(super::frame_latency_for(None, 2), 2);
        assert_eq!(super::frame_latency_for(Some("3"), 2), 3);
        assert_eq!(super::frame_latency_for(Some("1"), 2), 1);
        assert_eq!(super::frame_latency_for(Some("0"), 2), 1);
        assert_eq!(super::frame_latency_for(Some("8"), 2), 3);
        assert_eq!(super::frame_latency_for(Some("bad"), 2), 2);
    }

    #[test]
    fn wayland_frame_latency_defaults_to_three_and_honors_override() {
        assert_eq!(super::default_frame_latency(false, 2), 2);
        assert_eq!(super::default_frame_latency(true, 2), 3);
        assert_eq!(super::default_frame_latency(true, 1), 3);
        assert_eq!(super::frame_latency_for_platform(None, false, 2), 2);
        assert_eq!(super::frame_latency_for_platform(None, false, 0), 1);
        assert_eq!(super::frame_latency_for_platform(None, true, 2), 3);
        assert_eq!(super::frame_latency_for_platform(None, true, 1), 3);
        assert_eq!(super::frame_latency_for_platform(Some(""), true, 2), 3);
        assert_eq!(super::frame_latency_for_platform(Some(""), false, 2), 2);
        assert_eq!(super::frame_latency_for_platform(Some("1"), true, 2), 1);
        assert_eq!(super::frame_latency_for_platform(Some("2"), true, 2), 2);
        assert_eq!(super::frame_latency_for_platform(Some(" 2 "), true, 2), 2);
        assert_eq!(super::frame_latency_for_platform(Some("3"), true, 2), 3);
        assert_eq!(super::frame_latency_for_platform(Some("9"), true, 2), 3);
        assert_eq!(super::frame_latency_for_platform(Some("0"), true, 2), 1);
        assert_eq!(super::frame_latency_for_platform(Some("invalid"), true, 2), 3);
        assert_eq!(super::frame_latency_for_platform(Some("invalid"), false, 2), 2);
    }

    #[test]
    fn surface_loss_backs_off_to_two_seconds_and_names_each_error_once() {
        let t0 = Instant::now();
        let mut loss = SurfaceLoss::new(t0);
        assert!(loss.due(t0), "the first reconfiguration is made at once");
        let waits: Vec<u128> = (0..8).map(|_| loss.failed(t0).as_millis()).collect();
        assert_eq!(waits, [100, 200, 400, 800, 1600, 2000, 2000, 2000]);
        assert_eq!(loss.tries(), 8);
        assert!(!loss.due(t0 + Duration::from_millis(1999)));
        assert!(loss.due(t0 + Duration::from_secs(2)));
        assert_eq!(loss.wait(t0 + Duration::from_millis(1500)), Duration::from_millis(500));
        assert!(loss.first_time("Surface is not configured for presentation"));
        assert!(!loss.first_time("Surface is not configured for presentation"));
        for i in 0..10 {
            loss.first_time(&format!("e{i}"));
        }
        assert!(!loss.first_time("another"), "at most 8 distinct texts are named");
        assert_eq!(loss.elapsed(t0 + Duration::from_secs(3)), Duration::from_secs(3));
    }

    #[test]
    fn surface_loss_records_begin_and_recovery_breadcrumbs() {
        let t0 = Instant::now();
        let mut loss = SurfaceLoss::new(t0);
        loss.failed(t0);
        loss.record_recovery(t0 + Duration::from_millis(250));
        loss.record_recovery(t0 + Duration::from_millis(500));

        let mut dump = String::new();
        for _ in 0..32 {
            dump.clear();
            crate::diag::try_dump_state(&mut dump);
            if !dump.contains("breadcrumbs: <locked>") {
                break;
            }
            std::thread::yield_now();
        }
        assert!(dump.contains("SURFACE surface_loss begin"), "{dump}");
        assert!(dump.contains("SURFACE surface_loss recovered after 250ms tries=1"), "{dump}");
    }
}
