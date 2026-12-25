//! The client applies changes to display, rendering and frame pacing options while it runs.
//!
//! Every row follows the viewer's live-row rule (`map-viewer/ui.rs` `sync_int` / `bool_step`): a store change
//! (the row, Default, Discard, Reload Config) calls the owner's setter at the next frame; the first frame applies the
//! stored value unless this run's own environment variable set the start value (the variable wins for the run until
//! the row changes, the viewer's HOST POLICY).
//!
//! - **Store rows** ([`Live::store_rows`], every window frame from `hud_pass`; world host builds only, d2r-render):
//!   - Shadow Quality -> `map_shadows::set_shadow_quality` (the next frame's receiver rows);
//!   - Sharpening -> `map_display::set_sharpening`, Brightness / Color Blind Mode / Strength ->
//!     `display_calibration`; the world host's display writes both on its next frame
//!     (`MapDisplay::sync_sharpening`, clientui HOOK in `world_host/scene.rs`);
//!   - Framerate Cap -> `framecap::viewer::set` (the original pacer, [`after_present`]);
//!   - Perspective -> `camera::set_perspective_option` (orthographic when off, reversed-infinite perspective when on);
//!   - Camera Shake -> `camera::shake::set_option` (read at the next shake start).
//! - **Window rows** ([`Live::window_rows`], every frame before the swap image is acquired):
//!   - Vertical Sync -> the surface's present mode (`Fifo` / `AutoNoVsync`), reconciled on the current surface;
//!     `D2R_CLIENT_PRESENT_MODE` (clientload's knob) wins when set;
//!   - Display Mode -> the window's borderless fullscreen, live on a DX12 world device or while the window is
//!     resizable (no world on Vulkan); on a Vulkan world (the swap chain is held at the open extent) the row
//!     applies at the next start ([`start_fullscreen`]);
//!   - the VRAM Usage bar, while the options window is open (`vram_tracking`, the viewer's numbers: the process's local use
//!     over the adapter's budget, HOST POLICY).
//! - **Frame pacing** ([`pacing`], the window's redraw timer): when focused and uncovered, the client returns
//!   `Duration::ZERO` both with VSync on (so hardware FIFO VSync paces at exact monitor VBlank without fighting a
//!   drifting software timer) and with VSync off (where the Framerate Cap paces after present, 0 = uncapped).
//!   Unfocused windows still pace to the configured background cap via `WaitUntil`. `D2R_CLIENT_FRAME_PACING=0`
//!   still turns the refresh timer off.
//!
//! Off switch: [`LIVE_ENV`] (`D2R_CLIENT_LIVE_OPTIONS=0`): none of the above; the window presents with Fifo
//! and paces to the refresh rate as before.
use std::time::Duration;

use d2r_ui::options::store;
use d2r_ui::overlay::{Overlay, Screen};

/// The rows of this module (module note).
pub const LIVE_ENV: &str = "D2R_CLIENT_LIVE_OPTIONS";

pub fn enabled() -> bool {
    super::switch_on(LIVE_ENV) && super::switch_on(super::OPTIONS_ENV)
}

/// The (stored, live) pair of one row at its last sync.
type Seen = Option<(i64, i64)>;

/// What a row does this frame ([`step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// call the owner's setter with the stored value
    Set(i64),
    /// the owner changed by itself: write its value to the store in RAM (saved only by Apply)
    Store(i64),
    Keep,
}

/// The viewer's live-row rule (module note). `env_start`: this run's own variable set the start value.
pub fn step(last: Seen, stored: i64, live: i64, env_start: bool) -> Step {
    match last {
        None if stored != live && !env_start => Step::Set(stored),
        Some((st, _)) if st != stored => Step::Set(stored),
        Some((_, lv)) if lv != live && live != stored => Step::Store(live),
        _ => Step::Keep,
    }
}

/// Tracks last-synced diagnostic log options so steady frames are zero-cost.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagLogSync {
    perf_log: Option<bool>,
    network_log: Option<bool>,
}

/// Reads `(gameplay.perf_log, gameplay.network_log)` from an options store.
pub fn diag_log_flags(s: &store::Store) -> (bool, bool) {
    (
        s.get_bool(store::gameplay::ids::PERF_LOG),
        s.get_bool(store::gameplay::ids::NETWORK_LOG),
    )
}

/// Syncs `gameplay.perf_log` and `gameplay.network_log` from a loaded options store.
pub fn sync_diag_options_store(store: &store::Store) {
    let (perf, net) = diag_log_flags(store);
    sync_diag_flags(&mut None, &mut None, perf, net);
}

/// Syncs diagnostic log options into an explicit directory without mutating global `SETTINGS_DIR`.
pub fn sync_diag_options_store_in(store: &store::Store, dir: &std::path::Path) {
    let (perf, net) = diag_log_flags(store);
    sync_diag_flags_with(
        &mut None,
        &mut None,
        perf,
        net,
        |on| crate::diag::perf_log::set_enabled_in(on, dir),
        |on| crate::diag::net_log::set_enabled_in(on, dir),
    );
}

impl DiagLogSync {
    pub fn sync_flags(&mut self, perf: bool, net: bool) {
        sync_diag_flags(&mut self.perf_log, &mut self.network_log, perf, net);
    }

    pub fn sync_store(&mut self, s: &store::Store) {
        let (perf, net) = diag_log_flags(s);
        self.sync_flags(perf, net);
    }

    pub fn sync_shared(&mut self, s: &store::Shared) {
        let (perf, net) = {
            let Ok(guard) = s.read() else { return };
            diag_log_flags(&guard)
        };
        self.sync_flags(perf, net);
    }

    pub fn sync_shared_in(&mut self, s: &store::Shared, dir: &std::path::Path) {
        let (perf, net) = {
            let Ok(guard) = s.read() else { return };
            diag_log_flags(&guard)
        };
        sync_diag_flags_with(
            &mut self.perf_log,
            &mut self.network_log,
            perf,
            net,
            |on| crate::diag::perf_log::set_enabled_in(on, dir),
            |on| crate::diag::net_log::set_enabled_in(on, dir),
        );
    }
}

/// The per-window state of the live rows.
#[derive(Default)]
#[cfg_attr(not(feature = "world"), allow(dead_code))] // the world rows and the VRAM bar need the world host
pub struct Live {
    rows: [Seen; ROWS],
    diag_logs: DiagLogSync,
    vsync: Option<bool>,
    window: Option<store::display::WindowMode>,
    /// Cached DX12 backend check so `device.adapter_info()` is not queried every frame.
    dx12_backend: Option<bool>,
    frames: u64,
    vram_logged: Option<u32>,
}

/// Store rows ([`Live::store_rows`]): Shadow Quality, VFX Lighting Quality, Sharpening, Brightness, Color Blind Mode,
/// Color Blind Strength, Framerate Cap, Perspective, Camera Shake, Resolution Scale.
const ROWS: usize = 10;

/// One store row: its store value, its owner's value, the owner's setter, and the store write for an owner change.
#[cfg(feature = "world")]
struct Row {
    label: &'static str,
    env: &'static str,
    read: fn(&store::Store) -> i64,
    write: fn(&mut store::Store, i64),
    live: fn() -> i64,
    set: fn(i64),
}

#[cfg(feature = "world")]
fn rows() -> [Row; ROWS] {
    use d2r_render::{camera::{self, shake}, display_calibration as cal, framecap, map_display, map_lights, map_shadows};
    use store::{gameplay, video};
    [
        Row {
            label: "Shadow Quality",
            env: "D2R_SHADOW_QUALITY",
            read: |s| s.get(video::ids::SHADOW_QUALITY).as_str().and_then(video::shadow_level).unwrap_or(map_shadows::SHADOW_QUALITY_DEFAULT) as i64,
            write: |s, l| {
                if let Some(w) = video::shadow_word(l as u32) {
                    s.set(video::ids::SHADOW_QUALITY, w.into());
                }
            },
            live: || map_shadows::shadow_quality() as i64,
            set: |l| {
                if let Err(e) = map_shadows::set_shadow_quality(l as u32) {
                    eprintln!("d2r-client options: Shadow Quality {l} refused: {e}");
                }
            },
        },
        Row {
            label: "VFX Lighting Quality",
            env: "D2R_VFX_LIGHTING_QUALITY",
            read: |s| s.get(video::ids::VFX_LIGHTING_QUALITY).as_str().and_then(video::vfx_lighting_level).unwrap_or(3) as i64,
            write: |s, l| {
                if let Some(w) = video::vfx_lighting_word(l as u8) {
                    s.set(video::ids::VFX_LIGHTING_QUALITY, w.into());
                }
            },
            live: || map_lights::vfx_lighting_quality_level() as i64,
            set: |l| map_lights::set_vfx_lighting_quality_level(l.clamp(0, 3) as u8),
        },
        Row {
            label: "Sharpening",
            env: "D2R_SHARPENING",
            read: |s| s.get_i64(video::ids::SHARPENING),
            write: |s, v| {
                s.set(video::ids::SHARPENING, v.into());
            },
            live: || map_display::sharpening_setting() as i64,
            set: |v| map_display::set_sharpening(v.clamp(0, 100) as u32),
        },
        Row {
            label: "Brightness (GammaHD)",
            env: "D2R_GAMMA_HD",
            read: |s| s.get_i64(video::ids::GAMMA_HD),
            write: |s, v| {
                s.set(video::ids::GAMMA_HD, v.into());
            },
            live: || cal::current().gamma_hd as i64,
            set: |v| cal::set_gamma_hd(v as i32),
        },
        Row {
            label: "Color Blind Mode",
            env: "D2R_COLOR_BLIND_MODE",
            read: |s| s.get(gameplay::ids::COLOR_BLIND_MODE).as_str().and_then(|w| gameplay::COLOR_BLIND_MODE.iter().position(|m| *m == w)).unwrap_or(0) as i64,
            write: |s, v| {
                if let Some(w) = gameplay::COLOR_BLIND_MODE.get(v.max(0) as usize) {
                    s.set(gameplay::ids::COLOR_BLIND_MODE, (*w).into());
                }
            },
            live: || cal::current().mode as i64,
            set: |v| cal::set_mode(v.clamp(0, cal::MODE_MAX as i64) as u8),
        },
        Row {
            label: "Color Blind Strength",
            env: "D2R_COLOR_BLIND_STRENGTH",
            read: |s| s.get_i64(gameplay::ids::COLOR_BLIND_STRENGTH),
            write: |s, v| {
                s.set(gameplay::ids::COLOR_BLIND_STRENGTH, v.into());
            },
            live: || cal::current().strength as i64,
            set: |v| cal::set_strength(v as i32),
        },
        Row {
            label: "Framerate Cap",
            env: "D2R_FRAMECAP",
            read: |s| s.get_i64(video::ids::FRAMERATE_CAP),
            write: |s, v| {
                s.set(video::ids::FRAMERATE_CAP, v.into());
            },
            live: || framecap::viewer::value() as i64,
            set: |v| framecap::viewer::set(v as i32),
        },
        Row {
            label: "Perspective",
            env: "D2R_PERSPECTIVE",
            read: |s| s.get_bool(video::ids::PERSPECTIVE) as i64,
            write: |s, v| {
                s.set(video::ids::PERSPECTIVE, (v != 0).into());
            },
            live: || camera::perspective_option() as i64,
            set: |v| camera::set_perspective_option(v != 0),
        },
        Row {
            label: "Camera Shake",
            env: "",
            read: |s| s.get_bool(gameplay::ids::CAMERA_SHAKE) as i64,
            write: |s, v| {
                s.set(gameplay::ids::CAMERA_SHAKE, (v != 0).into());
            },
            live: || shake::option() as i64,
            set: |v| shake::set_option(v != 0),
        },
        Row {
            label: "Resolution Scale",
            env: "D2R_RENDER_SCALE",
            read: |s| s.get_i64(store::display::ids::RESOLUTION_SCALE).clamp(
                d2r_render::world_host::extent::RESOLUTION_SCALE_MIN as i64,
                d2r_render::world_host::extent::RESOLUTION_SCALE_MAX as i64,
            ),
            write: |s, v| {
                s.set(store::display::ids::RESOLUTION_SCALE, v.into());
            },
            live: || d2r_render::world_host::extent::resolution_scale_pct() as i64,
            set: |v| {
                d2r_render::world_host::extent::set_resolution_scale_pct(v as u32);
            },
        },
    ]
}

impl Live {
    /// The window presents without vertical sync (the HUD's frame line).
    pub fn vsync_off(&self) -> bool {
        self.vsync == Some(false)
    }

    pub fn sync_diag_logs(&mut self, s: &store::Shared) {
        if !enabled() {
            return;
        }
        self.diag_logs.sync_shared(s);
    }

    /// The store rows (module note), every window frame.
    #[cfg(feature = "world")]
    pub fn store_rows(&mut self, s: &store::Shared) {
        self.store_rows_with_diag(s, crate::diag::perf_log::set_enabled, crate::diag::net_log::set_enabled);
    }

    #[cfg(feature = "world")]
    fn store_rows_with_diag(
        &mut self,
        s: &store::Shared,
        set_perf: impl FnOnce(bool),
        set_net: impl FnOnce(bool),
    ) {
        if !enabled() {
            return;
        }
        let (perf, net) = {
            let Ok(mut s) = s.write() else { return };
            let diag_flags = diag_log_flags(&s);
            static ROW_ENV_START: std::sync::OnceLock<[bool; ROWS]> = std::sync::OnceLock::new();
            let env_starts = *ROW_ENV_START.get_or_init(|| {
                let mut flags = [false; ROWS];
                for (i, row) in rows().iter().enumerate() {
                    flags[i] = !row.env.is_empty() && std::env::var_os(row.env).is_some_and(|_| !exported(row.env));
                }
                flags
            });
            for (i, row) in rows().iter().enumerate() {
                let (stored, live) = ((row.read)(&s), (row.live)());
                let env_start = env_starts[i];
                let live = match step(self.rows[i], stored, live, env_start) {
                    Step::Set(v) => {
                        (row.set)(v);
                        println!("d2r-client options: {} {v} (live)", row.label);
                        v
                    }
                    Step::Store(v) => {
                        (row.write)(&mut s, v);
                        v
                    }
                    Step::Keep => live,
                };
                self.rows[i] = Some(((row.read)(&s), live));
            }
            diag_flags
        };
        sync_diag_flags_with(&mut self.diag_logs.perf_log, &mut self.diag_logs.network_log, perf, net, set_perf, set_net);
    }

    #[cfg(not(feature = "world"))]
    pub fn store_rows(&mut self, s: &store::Shared) {
        self.store_rows_with_diag(s, crate::diag::perf_log::set_enabled, crate::diag::net_log::set_enabled);
    }

    #[cfg(not(feature = "world"))]
    fn store_rows_with_diag(
        &mut self,
        s: &store::Shared,
        set_perf: impl FnOnce(bool),
        set_net: impl FnOnce(bool),
    ) {
        if !enabled() {
            return;
        }
        let (perf, net) = {
            let Ok(guard) = s.read() else { return };
            diag_log_flags(&guard)
        };
        sync_diag_flags_with(&mut self.diag_logs.perf_log, &mut self.diag_logs.network_log, perf, net, set_perf, set_net);
    }

    /// The window rows (module note), before the frame's swap image is acquired. Returns whether the surface was
    /// reconfigured.
    pub fn window_rows(&mut self, o: &mut Overlay, window: &winit::window::Window, surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &mut wgpu::SurfaceConfiguration) -> bool {
        self.frames += 1;
        if !enabled() {
            return false;
        }
        let (vsync, mode) = {
            let s = o.options.store.read().unwrap_or_else(|e| e.into_inner());
            (s.get_bool(store::video::ids::VSYNC), store::display::WindowMode::from_store(&s))
        };
        let reconfigured = sync_vsync(
            &mut self.vsync,
            vsync,
            present_mode_overridden(),
            config.present_mode,
            |mode| {
                config.present_mode = mode;
                crate::surface::configure(surface, device, config);
            },
        );
        let dx12 = *self.dx12_backend.get_or_insert_with(|| device.adapter_info().backend == wgpu::Backend::Dx12);
        let live_ok = dx12 || window.is_resizable();
        store::video::set_window_live(live_ok);
        let shown = window.fullscreen().is_some();
        let want_fs = mode.is_fullscreen();
        if self.window != Some(mode) {
            let style_changed = self.window.is_some_and(|prev| prev.is_fullscreen() && want_fs && prev != mode);
            if live_ok && (shown != want_fs || style_changed) {
                #[cfg(d2r_world_host)]
                d2r_render::world_host::frame_end::wait();
                window.set_fullscreen(crate::display::winit_fullscreen(mode, Some(window)));
                println!("d2r-client options: Display Mode {:?} (live)", mode);
            } else if shown != want_fs {
                println!("d2r-client options: Display Mode {:?} applies at the next start (the world's swap chain keeps its extent on this backend)", mode);
            }
            self.window = Some(mode);
        }
        self.vram(o, device);
        reconfigured
    }

    /// The VRAM Usage bar while the options window is open: every 30 frames (the query is cached by vram_tracking).
    #[cfg(feature = "world")]
    fn vram(&mut self, o: &mut Overlay, device: &wgpu::Device) {
        if o.screen != Screen::Options || (o.options.vram.is_some() && self.frames % 30 != 1) {
            return;
        }
        use d2r_render::vram_tracking;
        let bar = vram_tracking::query_bar_for(vram_tracking::adapter_key(device, &device.adapter_info()));
        o.options.vram = bar.map(|b| d2r_ui::options::VramBar { used: b.usage, total: b.total, budget: b.budget });
        let pct = (d2r_ui::options::vram_fill(o.options.vram).0 * 100.).round() as u32;
        if let Some(b) = bar.filter(|_| self.vram_logged != Some(pct)) {
            let gb = |x: u64| x as f64 / (1u64 << 30) as f64;
            println!("d2r-client options: VRAM Usage row {:.1} / {:.1} GB = {pct}%, budget {:.1} GB (vram900 process local use, HOST POLICY)", gb(b.usage), gb(b.total), gb(b.budget));
            self.vram_logged = Some(pct);
        }
    }

    #[cfg(not(feature = "world"))]
    fn vram(&mut self, _: &mut Overlay, _: &wgpu::Device) {
        let _ = Screen::Options;
    }
}

/// A variable the client exported from the store at its start (`boot::early_exports`) is not the run's own.
#[cfg(feature = "world")]
fn exported(var: &str) -> bool {
    super::boot::exported_vars().iter().any(|v| v == var)
}

fn sync_diag_flags(last_perf: &mut Option<bool>, last_net: &mut Option<bool>, perf: bool, net: bool) {
    sync_diag_flags_with(
        last_perf,
        last_net,
        perf,
        net,
        crate::diag::perf_log::set_enabled,
        crate::diag::net_log::set_enabled,
    );
}

fn sync_diag_flags_with(
    last_perf: &mut Option<bool>,
    last_net: &mut Option<bool>,
    perf: bool,
    net: bool,
    set_perf: impl FnOnce(bool),
    set_net: impl FnOnce(bool),
) {
    sync_diag_toggle(
        last_perf,
        perf,
        crate::diag::perf_log::is_enabled(),
        set_perf,
        |on| {
            crate::diag::emit_stderr(
                crate::diag::Category::Perf,
                crate::diag::Level::Info,
                if on { "perf_log enabled" } else { "perf_log disabled" },
            );
        },
    );
    sync_diag_toggle(
        last_net,
        net,
        crate::diag::net_log::is_enabled(),
        set_net,
        |on| {
            crate::diag::emit_stderr(
                crate::diag::Category::Net,
                crate::diag::Level::Info,
                if on { "network_log enabled" } else { "network_log disabled" },
            );
        },
    );
}

fn sync_diag_toggle(
    last: &mut Option<bool>,
    stored: bool,
    live: bool,
    set_enabled: impl FnOnce(bool),
    emit: impl FnOnce(bool),
) -> Option<bool> {
    let changed = *last != Some(stored);
    *last = Some(stored);
    if changed && stored != live {
        set_enabled(stored);
        emit(stored);
        Some(stored)
    } else {
        None
    }
}

/// The present mode of the Vertical Sync row.
pub fn present_mode(vsync: bool) -> wgpu::PresentMode {
    if vsync { wgpu::PresentMode::Fifo } else { wgpu::PresentMode::AutoNoVsync }
}

fn sync_vsync(
    last_vsync: &mut Option<bool>,
    vsync: bool,
    present_mode_overridden: bool,
    current_mode: wgpu::PresentMode,
    configure: impl FnOnce(wgpu::PresentMode),
) -> bool {
    if present_mode_overridden {
        return false;
    }

    // The UI can outlive a surface. Reconcile against the current configuration before acquire.
    let mode = present_mode(vsync);
    let reconfigured = current_mode != mode;
    if reconfigured {
        configure(mode);
    }

    if *last_vsync != Some(vsync) {
        if last_vsync.is_some() || !vsync {
            println!(
                "d2r-client options: Vertical Sync {} (present mode {mode:?}, live)",
                if vsync { "on" } else { "off" }
            );
        }
        *last_vsync = Some(vsync);
    }
    reconfigured
}

/// Redraw immediately when VSync is off or a non-VSync `D2R_CLIENT_PRESENT_MODE`
/// (`immediate` / `mailbox` / `novsync`) is selected, instead of sleeping for `self.frame_period`
/// on every `RedrawRequested` (`D2R_UNCAPPED_REDRAW=0`: former pacing).
pub fn uncapped_redraw_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UNCAPPED_REDRAW").map_or(true, |v| v.trim() != "0"))
}

fn present_mode_overridden() -> bool {
    crate::display::present_mode_override().is_some()
}

fn pacing_for_override(
    refresh: Duration,
    uncapped_redraw: bool,
    ov: Option<crate::display::PresentModeOverride>,
) -> Option<Duration> {
    let ov = ov?;
    if uncapped_redraw && (ov.is_uncapped() || ov.is_fifo()) {
        Some(Duration::ZERO)
    } else {
        Some(refresh)
    }
}

/// The window's redraw period (module note): `Duration::ZERO` when focused and uncovered (hardware FIFO VSync
/// paces natively when on; the Framerate Cap paces after present when set), or the configured background cap
/// when unfocused.
pub fn pacing(refresh: Duration, s: &store::Shared) -> Duration {
    pacing_for_focus(refresh, s, true)
}

/// Focus-aware window redraw period: drops unfocused visible windows to the configured
/// background framerate cap (default 30 FPS) via `WaitUntil` so network `Wake` events still
/// wake immediately while GPU work scales down cleanly.
///
/// When focused and uncovered, returns `Duration::ZERO` even with VSync active (`Fifo`) so DXGI
/// FIFO VSync paces frames natively without fighting a drifting software timer.
pub fn pacing_for_focus(refresh: Duration, s: &store::Shared, focused: bool) -> Duration {
    let live_on = enabled();
    if !focused && live_on {
        let (vsync, fg_cap, bg_cap) = crate::display::pacing_settings(s);
        return crate::display::redraw_period(refresh, vsync, fg_cap, bg_cap, false, false);
    }
    let uncapped = uncapped_redraw_on();
    let ov = crate::display::present_mode_override();
    if uncapped && ov.is_some_and(crate::display::PresentModeOverride::is_uncapped) {
        return Duration::ZERO;
    }
    if !live_on {
        return refresh;
    }
    if let Some(paced) = pacing_for_override(refresh, uncapped, ov) {
        return paced;
    }
    let (vsync, fg_cap, bg_cap) = crate::display::pacing_settings(s);
    if !uncapped && vsync {
        return refresh;
    }
    if !cfg!(feature = "world") && !vsync {
        return refresh;
    }
    crate::display::redraw_period(refresh, vsync, fg_cap, bg_cap, focused, false)
}

/// After the window's present: the Framerate Cap's original pacer (`framecap::viewer::after_present`; off with
/// `D2R_FRAMECAP=0`).
pub fn after_present() {
    #[cfg(feature = "world")]
    if enabled() {
        d2r_render::framecap::viewer::after_present();
    }
}

/// The window's start state of Display Mode (`presentation::window` window attributes, clientui HOOK): the
/// stored mode bound to the active monitor when available.
pub fn start_fullscreen() -> Option<winit::window::Fullscreen> {
    start_fullscreen_for(None)
}

/// [`start_fullscreen`] bound to `window`'s active monitor (supporting Borderless and Exclusive fullscreen).
pub fn start_fullscreen_for(window: Option<&winit::window::Window>) -> Option<winit::window::Fullscreen> {
    if !enabled() {
        return None;
    }
    let s = store::Store::load(Box::new(store::file::FileBackend::user()), |k| std::env::var(k).ok());
    let mode = store::display::WindowMode::from_store(&s);
    if mode.is_fullscreen() {
        println!("d2r-client options file: Display Mode {mode:?} at the start");
    }
    crate::display::winit_fullscreen(mode, window)
}

/// Camera Zoom (`F`) projection sync & rejoin reset (`D2R_ZOOM_POLISH=0` disables).
pub fn zoom_polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ZOOM_POLISH").map_or(true, |v| v.trim() != "0"))
}

/// Current live camera zoom scale (`1.0` when unzoomed or disabled, up to `2.25` when zoomed in).
pub fn camera_zoom_scale() -> f32 {
    #[cfg(feature = "world")]
    {
        if enabled() && zoom_polish_on() {
            return d2r_render::camera::zoom::viewer::zoom().max(1.0);
        }
    }
    1.0
}

/// Whether the live HD camera currently uses retail `Perspective` projection (`video.perspective`).
pub fn camera_perspective_on() -> bool {
    #[cfg(feature = "world")]
    {
        if enabled() {
            return d2r_render::camera::perspective_option();
        }
    }
    false
}

/// Reset live camera zoom cleanly to `1.0x` on Save & Exit / rejoin.
pub fn reset_zoom() {
    #[cfg(feature = "world")]
    if zoom_polish_on() {
        d2r_render::camera::zoom::viewer::reset();
    }
}

/// The game's Zoom command (`zoom`, game key `Cfgzoom`) on the world host's camera (`camera::zoom`): a press
/// toggles the zoom (a tap, the original key's short press). Returns whether it ran.
pub fn zoom_command() -> bool {
    #[cfg(feature = "world")]
    {
        if !enabled() {
            return false;
        }
        d2r_render::camera::zoom::viewer::press();
        d2r_render::camera::zoom::viewer::release();
        true
    }
    #[cfg(not(feature = "world"))]
    false
}

/// True when `Show Clock` is enabled and no overlay menu covers the HUD.
pub fn clock_enabled(o: &Overlay) -> bool {
    super::switch_on(super::OPTIONS_ENV)
        && o.screen == Screen::Closed
        && o.options.store.read().is_ok_and(|s| s.get_bool(store::gameplay::ids::SHOW_CLOCK))
}

/// Show Clock while no screen is open: the overlay's own clock (`d2r_ui::hud::clock`, the HUD Warnings place),
/// drawn over the game HUD (`presentation::window` draw, clientui HOOK).
pub fn clock(o: &mut Overlay, dt: f32, w: u32, h: u32) -> Option<d2r_ui::overlay::FrameOut> {
    if !clock_enabled(o) {
        return None;
    }
    let idle = d2r_ui::ui::Input { cursor: [-1., -1.], down: false, pressed: false, released: false, wheel: 0, dt };
    Some(o.frame(&idle, w, h))
}

#[cfg(test)]
mod tests {
    use super::{store, sync_vsync};
    use wgpu::PresentMode::{AutoNoVsync, Fifo, Immediate, Mailbox};

    #[test]
    fn vsync_reconciles_replaced_surfaces_and_respects_override() {
        let id = store::video::ids::VSYNC;
        let mut options = store::Store::memory();
        assert!(!options.get_bool(id));
        let applied = options.snapshot();
        let mut last_vsync = None;
        let mut check = |label,
                         options: &store::Store,
                         mut current,
                         overridden,
                         expected: (wgpu::PresentMode, bool, Option<bool>)| {
            let (expected_mode, expected_configure, expected_vsync) = expected;
            let mut configured = None;
            let reconfigured = sync_vsync(&mut last_vsync, options.get_bool(id), overridden, current, |mode| {
                current = mode;
                configured = Some(mode);
            });
            assert_eq!(reconfigured, expected_configure, "{label}");
            assert_eq!(configured, expected_configure.then_some(expected_mode), "{label}");
            assert_eq!((current, last_vsync), (expected_mode, expected_vsync), "{label}");
            current
        };

        let apply_off = (AutoNoVsync, true, Some(false));
        let keep_off = (AutoNoVsync, false, Some(false));
        check("override at startup", &options, Mailbox, true, (Mailbox, false, None));
        let loading = check("first loading frame", &options, Fifo, false, apply_off);
        check("steady loading frame", &options, loading, false, keep_off);

        let mut world = loading;
        for transition in [
            "world adoption",
            "loading surface on reopen",
            "world adoption after reopen",
        ] {
            world = check(transition, &options, Fifo, false, apply_off);
            check("steady after replacement", &options, world, false, keep_off);
        }

        options.set(id, true.into());
        check("preview On", &options, world, false, (Fifo, true, Some(true)));
        let keep_on = (Fifo, false, Some(true));
        let replacement = check("already-correct replacement", &options, Fifo, false, keep_on);
        options.restore(&applied);
        let replacement = check("discard to Off", &options, replacement, false, apply_off);
        check("steady after discard", &options, replacement, false, keep_off);

        options.set(id, true.into());
        let keep_override = (Immediate, false, Some(false));
        check("override across a store edit", &options, Immediate, true, keep_override);
    }

    #[test]
    fn perspective_option_syncs_live_and_persists_in_store() {
        use super::{step, Step};

        let id = store::video::ids::PERSPECTIVE;
        let mut options = store::Store::memory();
        assert!(!options.get_bool(id), "Perspective defaults off");

        // Initial stored value applies when not overridden by env.
        options.set(id, true.into());
        assert_eq!(step(None, 1, 0, false), Step::Set(1));
        assert_eq!(step(None, 1, 0, true), Step::Keep, "env start wins until user toggles");

        // Toggling in the store updates live camera; discarding reverts back.
        let snap = options.snapshot();
        assert_eq!(step(Some((1, 1)), 0, 1, false), Step::Set(0));
        assert_eq!(step(Some((0, 0)), 1, 0, false), Step::Set(1));
        options.set(id, false.into());
        assert!(!options.get_bool(id));
        options.restore(&snap);
        assert!(options.get_bool(id));
    }

    #[test]
    fn focus_aware_pacing_throttles_unfocused_window_to_background_cap() {
        use std::sync::{Arc, RwLock};
        use std::time::Duration;

        let shared: store::Shared = Arc::new(RwLock::new(store::Store::memory()));
        let refresh = Duration::from_micros(6_944); // 144 Hz

        // Default: VSync off, foreground uncapped (0), background cap 30 FPS.
        let bg = super::pacing_for_focus(refresh, &shared, false);
        assert_eq!(bg, Duration::from_nanos(1_000_000_000 / 30));

        // Lower foreground cap (15 FPS) is respected when unfocused.
        shared.write().unwrap().set(store::video::ids::FRAMERATE_CAP, 15.into());
        assert_eq!(
            super::pacing_for_focus(refresh, &shared, false),
            Duration::from_nanos(1_000_000_000 / 15)
        );

        // Background cap 0 + foreground cap 0 = uncapped even unfocused (with VSync off).
        shared.write().unwrap().set(store::video::ids::FRAMERATE_CAP, 0.into());
        shared.write().unwrap().set(store::display::ids::BACKGROUND_FRAMERATE_CAP, 0.into());
        assert_eq!(super::pacing_for_focus(refresh, &shared, false), Duration::ZERO);

        // Focused + VSync on yields Duration::ZERO at both 60 Hz and 144 Hz so hardware FIFO VSync
        // paces frames natively without fighting a drifting WaitUntil timer.
        let refresh_60 = Duration::from_nanos(16_666_666);
        shared.write().unwrap().set(store::video::ids::VSYNC, true.into());
        shared.write().unwrap().set(store::video::ids::FRAMERATE_CAP, 0.into());
        shared.write().unwrap().set(store::display::ids::BACKGROUND_FRAMERATE_CAP, 30.into());
        assert_eq!(super::pacing_for_focus(refresh_60, &shared, true), Duration::ZERO);
        assert_eq!(super::pacing_for_focus(refresh, &shared, true), Duration::ZERO);
        // Unfocused with VSync on and background cap 30 still paces down to 30 FPS via WaitUntil.
        assert_eq!(
            super::pacing_for_focus(refresh_60, &shared, false),
            Duration::from_nanos(1_000_000_000 / 30)
        );
        // Unfocused with VSync on and background cap 0 lets hardware VSync pace natively (Duration::ZERO).
        shared.write().unwrap().set(store::display::ids::BACKGROUND_FRAMERATE_CAP, 0.into());
        assert_eq!(super::pacing_for_focus(refresh, &shared, false), Duration::ZERO);
    }

    #[test]
    fn present_mode_override_pacing_ignores_empty_and_unknown_values() {
        use crate::display::PresentModeOverride;
        use std::time::Duration;

        let refresh = Duration::from_micros(6_944);
        for raw in [None, Some(""), Some("   "), Some("unknown")] {
            let parsed = PresentModeOverride::parse(raw);
            assert_eq!(parsed, None);
            assert_eq!(super::pacing_for_override(refresh, true, parsed), None);
            assert_eq!(super::pacing_for_override(refresh, false, parsed), None);
        }

        for raw in ["immediate", "mailbox", "novsync", "fifo", "vsync"] {
            let parsed = PresentModeOverride::parse(Some(raw));
            assert!(parsed.is_some());
            assert_eq!(super::pacing_for_override(refresh, true, parsed), Some(Duration::ZERO));
            assert_eq!(super::pacing_for_override(refresh, false, parsed), Some(refresh));
        }
    }

    #[test]
    fn resolution_scale_option_syncs_live_and_persists_in_store() {
        use super::{step, Step};

        let id = store::display::ids::RESOLUTION_SCALE;
        let mut options = store::Store::memory();
        assert_eq!(options.get_i64(id), 100, "Resolution Scale defaults to 100%");

        // Stored 75% applies when not overridden by D2R_RENDER_SCALE.
        options.set(id, 75.into());
        assert_eq!(step(None, 75, 100, false), Step::Set(75));
        assert_eq!(step(None, 75, 100, true), Step::Keep, "env start wins until slider moves");

        // Moving the slider updates live render scale; discard restores the snapshot.
        let snap = options.snapshot();
        assert_eq!(step(Some((75, 75)), 125, 75, false), Step::Set(125));
        options.set(id, 125.into());
        assert_eq!(options.get_i64(id), 125);
        options.restore(&snap);
        assert_eq!(options.get_i64(id), 75);
    }

    #[test]
    fn diag_toggle_only_applies_on_change_or_initial_true() {
        let mut last = None;
        let mut applied = Vec::new();
        let mut emitted = Vec::new();
        let mut live = false;

        assert_eq!(
            super::sync_diag_toggle(&mut last, false, live, |v| { live = v; applied.push(v); }, |v| emitted.push(v)),
            None
        );
        assert_eq!(last, Some(false));
        assert!(applied.is_empty());
        assert!(emitted.is_empty());

        assert_eq!(
            super::sync_diag_toggle(&mut last, false, live, |v| { live = v; applied.push(v); }, |v| emitted.push(v)),
            None
        );
        assert!(applied.is_empty());

        assert_eq!(
            super::sync_diag_toggle(&mut last, true, live, |v| { live = v; applied.push(v); }, |v| emitted.push(v)),
            Some(true)
        );
        assert_eq!(applied, [true]);
        assert_eq!(emitted, [true]);

        assert_eq!(
            super::sync_diag_toggle(&mut last, true, live, |v| { live = v; applied.push(v); }, |v| emitted.push(v)),
            None
        );
        assert_eq!(applied, [true]);

        assert_eq!(
            super::sync_diag_toggle(&mut last, false, live, |v| { live = v; applied.push(v); }, |v| emitted.push(v)),
            Some(false)
        );
        assert_eq!(applied, [true, false]);
        assert_eq!(emitted, [true, false]);

        let mut init_true = None;
        let mut init_calls = Vec::new();
        assert_eq!(
            super::sync_diag_toggle(&mut init_true, true, false, |v| init_calls.push(v), |_| {}),
            Some(true)
        );
        assert_eq!(init_calls, [true]);

        // Already enabled at startup: initial sync records state without redundant set_enabled.
        let mut already_on = None;
        let mut dup_calls = Vec::new();
        assert_eq!(
            super::sync_diag_toggle(&mut already_on, true, true, |v| dup_calls.push(v), |_| {}),
            None
        );
        assert_eq!(already_on, Some(true));
        assert!(dup_calls.is_empty());
    }

    #[test]
    fn store_rows_syncs_perf_and_network_log_toggles() {
        use std::sync::{Arc, Mutex, OnceLock, RwLock};

        static DIAG_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _serial = DIAG_TEST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());

        let dir = std::env::temp_dir().join(format!("d2r-live-diag-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                crate::diag::perf_log::set_enabled(false);
                crate::diag::net_log::set_enabled(false);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        crate::diag::perf_log::set_enabled(false);
        crate::diag::net_log::set_enabled(false);

        let before_settings_dir = crate::diag::settings_dir();
        let shared: store::Shared = Arc::new(RwLock::new(store::Store::memory()));
        let mut live = super::Live::default();

        let sync = |live: &mut super::Live, shared: &store::Shared, dir: &std::path::Path| {
            live.store_rows_with_diag(
                shared,
                |on| {
                    assert!(shared.try_write().is_ok(), "options.store lock must be dropped before perf_log::set_enabled");
                    crate::diag::perf_log::set_enabled_in(on, dir);
                },
                |on| {
                    assert!(shared.try_write().is_ok(), "options.store lock must be dropped before net_log::set_enabled");
                    crate::diag::net_log::set_enabled_in(on, dir);
                },
            );
        };

        sync(&mut live, &shared, &dir);
        assert!(!crate::diag::perf_log::is_enabled());
        assert!(!crate::diag::net_log::is_enabled());
        assert!(!dir.join("perf-log.txt").exists());
        assert!(!dir.join("net-log.txt").exists());

        shared.write().unwrap().set(store::gameplay::ids::PERF_LOG, true.into());
        shared.write().unwrap().set(store::gameplay::ids::NETWORK_LOG, true.into());
        sync(&mut live, &shared, &dir);
        assert!(crate::diag::perf_log::is_enabled());
        assert!(crate::diag::net_log::is_enabled());
        assert!(dir.join("perf-log.txt").exists());
        assert!(dir.join("net-log.txt").exists());

        shared.write().unwrap().set(store::gameplay::ids::PERF_LOG, false.into());
        shared.write().unwrap().set(store::gameplay::ids::NETWORK_LOG, false.into());
        sync(&mut live, &shared, &dir);
        assert!(!crate::diag::perf_log::is_enabled());
        assert!(!crate::diag::net_log::is_enabled());
        assert_eq!(crate::diag::settings_dir(), before_settings_dir);
    }
}
