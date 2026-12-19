//! Display mode transitions, DPI sizing, VSync present-mode selection,
//! foreground/background framerate cap pacing, and Legacy Video toggle guards.

use std::time::Duration;

use d2r_ui::options::store::{self, display as disp_opts, video};

/// Default background framerate cap when the window is unfocused but still visible.
pub const DEFAULT_BACKGROUND_CAP: u32 = disp_opts::BACKGROUND_FRAMERATE_CAP_DEFAULT as u32;
/// Maximum single blocking sleep slice so background pacing never starves network ticks.
pub const MAX_NETWORK_SAFE_SLEEP: Duration = Duration::from_millis(50);
/// Redraw retry interval while the window is occluded or minimized.
pub const OCCLUDED_RETRY: Duration = Duration::from_millis(250);
/// Minimum and maximum plausible OS monitor DPI scale factors.
pub const DPI_SCALE_MIN: f64 = 0.5;
pub const DPI_SCALE_MAX: f64 = 8.0;

/// Converts a logical window size and monitor DPI scale factor into a safe physical pixel size.
///
/// Returns `None` for zero/minimized dimensions, non-finite inputs, or zero `max_dim`.
pub fn safe_dpi_physical_size(logical: [f64; 2], scale_factor: f64, max_dim: u32) -> Option<[u32; 2]> {
    if max_dim == 0
        || !scale_factor.is_finite()
        || !logical[0].is_finite()
        || !logical[1].is_finite()
        || logical[0] <= 0.0
        || logical[1] <= 0.0
    {
        return None;
    }
    let scale = scale_factor.clamp(DPI_SCALE_MIN, DPI_SCALE_MAX);
    let w = (logical[0] * scale).round();
    let h = (logical[1] * scale).round();
    if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
        return None;
    }
    let w = (w as u64).clamp(1, u64::from(max_dim)) as u32;
    let h = (h as u64).clamp(1, u64::from(max_dim)) as u32;
    Some([w, h])
}

/// Converts a stored `WindowMode` into a `winit::window::Fullscreen` target bound to `window`'s
/// active monitor (`current_monitor`), with graceful fallback from Exclusive to Borderless if the
/// monitor exposes no matching video mode.
pub fn winit_fullscreen(
    mode: disp_opts::WindowMode,
    window: Option<&winit::window::Window>,
) -> Option<winit::window::Fullscreen> {
    let monitor = window.and_then(|w| w.current_monitor().or_else(|| w.primary_monitor()));
    match mode {
        disp_opts::WindowMode::Windowed => None,
        disp_opts::WindowMode::BorderlessFullscreen => {
            Some(winit::window::Fullscreen::Borderless(monitor))
        }
        disp_opts::WindowMode::ExclusiveFullscreen => {
            if let Some(m) = monitor.as_ref() {
                let target_size = m.size();
                if let Some(video_mode) = m
                    .video_modes()
                    .filter(|vm| vm.size() == target_size)
                    .max_by_key(|vm| (vm.refresh_rate_millihertz(), vm.bit_depth()))
                {
                    return Some(winit::window::Fullscreen::Exclusive(video_mode));
                }
            }
            Some(winit::window::Fullscreen::Borderless(monitor))
        }
    }
}

/// Applies an `Alt+Enter` toggle between Windowed and the preferred fullscreen style on `window`,
/// persisting only the window-mode keys so unrelated pending Options edits are never committed.
pub fn apply_alt_enter_toggle(
    window: &winit::window::Window,
    settings: &store::Shared,
) -> disp_opts::WindowMode {
    let current = if window.fullscreen().is_some() {
        let style = settings
            .read()
            .ok()
            .and_then(|s| s.get(disp_opts::ids::FULLSCREEN_STYLE).as_str().map(str::to_owned));
        if style.as_deref() == Some("exclusive") {
            disp_opts::WindowMode::ExclusiveFullscreen
        } else {
            disp_opts::WindowMode::BorderlessFullscreen
        }
    } else {
        disp_opts::WindowMode::Windowed
    };
    let preferred_style = settings
        .read()
        .ok()
        .and_then(|s| s.get(disp_opts::ids::FULLSCREEN_STYLE).as_str().map(str::to_owned))
        .unwrap_or_else(|| "borderless".into());
    let next = current.toggled(&preferred_style);
    window.set_fullscreen(winit_fullscreen(next, Some(window)));
    if let Ok(mut s) = settings.write()
        && let Err(e) = disp_opts::save_window_mode(&mut s, next)
    {
        eprintln!("d2r-client display: window mode not persisted: {e}");
    }
    next
}

/// Chooses the `wgpu::PresentMode` for a VSync toggle and optional `D2R_CLIENT_PRESENT_MODE`
/// override, checking `supported` for explicit hardware modes (`Immediate` / `Mailbox`) and
/// falling back cleanly to `AutoNoVsync` / `AutoVsync` when unsupported.
pub fn select_present_mode(
    vsync: bool,
    env_override: Option<&str>,
    supported: &[wgpu::PresentMode],
) -> wgpu::PresentMode {
    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return match raw.to_ascii_lowercase().as_str() {
            "immediate" => {
                if supported.contains(&wgpu::PresentMode::Immediate) {
                    wgpu::PresentMode::Immediate
                } else {
                    wgpu::PresentMode::AutoNoVsync
                }
            }
            "mailbox" => {
                if supported.contains(&wgpu::PresentMode::Mailbox) {
                    wgpu::PresentMode::Mailbox
                } else {
                    wgpu::PresentMode::AutoNoVsync
                }
            }
            "novsync" => wgpu::PresentMode::AutoNoVsync,
            "fifo" | "vsync" => wgpu::PresentMode::AutoVsync,
            _ => {
                if vsync {
                    wgpu::PresentMode::AutoVsync
                } else {
                    wgpu::PresentMode::AutoNoVsync
                }
            }
        };
    }
    if vsync {
        wgpu::PresentMode::AutoVsync
    } else {
        wgpu::PresentMode::AutoNoVsync
    }
}

/// Effective FPS cap for the current focus state.
///
/// - When focused: `0` means uncapped (`None`), `1..=300` caps to that FPS.
/// - When unfocused: if `background_cap == 0`, falls back to `foreground_cap`; otherwise
///   uses `min(foreground_cap, background_cap)` when `foreground_cap > 0`, or `background_cap`
///   when foreground is uncapped.
pub fn effective_fps_cap(foreground_cap: u32, background_cap: u32, focused: bool) -> Option<u32> {
    let fg = foreground_cap.min(300);
    let bg = background_cap.min(300);
    if focused {
        (fg > 0).then_some(fg)
    } else if bg == 0 {
        (fg > 0).then_some(fg)
    } else if fg > 0 {
        Some(fg.min(bg))
    } else {
        Some(bg)
    }
}

/// Target frame period for an FPS cap (`0` -> `None`).
pub fn frame_period_for_cap(cap_fps: u32) -> Option<Duration> {
    (cap_fps > 0).then(|| Duration::from_nanos(1_000_000_000 / u64::from(cap_fps)))
}

/// Deterministic sleep duration to pace a frame against `cap_fps` given `elapsed` work time.
///
/// Returns `Duration::ZERO` when uncapped (`None`) or when the frame already met/exceeded the
/// target period. When `network_safe` is true, caps any single blocking sleep slice to
/// [`MAX_NETWORK_SAFE_SLEEP`] so network ticks are never starved.
pub fn frame_sleep_duration(
    elapsed: Duration,
    cap_fps: Option<u32>,
    network_safe: bool,
) -> Duration {
    let Some(period) = cap_fps.and_then(frame_period_for_cap) else {
        return Duration::ZERO;
    };
    let remaining = period.saturating_sub(elapsed);
    if network_safe {
        remaining.min(MAX_NETWORK_SAFE_SLEEP)
    } else {
        remaining
    }
}

/// Event-loop redraw interval for `presentation_deadline`.
///
/// Uses `ControlFlow::WaitUntil` pacing for occluded retries and unfocused background caps
/// (slower than the display refresh when VSync is active) so GPU usage drops while network
/// `Wake` events and `Focused(true)` still wake the loop immediately.
///
/// When focused and uncovered, returns `Duration::ZERO` even with VSync on so DXGI/wgpu FIFO
/// VSync paces frames natively without fighting a drifting software `WaitUntil` timer; explicit
/// foreground framerate caps are paced after present (`framecap::viewer::after_present`).
pub fn redraw_period(
    refresh: Duration,
    vsync: bool,
    foreground_cap: u32,
    background_cap: u32,
    focused: bool,
    occluded: bool,
) -> Duration {
    if occluded {
        return OCCLUDED_RETRY;
    }
    if !focused {
        if let Some(bg_period) = effective_fps_cap(foreground_cap, background_cap, false)
            .and_then(frame_period_for_cap)
        {
            if !vsync || bg_period > refresh {
                return bg_period;
            }
        }
        return Duration::ZERO;
    }
    Duration::ZERO
}

/// Reads `(vsync, foreground_cap, background_cap)` from the shared options store.
pub fn pacing_settings(settings: &store::Shared) -> (bool, u32, u32) {
    let Ok(s) = settings.read() else {
        return (true, 0, DEFAULT_BACKGROUND_CAP);
    };
    let vsync = s.get_bool(video::ids::VSYNC);
    let fg = s.get_i64(video::ids::FRAMERATE_CAP).clamp(0, 300) as u32;
    let bg = s.get_i64(disp_opts::ids::BACKGROUND_FRAMERATE_CAP).clamp(0, 300) as u32;
    (vsync, fg, bg)
}

/// Guard for the `G` legacy-graphics toggle key: blocked while any overlay screen, chat/text
/// input, Controls key capture, or blocking modal is active.
pub fn legacy_toggle_allowed(
    overlay_open: bool,
    text_focused: bool,
    capturing: bool,
    modal_open: bool,
) -> bool {
    !(overlay_open || text_focused || capturing || modal_open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::options::store::{MemBackend, Store, DOC};
    use wgpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, Immediate, Mailbox};

    #[test]
    fn dpi_physical_size_guards_zero_and_non_finite_inputs() {
        assert_eq!(safe_dpi_physical_size([0.0, 1080.0], 1.0, 8192), None);
        assert_eq!(safe_dpi_physical_size([1920.0, 0.0], 1.0, 8192), None);
        assert_eq!(safe_dpi_physical_size([-100.0, 720.0], 1.0, 8192), None);
        assert_eq!(safe_dpi_physical_size([1920.0, 1080.0], f64::NAN, 8192), None);
        assert_eq!(safe_dpi_physical_size([1920.0, 1080.0], 1.5, 0), None);
        assert_eq!(safe_dpi_physical_size([1280.0, 720.0], 1.5, 8192), Some([1920, 1080]));
        assert_eq!(safe_dpi_physical_size([1920.0, 1080.0], 2.0, 8192), Some([3840, 2160]));
        assert_eq!(safe_dpi_physical_size([4096.0, 2160.0], 4.0, 8192), Some([8192, 8192]));
    }

    #[test]
    fn present_mode_selection_handles_vsync_and_supported_overrides() {
        let all = [Fifo, Immediate, Mailbox];
        let fifo_only = [Fifo];
        assert_eq!(select_present_mode(true, None, &all), AutoVsync);
        assert_eq!(select_present_mode(false, None, &all), AutoNoVsync);
        assert_eq!(select_present_mode(true, Some("mailbox"), &all), Mailbox);
        assert_eq!(select_present_mode(true, Some("mailbox"), &fifo_only), AutoNoVsync);
        assert_eq!(select_present_mode(true, Some("immediate"), &all), Immediate);
        assert_eq!(select_present_mode(true, Some("immediate"), &fifo_only), AutoNoVsync);
        assert_eq!(select_present_mode(false, Some("fifo"), &all), AutoVsync);
        assert_eq!(select_present_mode(true, Some("novsync"), &all), AutoNoVsync);
    }

    #[test]
    fn framerate_cap_sleep_and_background_pacing_respect_uncapped_and_network_safety() {
        // 0 = uncapped when focused.
        assert_eq!(effective_fps_cap(0, 30, true), None);
        assert_eq!(frame_sleep_duration(Duration::from_millis(2), None, true), Duration::ZERO);

        // Focused positive cap computes exact remaining period.
        assert_eq!(effective_fps_cap(60, 30, true), Some(60));
        let sleep_60 = frame_sleep_duration(Duration::from_millis(5), Some(60), true);
        assert_eq!(sleep_60, Duration::from_nanos(16_666_666 - 5_000_000));
        assert_eq!(frame_sleep_duration(Duration::from_millis(20), Some(60), true), Duration::ZERO);

        // Unfocused drops uncapped foreground to background cap (30 FPS) and never raises a lower fg cap.
        assert_eq!(effective_fps_cap(0, 30, false), Some(30));
        assert_eq!(effective_fps_cap(144, 30, false), Some(30));
        assert_eq!(effective_fps_cap(20, 30, false), Some(20));
        assert_eq!(effective_fps_cap(0, 0, false), None);

        // Ultra-low background cap (e.g. 5 FPS = 200 ms) caps single blocking sleep to 50 ms so network ticks are never starved.
        assert_eq!(frame_sleep_duration(Duration::ZERO, Some(5), true), MAX_NETWORK_SAFE_SLEEP);
        assert_eq!(frame_sleep_duration(Duration::ZERO, Some(5), false), Duration::from_millis(200));

        // Redraw period: focused & uncovered returns ZERO even with VSync on so hardware FIFO VSync
        // paces natively without a drifting software timer; unfocused & occluded still pace via WaitUntil.
        let refresh_60 = Duration::from_nanos(16_666_666);
        let refresh_144 = Duration::from_micros(6_944);
        assert_eq!(redraw_period(refresh_60, true, 0, 30, true, false), Duration::ZERO);
        assert_eq!(redraw_period(refresh_144, true, 0, 30, true, false), Duration::ZERO);
        assert_eq!(redraw_period(refresh_144, false, 0, 30, true, false), Duration::ZERO);
        assert_eq!(redraw_period(refresh_60, false, 60, 30, true, false), Duration::ZERO);
        assert_eq!(
            redraw_period(refresh_144, false, 0, 30, false, false),
            Duration::from_nanos(1_000_000_000 / 30)
        );
        assert_eq!(
            redraw_period(refresh_60, true, 0, 30, false, false),
            Duration::from_nanos(1_000_000_000 / 30)
        );
        assert_eq!(
            redraw_period(refresh_60, true, 0, 144, false, false),
            Duration::ZERO,
            "unfocused cap faster than refresh with VSync on lets hardware FIFO pace without drift"
        );
        assert_eq!(redraw_period(refresh_60, true, 0, 0, false, false), Duration::ZERO);
        assert_eq!(redraw_period(refresh_144, false, 0, 30, false, true), OCCLUDED_RETRY);
        assert_eq!(redraw_period(refresh_60, true, 0, 30, true, true), OCCLUDED_RETRY);
    }

    #[test]
    fn fullscreen_windowed_and_legacy_toggle_guards_persist_cleanly() {
        assert!(legacy_toggle_allowed(false, false, false, false));
        assert!(!legacy_toggle_allowed(true, false, false, false));
        assert!(!legacy_toggle_allowed(false, true, false, false));
        assert!(!legacy_toggle_allowed(false, false, true, false));
        assert!(!legacy_toggle_allowed(false, false, false, true));

        let mut s = Store::load(Box::new(MemBackend::default()), |_| None);
        assert_eq!(disp_opts::WindowMode::from_store(&s), disp_opts::WindowMode::Windowed);
        disp_opts::save_window_mode(&mut s, disp_opts::WindowMode::BorderlessFullscreen).unwrap();
        let raw = s.read_doc(DOC).unwrap().unwrap();
        let mut backend = MemBackend::default();
        backend.docs.insert(DOC.into(), raw);
        let reloaded = Store::load(Box::new(backend), |_| None);
        assert_eq!(
            disp_opts::WindowMode::from_store(&reloaded),
            disp_opts::WindowMode::BorderlessFullscreen
        );
    }
}
