//! Display mode transitions, DPI sizing, VSync present-mode selection,
//! foreground/background framerate cap pacing, and Legacy Video toggle guards.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use d2r_ui::options::store::{self, display as disp_opts, video};
use winit::dpi::{PhysicalSize, Size};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// Keeps the pointer's place in `cursor` while a loading screen or another screen owns the input: no event repeats it
/// for a mouse at rest, so the first click after that needs it.
pub fn track_cursor(cursor: &mut [f32; 2], event: &winit::event::WindowEvent) {
    match event {
        winit::event::WindowEvent::CursorMoved { position, .. } => *cursor = [position.x as f32, position.y as f32],
        winit::event::WindowEvent::CursorLeft { .. } => *cursor = [-1., -1.],
        _ => {}
    }
}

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
    #[cfg(d2r_world_host)]
    d2r_render::world_host::frame_end::wait();
    window.set_fullscreen(winit_fullscreen(next, Some(window)));
    if let Ok(mut s) = settings.write()
        && let Err(e) = disp_opts::save_window_mode(&mut s, next)
    {
        eprintln!("d2r-client display: window mode not persisted: {e}");
    }
    next
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentModeOverride {
    Immediate,
    Mailbox,
    NoVsync,
    Fifo,
}

impl PresentModeOverride {
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase).as_deref() {
            Some("immediate") => Some(Self::Immediate),
            Some("mailbox") => Some(Self::Mailbox),
            Some("novsync") => Some(Self::NoVsync),
            Some("fifo" | "vsync") => Some(Self::Fifo),
            _ => None,
        }
    }

    pub fn is_uncapped(self) -> bool {
        matches!(self, Self::Immediate | Self::Mailbox | Self::NoVsync)
    }

    pub fn is_fifo(self) -> bool {
        matches!(self, Self::Fifo)
    }

    /// Resolves this override against `supported`, returning `Err(wanted)` if an explicit hardware mode is unavailable.
    pub fn resolve(self, supported: &[wgpu::PresentMode]) -> Result<wgpu::PresentMode, wgpu::PresentMode> {
        let wanted = match self {
            Self::Immediate => wgpu::PresentMode::Immediate,
            Self::Mailbox => wgpu::PresentMode::Mailbox,
            Self::NoVsync => wgpu::PresentMode::AutoNoVsync,
            Self::Fifo => wgpu::PresentMode::Fifo,
        };
        if matches!(wanted, wgpu::PresentMode::AutoNoVsync | wgpu::PresentMode::Fifo) || supported.contains(&wanted) {
            Ok(wanted)
        } else {
            Err(wanted)
        }
    }
}

pub fn present_mode_override() -> Option<PresentModeOverride> {
    static MODE: OnceLock<Option<PresentModeOverride>> = OnceLock::new();
    *MODE.get_or_init(|| PresentModeOverride::parse(std::env::var("D2R_CLIENT_PRESENT_MODE").ok().as_deref()))
}

/// Chooses the `wgpu::PresentMode` for a VSync toggle and optional `D2R_CLIENT_PRESENT_MODE` override, falling back to `Fifo` when an explicit hardware mode is unsupported.
pub fn select_present_mode(
    vsync: bool,
    env_override: Option<&str>,
    supported: &[wgpu::PresentMode],
) -> wgpu::PresentMode {
    match PresentModeOverride::parse(env_override) {
        Some(ov) => ov.resolve(supported).unwrap_or(wgpu::PresentMode::Fifo),
        None => {
            if vsync {
                wgpu::PresentMode::Fifo
            } else {
                wgpu::PresentMode::AutoNoVsync
            }
        }
    }
}

/// Chooses the initial `wgpu::PresentMode`, caching `D2R_CLIENT_PRESENT_MODE` once while keeping `vsync = true` tear-free (`Fifo`).
pub fn initial_present_mode(vsync: bool, supported: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    match present_mode_override() {
        Some(ov) => ov.resolve(supported).unwrap_or(wgpu::PresentMode::Fifo),
        None => {
            if vsync {
                wgpu::PresentMode::Fifo
            } else {
                wgpu::PresentMode::AutoNoVsync
            }
        }
    }
}

/// Returns `true` when `window` is backed by a native Wayland surface.
pub fn is_wayland_window(window: &Window) -> bool {
    window
        .window_handle()
        .is_ok_and(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)))
}

fn pre_present_notify_env() -> Option<&'static str> {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    ENV.get_or_init(|| std::env::var("D2R_PRE_PRESENT_NOTIFY").ok()).as_deref()
}

/// Enables `Window::pre_present_notify()` via `D2R_PRE_PRESENT_NOTIFY`; on Wayland, skipping it while focused prevents `wl_surface::frame` serialization/30 FPS fullscreen locks and VSync-off throttling, while keeping it when unfocused lets Mutter suspend `wl_callback::done` on minimized/hidden/other-workspace windows where `winit` provides no occlusion signal.
pub fn should_pre_present_notify(is_wayland: bool, focused: bool, env_override: Option<&str>) -> bool {
    match env_override.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "true" | "on" | "always") => true,
        Some("0" | "false" | "off" | "never") => false,
        _ => !is_wayland || !focused,
    }
}

/// Returns whether Wayland `wl_surface::frame` throttling is active for `window` at the current focus state.
pub fn is_wayland_frame_throttled(window: &Window, focused: bool) -> bool {
    is_wayland_window(window) && should_pre_present_notify(true, focused, pre_present_notify_env())
}

/// Invokes `window.pre_present_notify()` when enabled for `window`'s backend, focus state, and environment.
pub fn pre_present_notify(window: &Window, focused: bool) {
    if should_pre_present_notify(is_wayland_window(window), focused, pre_present_notify_env()) {
        window.pre_present_notify();
    }
}

/// Maps a zero redraw period to `None` (`ControlFlow::Wait`) when Wayland `wl_surface::frame` gating is active so `winit` sleeps until `wl_callback::done` instead of busy-spinning on `ControlFlow::WaitUntil(now)` with a 0 ms timeout.
pub fn zero_period_deadline(now: Instant, wayland_frame_throttled: bool) -> Option<Instant> {
    if wayland_frame_throttled { None } else { Some(now) }
}

/// Schedules the next paced redraw for `FRAME`-driven loops so `about_to_wait` only calls `request_redraw()` when `now >= next_frame` (avoiding cancelling `WaitUntil` with a ping).
pub fn poll_paced_redraw(next_frame: &mut Option<Instant>, now: Instant, period: Duration) -> (bool, Instant) {
    let due = next_frame.unwrap_or(now);
    if now < due {
        return (false, due);
    }
    let next = now + period;
    *next_frame = Some(next);
    (true, next)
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

const MINIMIZE_RECHECK_INTERVAL: Duration = OCCLUDED_RETRY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedWindowState {
    inner_size: PhysicalSize<u32>,
    minimized: Option<bool>,
    visible: Option<bool>,
    occluded: bool,
    focused: bool,
    explicitly_hidden: bool,
    pending_minimize_recheck: Option<Instant>,
}

impl CachedWindowState {
    pub fn new(
        inner_size: PhysicalSize<u32>,
        minimized: Option<bool>,
        visible: Option<bool>,
        focused: bool,
    ) -> Self {
        Self {
            inner_size,
            minimized,
            visible,
            occluded: false,
            focused,
            explicitly_hidden: false,
            pending_minimize_recheck: None,
        }
    }

    pub fn from_window(window: &Window) -> Self {
        Self::new(
            window.inner_size(),
            window.is_minimized(),
            window.is_visible(),
            window.has_focus(),
        )
    }

    pub fn inner_size(&self) -> PhysicalSize<u32> {
        self.inner_size
    }

    pub fn is_minimized(&self) -> Option<bool> {
        self.minimized
    }

    pub fn is_visible(&self) -> Option<bool> {
        self.visible
    }

    pub fn is_occluded(&self) -> bool {
        self.occluded
    }

    pub fn has_focus(&self) -> bool {
        self.focused
    }

    pub fn next_recheck_deadline(&self) -> Option<Instant> {
        self.pending_minimize_recheck
    }

    pub fn frame_visible(&self) -> bool {
        !self.occluded
            && self.minimized != Some(true)
            && self.visible != Some(false)
            && self.inner_size.width != 0
            && self.inner_size.height != 0
    }

    pub fn sync_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
    }

    fn needs_minimize_recheck(&self) -> bool {
        !self.focused || self.minimized == Some(true)
    }

    fn update_recheck_schedule(&mut self, now: Instant) {
        if self.needs_minimize_recheck() {
            if self.pending_minimize_recheck.is_none() {
                self.pending_minimize_recheck = Some(now + MINIMIZE_RECHECK_INTERVAL);
            }
        } else {
            self.pending_minimize_recheck = None;
        }
    }

    fn sync_visible_monotonic(&mut self, queried: Option<bool>) {
        if self.explicitly_hidden {
            return;
        }
        match (self.visible, queried) {
            (_, Some(true)) => self.visible = Some(true),
            (Some(true), Some(false)) => {}
            _ => self.visible = queried,
        }
    }

    pub fn on_resized(&mut self, size: PhysicalSize<u32>) {
        self.inner_size = size;
        if size.width == 0 || size.height == 0 {
            self.minimized = Some(true);
        } else if self.minimized == Some(true) {
            self.minimized = Some(false);
        }
        if !self.needs_minimize_recheck() {
            self.pending_minimize_recheck = None;
        }
    }

    pub fn on_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        // X11 delivers Occluded from VisibilityNotify right before winit promotes YesWait to Yes.
        if !self.explicitly_hidden && self.visible == Some(false) {
            self.visible = Some(true);
        }
        if !occluded && self.minimized == Some(true) && self.inner_size.width > 0 && self.inner_size.height > 0 {
            self.minimized = Some(false);
            if !self.needs_minimize_recheck() {
                self.pending_minimize_recheck = None;
            }
        }
    }

    pub fn on_focused(&mut self, focused: bool, now: Instant) {
        self.focused = focused;
        if focused {
            self.occluded = false;
            if self.inner_size.width > 0 && self.inner_size.height > 0 && self.minimized == Some(true) {
                self.minimized = Some(false);
            }
        }
        self.update_recheck_schedule(now);
    }

    pub fn on_visible_changed(&mut self, visible: bool) {
        self.explicitly_hidden = !visible;
        self.visible = Some(visible);
    }

    pub fn on_minimized_changed(&mut self, minimized: bool, now: Instant) {
        self.minimized = Some(minimized);
        self.update_recheck_schedule(now);
    }

    pub fn refresh_from_window_with(
        &mut self,
        now: Instant,
        inner_size: PhysicalSize<u32>,
        minimized: Option<bool>,
        visible: Option<bool>,
        focused: bool,
    ) {
        self.inner_size = inner_size;
        self.focused = focused;
        self.minimized = if inner_size.width == 0 || inner_size.height == 0 {
            Some(true)
        } else if focused && minimized == Some(true) {
            Some(false)
        } else {
            minimized
        };
        self.sync_visible_monotonic(visible);
        self.update_recheck_schedule(now);
    }

    pub fn refresh_from_window(&mut self, window: &Window, now: Instant) {
        self.refresh_from_window_with(
            now,
            window.inner_size(),
            window.is_minimized(),
            window.is_visible(),
            window.has_focus(),
        );
    }

    pub fn on_resized_event_with(
        &mut self,
        size: PhysicalSize<u32>,
        now: Instant,
        query_minimized: impl FnOnce() -> Option<bool>,
        query_visible: impl FnOnce() -> Option<bool>,
    ) {
        self.on_resized(size);
        if size.width > 0 && size.height > 0 {
            if !self.focused {
                self.minimized = query_minimized();
            }
            self.sync_visible_monotonic(query_visible());
        }
        self.update_recheck_schedule(now);
    }

    pub fn on_resized_event(&mut self, window: &Window, size: PhysicalSize<u32>, now: Instant) {
        self.on_resized_event_with(size, now, || window.is_minimized(), || window.is_visible());
    }

    pub fn on_occluded_event_with(
        &mut self,
        occluded: bool,
        now: Instant,
        query_minimized: impl FnOnce() -> Option<bool>,
        query_visible: impl FnOnce() -> Option<bool>,
    ) {
        self.on_occluded(occluded);
        if occluded {
            self.minimized = if self.inner_size.width == 0 || self.inner_size.height == 0 {
                Some(true)
            } else {
                query_minimized()
            };
        }
        self.sync_visible_monotonic(query_visible());
        self.update_recheck_schedule(now);
    }

    pub fn on_occluded_event(&mut self, window: &Window, occluded: bool, now: Instant) {
        self.on_occluded_event_with(occluded, now, || window.is_minimized(), || window.is_visible());
    }

    pub fn on_focused_event_with(
        &mut self,
        focused: bool,
        now: Instant,
        query_minimized: impl FnOnce() -> Option<bool>,
        query_visible: impl FnOnce() -> Option<bool>,
    ) {
        self.on_focused(focused, now);
        if !focused {
            self.minimized = if self.inner_size.width == 0 || self.inner_size.height == 0 {
                Some(true)
            } else {
                query_minimized()
            };
        }
        self.sync_visible_monotonic(query_visible());
        self.update_recheck_schedule(now);
    }

    pub fn on_focused_event(&mut self, window: &Window, focused: bool, now: Instant) {
        self.on_focused_event_with(focused, now, || window.is_minimized(), || window.is_visible());
    }

    pub fn poll_minimize_recheck_with(
        &mut self,
        now: Instant,
        query_minimized: impl FnOnce() -> Option<bool>,
    ) -> bool {
        if !self.needs_minimize_recheck() {
            self.pending_minimize_recheck = None;
            return false;
        }
        let Some(due) = self.pending_minimize_recheck else {
            self.pending_minimize_recheck = Some(now + MINIMIZE_RECHECK_INTERVAL);
            return false;
        };
        if now < due {
            return false;
        }
        self.minimized = if self.inner_size.width == 0 || self.inner_size.height == 0 {
            Some(true)
        } else {
            query_minimized()
        };
        self.pending_minimize_recheck = if self.needs_minimize_recheck() {
            Some(now + MINIMIZE_RECHECK_INTERVAL)
        } else {
            None
        };
        true
    }

    pub fn poll_pending_minimize_recheck(&mut self, window: &Window, now: Instant) -> bool {
        self.poll_minimize_recheck_with(now, || window.is_minimized())
    }

    pub fn set_visible(&mut self, window: &Window, visible: bool) {
        window.set_visible(visible);
        self.on_visible_changed(visible);
    }

    pub fn set_minimized(&mut self, window: &Window, minimized: bool, now: Instant) {
        window.set_minimized(minimized);
        self.on_minimized_changed(minimized, now);
    }

    pub fn request_inner_size(&mut self, window: &Window, size: Size) -> Option<PhysicalSize<u32>> {
        let applied = window.request_inner_size(size);
        if let Some(new_size) = applied {
            self.on_resized(new_size);
        }
        applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::options::store::{MemBackend, Store, DOC};
    use wgpu::PresentMode::{AutoNoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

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
    fn present_mode_override_parse_treats_empty_and_unknown_as_none() {
        for raw in [None, Some(""), Some("   "), Some("\t\n"), Some("unknown"), Some("auto")] {
            assert_eq!(PresentModeOverride::parse(raw), None, "expected None for {raw:?}");
        }

        let imm = PresentModeOverride::parse(Some(" IMMEDIATE ")).unwrap();
        assert_eq!(imm, PresentModeOverride::Immediate);
        assert!(imm.is_uncapped());
        assert!(!imm.is_fifo());
        assert_eq!(imm.resolve(&[Fifo, Immediate]), Ok(Immediate));
        assert_eq!(imm.resolve(&[Fifo, Mailbox]), Err(Immediate));

        let mbox = PresentModeOverride::parse(Some(" Mailbox ")).unwrap();
        assert_eq!(mbox, PresentModeOverride::Mailbox);
        assert!(mbox.is_uncapped());
        assert!(!mbox.is_fifo());
        assert_eq!(mbox.resolve(&[Fifo, Mailbox]), Ok(Mailbox));
        assert_eq!(mbox.resolve(&[Fifo, Immediate]), Err(Mailbox));

        let novsync = PresentModeOverride::parse(Some(" NoVsync ")).unwrap();
        assert_eq!(novsync, PresentModeOverride::NoVsync);
        assert!(novsync.is_uncapped());
        assert!(!novsync.is_fifo());
        assert_eq!(novsync.resolve(&[Fifo]), Ok(AutoNoVsync));

        for raw in ["fifo", "vsync", " FIFO ", " VSync "] {
            let fifo = PresentModeOverride::parse(Some(raw)).unwrap();
            assert_eq!(fifo, PresentModeOverride::Fifo);
            assert!(!fifo.is_uncapped());
            assert!(fifo.is_fifo());
            assert_eq!(fifo.resolve(&[]), Ok(Fifo));
        }
    }

    #[test]
    fn present_mode_selection_handles_vsync_and_supported_overrides() {
        let all = [Fifo, Immediate, Mailbox];
        let fifo_only = [Fifo];
        assert_eq!(select_present_mode(true, None, &all), Fifo);
        assert_eq!(select_present_mode(false, None, &all), AutoNoVsync);
        assert_eq!(select_present_mode(true, Some("mailbox"), &all), Mailbox);
        assert_eq!(select_present_mode(true, Some("mailbox"), &fifo_only), Fifo);
        assert_eq!(select_present_mode(false, Some("mailbox"), &fifo_only), Fifo);
        assert_eq!(select_present_mode(true, Some("immediate"), &all), Immediate);
        assert_eq!(select_present_mode(true, Some("immediate"), &fifo_only), Fifo);
        assert_eq!(select_present_mode(false, Some("immediate"), &fifo_only), Fifo);
        assert_eq!(select_present_mode(false, Some("fifo"), &all), Fifo);
        assert_eq!(select_present_mode(false, Some("vsync"), &all), Fifo);
        assert_eq!(select_present_mode(true, Some("novsync"), &all), AutoNoVsync);
        for unset in ["", "   ", "unknown"] {
            assert_eq!(select_present_mode(true, Some(unset), &all), Fifo);
            assert_eq!(select_present_mode(false, Some(unset), &all), AutoNoVsync);
        }
    }

    #[test]
    fn pre_present_notify_skips_wayland_by_default_and_honors_env_override() {
        assert!(!should_pre_present_notify(true, true, None));
        assert!(should_pre_present_notify(true, false, None));
        assert!(should_pre_present_notify(false, true, None));
        assert!(should_pre_present_notify(false, false, None));

        for truthy in ["1", "true", "on", "always", "  TRUE ", " Always\t", "On"] {
            for (wayland, focused) in [(true, true), (true, false), (false, true), (false, false)] {
                assert!(
                    should_pre_present_notify(wayland, focused, Some(truthy)),
                    "expected true for wayland={wayland} focused={focused} env={truthy:?}"
                );
            }
        }

        for falsy in ["0", "false", "off", "never", " 0 ", " False\n", "OFF", " Never "] {
            for (wayland, focused) in [(true, true), (true, false), (false, true), (false, false)] {
                assert!(
                    !should_pre_present_notify(wayland, focused, Some(falsy)),
                    "expected false for wayland={wayland} focused={focused} env={falsy:?}"
                );
            }
        }

        for unknown in ["", "   ", "auto", "unknown"] {
            assert!(!should_pre_present_notify(true, true, Some(unknown)));
            assert!(should_pre_present_notify(true, false, Some(unknown)));
            assert!(should_pre_present_notify(false, true, Some(unknown)));
            assert!(should_pre_present_notify(false, false, Some(unknown)));
        }
    }

    #[test]
    fn zero_period_deadline_waits_when_wayland_frame_throttled() {
        let now = Instant::now();
        assert_eq!(zero_period_deadline(now, true), None);
        assert_eq!(zero_period_deadline(now, false), Some(now));
    }

    #[test]
    fn poll_paced_redraw_suppresses_early_wakeup_and_respects_backoff() {
        let t0 = Instant::now();
        let period = Duration::from_millis(16);
        let mut next_frame = None;

        assert_eq!(poll_paced_redraw(&mut next_frame, t0, period), (true, t0 + period));
        assert_eq!(next_frame, Some(t0 + period));

        assert_eq!(
            poll_paced_redraw(&mut next_frame, t0 + Duration::from_millis(5), period),
            (false, t0 + period)
        );
        assert_eq!(next_frame, Some(t0 + period));

        assert_eq!(
            poll_paced_redraw(&mut next_frame, t0 + period, period),
            (true, t0 + period * 2)
        );
        assert_eq!(next_frame, Some(t0 + period * 2));

        let retry_at = t0 + OCCLUDED_RETRY;
        next_frame = Some(retry_at);
        assert_eq!(
            poll_paced_redraw(&mut next_frame, t0 + Duration::from_millis(100), period),
            (false, retry_at)
        );
        assert_eq!(next_frame, Some(retry_at));
        assert_eq!(
            poll_paced_redraw(&mut next_frame, retry_at, period),
            (true, retry_at + period)
        );
        assert_eq!(next_frame, Some(retry_at + period));
    }

    #[test]
    fn select_present_mode_preserves_tear_free_vsync_across_platform_capabilities() {
        let wayland_basic = [Fifo, Mailbox];
        let wayland_relaxed = [Fifo, FifoRelaxed, Mailbox];
        let x11 = [Fifo, FifoRelaxed, Mailbox, Immediate];
        let windows_dx12 = [Fifo, Immediate];
        let fifo_only = [Fifo];

        for caps in [
            wayland_basic.as_slice(),
            wayland_relaxed.as_slice(),
            x11.as_slice(),
            windows_dx12.as_slice(),
            fifo_only.as_slice(),
        ] {
            let mode = select_present_mode(true, None, caps);
            assert_eq!(mode, Fifo);
            assert_ne!(mode, FifoRelaxed);
            assert_ne!(mode, Immediate);
            for unset in ["", "   ", "unknown"] {
                assert_eq!(select_present_mode(true, Some(unset), caps), Fifo);
                assert_eq!(select_present_mode(false, Some(unset), caps), AutoNoVsync);
            }
            assert_eq!(select_present_mode(false, None, caps), AutoNoVsync);
            assert_eq!(select_present_mode(false, Some("fifo"), caps), Fifo);
            assert_eq!(select_present_mode(false, Some("vsync"), caps), Fifo);
            assert_eq!(select_present_mode(true, Some("novsync"), caps), AutoNoVsync);
        }

        assert_eq!(select_present_mode(true, Some("mailbox"), &wayland_basic), Mailbox);
        assert_eq!(select_present_mode(true, Some("immediate"), &wayland_basic), Fifo);
        assert_eq!(select_present_mode(true, Some(" Mailbox "), &wayland_relaxed), Mailbox);
        assert_eq!(select_present_mode(true, Some("immediate"), &wayland_relaxed), Fifo);
        assert_eq!(select_present_mode(true, Some("mailbox"), &x11), Mailbox);
        assert_eq!(select_present_mode(true, Some(" IMMEDIATE "), &x11), Immediate);
        assert_eq!(select_present_mode(true, Some("mailbox"), &windows_dx12), Fifo);
        assert_eq!(select_present_mode(true, Some("immediate"), &windows_dx12), Immediate);
        assert_eq!(select_present_mode(true, Some("mailbox"), &fifo_only), Fifo);
        assert_eq!(select_present_mode(true, Some("immediate"), &fifo_only), Fifo);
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

    #[test]
    fn cached_window_state_tracks_initial_resize_occlusion_and_mutations() {
        let t0 = Instant::now();
        let mut s = CachedWindowState::new(
            PhysicalSize::new(1920, 1080),
            Some(false),
            Some(true),
            true,
        );
        assert_eq!(s.inner_size(), PhysicalSize::new(1920, 1080));
        assert_eq!(s.is_minimized(), Some(false));
        assert_eq!(s.is_visible(), Some(true));
        assert!(!s.is_occluded());
        assert!(s.has_focus());
        assert_eq!(s.next_recheck_deadline(), None);
        assert!(s.frame_visible());

        s.on_resized(PhysicalSize::new(0, 0));
        assert_eq!(s.inner_size(), PhysicalSize::new(0, 0));
        assert_eq!(s.is_minimized(), Some(true));
        assert!(!s.frame_visible());

        s.on_resized(PhysicalSize::new(1280, 720));
        assert_eq!(s.inner_size(), PhysicalSize::new(1280, 720));
        assert_eq!(s.is_minimized(), Some(false));
        assert!(s.frame_visible());

        s.on_occluded(true);
        assert!(s.is_occluded());
        assert!(!s.frame_visible());
        s.on_occluded(false);
        assert!(!s.is_occluded());
        assert!(s.frame_visible());

        s.on_minimized_changed(true, t0);
        assert_eq!(s.is_minimized(), Some(true));
        assert_eq!(s.next_recheck_deadline(), Some(t0 + MINIMIZE_RECHECK_INTERVAL));
        assert!(!s.frame_visible());
        s.on_focused(true, t0);
        assert_eq!(s.is_minimized(), Some(false));
        assert_eq!(s.next_recheck_deadline(), None);
        assert!(s.frame_visible());

        s.on_occluded(true);
        assert!(!s.frame_visible());
        s.on_focused(true, t0);
        assert!(!s.is_occluded());
        assert!(s.frame_visible());
    }

    #[test]
    fn cached_window_state_ignores_stale_minimized_on_focus_gain_and_unocclude() {
        let t0 = Instant::now();
        let mut s = CachedWindowState::new(
            PhysicalSize::new(1600, 900),
            Some(true),
            Some(true),
            false,
        );
        s.on_occluded(true);
        assert!(!s.frame_visible());

        // Stale X11 _NET_WM_STATE_HIDDEN must not clobber Focused(true) or Occluded(false).
        s.on_focused_event_with(true, t0, || Some(true), || Some(true));
        assert_eq!(s.is_minimized(), Some(false));
        assert!(!s.is_occluded());
        assert_eq!(s.next_recheck_deadline(), None);
        assert!(s.frame_visible());

        s.on_minimized_changed(true, t0);
        s.on_occluded(true);
        s.on_focused(false, t0);
        s.on_occluded_event_with(false, t0, || Some(true), || Some(true));
        assert_eq!(s.is_minimized(), Some(false));
        assert!(!s.is_occluded());
        assert!(s.frame_visible());
        assert_eq!(s.next_recheck_deadline(), Some(t0 + MINIMIZE_RECHECK_INTERVAL));
    }

    #[test]
    fn cached_window_state_polls_periodically_when_unfocused_or_minimized() {
        let t0 = Instant::now();
        let mut s = CachedWindowState::new(
            PhysicalSize::new(1600, 900),
            Some(false),
            Some(true),
            true,
        );
        let mut queries = 0usize;
        assert!(!s.poll_minimize_recheck_with(t0 + Duration::from_secs(5), || {
            queries += 1;
            Some(false)
        }));
        assert_eq!(queries, 0, "focused visible hot path never polls X11");
        assert_eq!(s.next_recheck_deadline(), None);

        s.on_focused_event_with(false, t0, || Some(false), || Some(true));
        assert_eq!(s.next_recheck_deadline(), Some(t0 + MINIMIZE_RECHECK_INTERVAL));
        assert!(!s.poll_minimize_recheck_with(t0 + Duration::from_millis(100), || {
            queries += 1;
            Some(true)
        }));
        assert_eq!(queries, 0);

        let t1 = t0 + MINIMIZE_RECHECK_INTERVAL;
        assert!(s.poll_minimize_recheck_with(t1, || {
            queries += 1;
            Some(true)
        }));
        assert_eq!(queries, 1);
        assert_eq!(s.is_minimized(), Some(true));
        assert!(!s.frame_visible());
        assert_eq!(s.next_recheck_deadline(), Some(t1 + MINIMIZE_RECHECK_INTERVAL));

        let t2 = t1 + MINIMIZE_RECHECK_INTERVAL;
        assert!(s.poll_minimize_recheck_with(t2, || {
            queries += 1;
            Some(false)
        }));
        assert_eq!(queries, 2);
        assert_eq!(s.is_minimized(), Some(false));
        assert!(s.frame_visible());
        assert_eq!(s.next_recheck_deadline(), Some(t2 + MINIMIZE_RECHECK_INTERVAL));

        s.on_focused_event_with(true, t2, || Some(true), || Some(true));
        assert_eq!(s.next_recheck_deadline(), None);
    }

    #[test]
    fn cached_window_state_visible_promotion_is_monotonic_during_x11_yeswait() {
        let t0 = Instant::now();
        let mut s = CachedWindowState::new(
            PhysicalSize::new(1600, 900),
            Some(false),
            Some(false),
            false,
        );
        assert!(!s.frame_visible());
        s.on_occluded_event_with(false, t0, || Some(false), || Some(false));
        assert_eq!(s.is_visible(), Some(true));
        assert!(s.frame_visible());

        // Subsequent events seeing stale Some(false) must not regress visibility.
        s.on_resized_event_with(PhysicalSize::new(1280, 720), t0, || Some(false), || Some(false));
        assert_eq!(s.is_visible(), Some(true));
        assert!(s.frame_visible());
        s.refresh_from_window_with(t0, PhysicalSize::new(1280, 720), Some(false), Some(false), true);
        assert_eq!(s.is_visible(), Some(true));
        assert!(s.frame_visible());

        s.on_visible_changed(false);
        assert!(!s.frame_visible());
        s.on_occluded_event_with(false, t0, || Some(false), || Some(true));
        assert_eq!(s.is_visible(), Some(false));
        assert!(!s.frame_visible());

        s.on_visible_changed(true);
        assert!(s.frame_visible());

        let wayland = CachedWindowState::new(
            PhysicalSize::new(1600, 900),
            None,
            None,
            true,
        );
        assert!(wayland.frame_visible());
        let mut zero_w = wayland;
        zero_w.on_resized(PhysicalSize::new(0, 900));
        assert!(!zero_w.frame_visible());
        let mut zero_h = wayland;
        zero_h.on_resized(PhysicalSize::new(1600, 0));
        assert!(!zero_h.frame_visible());
    }
}
