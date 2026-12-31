//! Show the loading screen until the first world frame and class plan are ready.
//!
//! The play window draws the game's HD loading panel over everything else while it has not drawn a world yet (the
//! join, a level reopen) and while the spawn gate holds (`castspawn::wait`: the hero's own and the shared skill
//! effects, the avatar, a travel's ground). It replaces clientui's title-loop movie (`ui::intro`), which stops
//! meanwhile.
//!
//! SOURCE, installed `data/global/ui/layouts/loadscreenpanelhd.json`, drawn in its widget order:
//! - `LoadScreenPanel` `englishFilename` / `nonEnglishFilename` `Loading/loadingscreen_blank` (HD sprite, 10 frames of
//!   1600 x 1080) at `LoadingScreenImage` (anchor 0.5, 0.5; rect x -800, y -540).
//! - `LoadBackground` (`RectangleWidget`, `fitToScreen`): the whole window. It names no colour; black is drawn
//!   (UNRESOLVED: the widget's default fill).
//! - `LoadingBarBorder` (anchor 0.5, 1.0; rect -797, -465, 1594 x 81) with its image `\Loading\loadingBar_border`.
//! - `LoadingBar` (`ProgressBarWidget`, same rect, `\Loading\loadingBar`, colour 255/255/255/255): the bar's sprite cut
//!   at the progress fraction, as the character panel's experience bar (`d2r_ui::character_panel`).
//! - Realm joins show the framed image with the Loading label on its bottom plate.
//!   `D2R_CLIENT_LOADSCREEN_BAR=1` also draws the border and bar ([`BAR_ENV`]).
//! - `Loading` (`TextBoxWidget`, anchor 0.5, 0.5; rect -155, 441, 320 x 80): `@LoadingUIText`, its `style`, or its
//!   `altStyle` when the text does not fit (`useAltStyleIfDoesntFit`).
//!
//! Frame selection uses `floor((frames - 1) * progress)`. D2R parity and the game's progress source
//! remain unverified. Here the first world frame and the spawn gate (`castspawn::progress`)
//! each account for half the progress, which never decreases while the screen is visible.
//!
//! Memory: the image is about 69 MB of RGBA (10 x 1600 x 1080). When the screen ends, its three sheets leave the
//! sprite cache and the device (`Assets::forget_sheet`, `Renderer::forget_sheet`, clientload HOOKs); the
//! next loading screen reads them again.
//!
//! The window's adapter goes to `castspawn::set_adapter` at each new device, so the spawn timing
//! line lists the process's local video memory use per load stage; this module logs it when the screen starts and
//! ends.
//!
//! `D2R_CLIENT_LOADSCREEN=0`: off (the title-loop movie as before). The movie's own switches
//! (`viewer.loading_screen` off, `D2R_CLIENT_INTRO=0`) turn this screen off too.
use std::cell::RefCell;
use std::time::Instant;

use d2r_render::map_particles::castspawn as spawn;
use d2r_ui::assets::{Assets, SheetRef, SheetState};
use d2r_ui::draw::{DrawList, Rect};
use d2r_ui::jsonc::{self, rect_of, xy_of};
use d2r_ui::overlay::Overlay;
use d2r_ui::style;
use d2r_ui::ui::{Input, Ui};
use serde_json::Value;

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_LOADSCREEN";
/// The installed HD layout (SOURCE).
pub const LAYOUT: &str = "loadscreenpanelhd.json";

/// Whether the panel replaces the title-loop movie (the movie then does not play): the Loading Screen row is `fit`
/// (or any value but `off` and `corner`). corner (int review): with `corner` the row's corner logo shows and
/// the panel stays away (ui draws the corner only while this is false); `off` keeps the black frame.
pub fn on(store: &d2r_ui::options::store::Shared) -> bool {
    crate::ui::switch_on(ENV) && crate::ui::intro::loading_on(store) && !crate::ui::intro::corner_on(store)
}

#[derive(Default)]
struct State {
    /// when the current screen started (None: not showing)
    since: Option<Instant>,
    /// the spawn gate's generation when it started (a newer one = this world's load was armed)
    era: u64,
    /// the highest progress drawn on this screen
    best: f32,
    /// the device epoch whose adapter was handed to the timing line
    epoch: Option<u64>,
    /// sheet names drawn on this screen (forgotten when it ends)
    sheets: Vec<String>,
}

/// Never reads here for GameFiles: an unasked sheet goes to a helper; other readers read it now.
pub(crate) fn request_sheet(assets: &Assets, name: &str) -> SheetState {
    match assets.sheet_ready(name) {
        SheetState::Unread if assets.prefetch_sheets(&[name]).is_some() => SheetState::Reading,
        SheetState::Unread => assets.sheet(name).map_or(SheetState::Absent, SheetState::Ready),
        state => state,
    }
}

fn ready_sheet(assets: &Assets, name: &str) -> Option<SheetRef> {
    match request_sheet(assets, name) {
        SheetState::Ready(sheet) => Some(sheet),
        _ => None,
    }
}

/// The panel's picture (and the bar's sprites when [`BAR_ENV`] draws them), as the installed layout names them.
pub fn sheet_names(assets: &Assets) -> Vec<String> {
    let name_of = |widget: &str, key: &str| assets.fields(LAYOUT, widget).get(key).and_then(Value::as_str).map(str::to_owned);
    let mut names: Vec<String> = name_of("LoadScreenPanel", "englishFilename").into_iter().collect();
    if bar_drawn() {
        names.extend(name_of("LoadingBar", "filename"));
        let layout = assets.layout(LAYOUT);
        let border = jsonc::find(&layout, "LoadingBarBorder").and_then(|b| b.get("children")).and_then(Value::as_array);
        names.extend(border.into_iter().flatten().filter_map(|c| {
            assets.profile.resolve(c.get("fields").unwrap_or(&Value::Null)).get("filename").and_then(Value::as_str).map(str::to_owned)
        }));
    }
    names
}

/// Called when character select opens: helpers read what the Loading Screen row will draw (panel or corner logo).
pub fn prefetch(assets: &Assets, store: &d2r_ui::options::store::Shared) {
    let names = if on(store) {
        sheet_names(assets)
    } else if crate::ui::intro::corner_on(store) {
        crate::ui::corner_logo::sheet_names(assets)
    } else {
        return;
    };
    let _ = assets.prefetch_sheets(&names.iter().map(String::as_str).collect::<Vec<_>>());
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Attached sessions share an event-loop thread but own separate UI assets.
#[cfg(d2r_world_host)]
pub fn reset_attachment() {
    STATE.with_borrow_mut(|state| *state = State::default());
}

#[cfg(any(d2r_world_host, test))]
fn clear_state(mut forget: impl FnMut(&str)) {
    STATE.with_borrow_mut(|state| {
        for name in std::mem::take(&mut state.sheets) {
            forget(&name);
        }
        *state = State::default();
    });
}

/// Drops any loading-screen sheets cached in the realm overlay and clears the thread-local state.
#[cfg(d2r_world_host)]
pub fn clear_handoff(overlay: &mut Overlay) {
    clear_state(|name| {
        overlay.assets.forget_sheet(name);
    });
}

/// The progress of the current screen, 0..=1 (module note, AUTHORED).
fn progress(st: &State, world_drawn: bool) -> f32 {
    let armed = spawn::gate_generation() != st.era || spawn::wait().is_some();
    let effects = if armed { spawn::progress() } else { 0.0 };
    0.5 * f32::from(u8::from(world_drawn)) + 0.5 * effects
}

// A waypoint click sends 0x49 and closes the panel. The 1.14d load sequence runs from 0x05 to 0x04,
// but 0x05 and 0x03 can wait until the destination act is ready. Cover the old act immediately after
// sending a cross-act request. Continue through the load or time out after ACT_TRAVEL_LIMIT_S
// if the server silently refuses travel. `D2R_ACT_TRAVEL_SCREEN=0` waits for the server's act load.
static ACT_TRAVEL: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// AUTHORED limit of the screen of a waypoint travel to another act that the server has not answered.
pub const ACT_TRAVEL_LIMIT_S: f64 = 15.0;
pub fn act_travel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ACT_TRAVEL_SCREEN").map_or(true, |v| v.trim() != "0"))
}
/// Return the source and destination acts (1..=5) for travel between different acts.
pub fn act_travel(here: Option<u16>, level: u16) -> Option<(u8, u8)> {
    // `act_of_level` counts from 0 and answers 0 past the last act as well: only level ids of the table.
    let act = |level: u16| (1..1024).contains(&level).then(|| crate::wire::automap_party::act_of_level(u32::from(level)) + 1);
    let (from, to) = (act(here?)?, act(level)?);
    (from != to).then_some((from, to))
}
/// The game state owner wrote client 0x49 for `level` while the player stood in level `here`.
pub fn act_travel_sent(here: Option<u16>, level: u16) {
    let Some((from, to)) = act_travel(here, level).filter(|_| act_travel_on()) else { return };
    *ACT_TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    eprintln!("d2r-client acttravel: waypoint travel to level {level} (act {from} -> act {to}) sent; the loading screen shows from now (D2R_ACT_TRAVEL_SCREEN=0: at the server's act load)");
}
/// The game state owner read the server's act load (0x03) while a travel to another act waits: the server's part of
/// the wait. The window's own part follows in the "world changed" line.
pub fn act_travel_answered() {
    if let Some(at) = *ACT_TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) {
        eprintln!("d2r-client acttravel: the server's act load came {:.0} ms after the travel was sent", at.elapsed().as_secs_f64() * 1e3);
    }
}
/// Cancel any pending cross-act waypoint travel screen (travel timed out, menu reopened, or disconnect).
pub fn act_travel_cancel() {
    *ACT_TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
/// Whether a travel to another act waits for the server's act load (`world_drawn`: the old act is still drawn).
fn act_travel_pending(world_drawn: bool) -> bool {
    let mut sent = ACT_TRAVEL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(at) = *sent else { return false };
    if !world_drawn {
        eprintln!("d2r-client acttravel: the world changed {:.0} ms after the travel was sent; the screen continues as the level load", at.elapsed().as_secs_f64() * 1e3);
        *sent = None;
        return false;
    }
    if at.elapsed().as_secs_f64() > ACT_TRAVEL_LIMIT_S {
        eprintln!("d2r-client acttravel: no act load {ACT_TRAVEL_LIMIT_S:.0} s after the travel was sent; the screen ends");
        *sent = None;
        return false;
    }
    true
}

/// loadperf dynfix: the world frame failed for good (sticky device health). The loading screen then shows
/// this diagnostic in place of its "Loading" label instead of waiting forever; the full error is in the client log.
static WORLD_FAILED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Records a permanent world frame failure (first call wins). Returns whether this call recorded it.
pub fn world_failed(error: &str) -> bool {
    let mut g = WORLD_FAILED.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return false;
    }
    *g = Some(world_failed_label(error));
    true
}

/// The on-screen diagnostic: the first non-empty error line, bounded (UI text is a diagnostic, not a localized string).
fn world_failed_label(error: &str) -> String {
    let first = error.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("unknown error");
    let short: String = first.chars().take(96).collect();
    format!("Rendering stopped: {short} (see the client log)")
}

fn world_failed_now() -> Option<String> {
    WORLD_FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Image frame for the current progress fraction.
pub fn frame_of(frames: u32, progress: f32) -> u32 {
    ((frames.max(1) - 1) as f32 * progress.clamp(0.0, 1.0)).floor() as u32
}

/// clientload HOOK (`presentation::window::App::draw`, after the UI list is built and the HUD pass recorded,
/// before the list is encoded): appends the loading panel to `list` while the window loads; on the frame the screen
/// ends, frees its sheets.
#[allow(clippy::too_many_arguments)]
pub fn cover(overlay: &mut Overlay, renderer: &d2r_ui::gpu::Renderer, list: &mut DrawList, [w, h]: [u32; 2], world_drawn: bool, device: &wgpu::Device, epoch: u64) -> bool {
    STATE.with_borrow_mut(|st| {
        if st.epoch != Some(epoch) {
            st.epoch = Some(epoch);
            spawn::set_adapter(d2r_render::vram_tracking::adapter_key(device, &device.adapter_info()));
        }
        let travel = act_travel_pending(world_drawn);
        let loading = !world_drawn || crate::ui::spawn_waiting() || travel;
        if !loading || !on(&overlay.options.store) {
            if let Some(t) = st.since.take() {
                let mut freed = 0;
                if st.sheets.is_empty() {
                    st.sheets = sheet_names(&overlay.assets); // the screen ended before its picture arrived
                }
                for name in std::mem::take(&mut st.sheets) {
                    if let Some(s) = overlay.assets.forget_sheet(&name) {
                        freed += usize::from(renderer.forget_sheet(&s));
                    }
                }
                println!("d2r-client loadscreen: the loading screen ends after {:.1} s at progress {:.2}; {freed} sheets freed{}", t.elapsed().as_secs_f64(), st.best, vram());
            }
            return false;
        }
        let first = st.since.is_none();
        if first {
            *st = State { since: Some(Instant::now()), era: spawn::gate_generation(), epoch: st.epoch, ..State::default() };
        }
        st.best = st.best.max(progress(st, world_drawn && !travel));
        let p = st.best;
        let t0 = Instant::now();
        let mut names = Vec::new();
        let out = overlay.custom(&Input::default(), w, h, |ui| names = draw(ui, p));
        list.quads.extend(out.list.quads);
        if st.sheets.is_empty() && !names.is_empty() {
            let after = st.since.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
            println!("d2r-client loadscreen: the picture draws {after:.0} ms after the screen shows");
            st.sheets = names;
        }
        if first {
            println!("d2r-client loadscreen: the loading screen shows ({LAYOUT}; first frame drawn in {:.0} ms){}", t0.elapsed().as_secs_f64() * 1e3, vram());
        }
        true
    })
}

fn vram() -> String {
    spawn::vram_now().map_or(String::new(), |(u, b)| format!("; local video memory use {:.2} GB of a {:.2} GB budget", spawn::gb(u), spawn::gb(b)))
}

/// `D2R_CLIENT_LOADSCREEN_BAR=1` draws the layout's loading bar and its border (module note: retail shows none).
pub const BAR_ENV: &str = "D2R_CLIENT_LOADSCREEN_BAR";

/// Whether the loading bar is drawn for a [`BAR_ENV`] value.
pub fn bar_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
}

/// Whether the loading panel showed on the last frame or an act travel waits for its loading screen (the server's act
/// load can move the hero to the destination level while the old act is still drawn).
pub fn covering() -> bool {
    STATE.with_borrow(|st| st.since.is_some()) || ACT_TRAVEL.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn bar_drawn() -> bool {
    static BAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BAR.get_or_init(|| bar_on(std::env::var(BAR_ENV).ok().as_deref()))
}

/// Draws the panel at `progress`; returns the sheets drawn (one still being read is left out).
pub fn draw(ui: &mut Ui, progress: f32) -> Vec<String> {
    let bar_drawn = bar_drawn();
    let assets = ui.assets;
    let lay = assets.layout(LAYOUT);
    let field = |name: &str| assets.fields(LAYOUT, name);
    let mut names = Vec::new();
    // LoadBackground: the whole window (colour UNRESOLVED: black)
    let (sw, sh) = (ui.w, ui.h);
    ui.fill(Rect::new(0., 0., sw, sh), [0., 0., 0., 1.]);
    // LoadingScreenImage with the panel's file
    let panel = field("LoadScreenPanel");
    let image = field("LoadingScreenImage");
    if let Some(name) = panel.get("englishFilename").and_then(Value::as_str) {
        let r = rect_of(image.get("rect"));
        let at = ui.anchored(xy_of(image.get("anchor")), [r.x, r.y]);
        if let Some(s) = ready_sheet(assets, name) {
            ui.image(name, frame_of(s.frames, progress), at, [1.; 4]);
            names.push(name.to_string());
        }
    }
    // LoadingBarBorder and its image (both widgets carry the name: the image is the rectangle's child)
    if let Some(border) = jsonc::find(&lay, "LoadingBarBorder").filter(|_| bar_drawn) {
        let f = assets.profile.resolve(border.get("fields").unwrap_or(&Value::Null));
        let r = rect_of(f.get("rect"));
        let at = ui.anchored(xy_of(f.get("anchor")), [r.x, r.y]);
        for c in border.get("children").and_then(Value::as_array).into_iter().flatten() {
            let cf = assets.profile.resolve(c.get("fields").unwrap_or(&Value::Null));
            if let Some(name) = cf.get("filename").and_then(Value::as_str).filter(|n| ready_sheet(assets, n).is_some()) {
                let cr = rect_of(cf.get("rect"));
                ui.image(name, 0, [at[0] + ui.px(cr.x), at[1] + ui.px(cr.y)], [1.; 4]);
                names.push(name.to_string());
            }
        }
    }
    // LoadingBar: the sprite cut at the fraction
    let bar = field("LoadingBar");
    if bar_drawn
        && let Some(name) = bar.get("filename").and_then(Value::as_str)
        && let Some(s) = ready_sheet(assets, name)
    {
        let r = rect_of(bar.get("rect"));
        let at = ui.anchored(xy_of(bar.get("anchor")), [r.x, r.y]);
        let tint = jsonc::color_of(bar.get("color")).unwrap_or([1.; 4]);
        let [fw, fh] = [s.frame_w as f32, s.h as f32];
        let p = progress.clamp(0.0, 1.0);
        if p > 0.0 {
            ui.image_part(&s, 0, [0., 0., fw * p, fh], Rect::new(at[0], at[1], ui.px(fw) * p, ui.px(fh)), tint);
        }
        names.push(name.to_string());
    }
    // Loading: the text, its alt style when it does not fit
    let text = field("Loading");
    if let Some(source) = text.get("text").and_then(Value::as_str) {
        let label = world_failed_now().unwrap_or_else(|| assets.text(source)); // loadperf dynfix: failure diagnostic
        let r = rect_of(text.get("rect"));
        let at = ui.anchored(xy_of(text.get("anchor")), [r.x, r.y]);
        let area = Rect::new(at[0], at[1], ui.px(r.w), ui.px(r.h));
        let mut st = style::style_of(text.get("style").unwrap_or(&Value::Null));
        if text.get("useAltStyleIfDoesntFit").and_then(Value::as_bool) == Some(true) && ui.text_width(&label, &st) > area.w {
            if let Some(alt) = text.get("altStyle") {
                st = style::style_of(alt);
            }
        }
        ui.text(&label, &st, area);
    }
    names
}

/// `d2r-client loadscreen-check DIR [WxH]`: headless GPU frames of the panel at progress 0, 0.25, 0.5, 0.75 and 1
/// (default 1920 x 1080), the first draw's time, the image's bytes and whether its texture leaves the device cache
/// after the screen ends. Writes `loadscreen-<p>.png` and `loadscreen-check.log` into DIR.
pub fn check(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::path::PathBuf::from(args.first().ok_or("Usage: d2r-client loadscreen-check DIR [WxH]")?);
    let [w, h] = match args.get(1).and_then(|s| s.split_once('x')) {
        Some((a, b)) => [a.parse()?, b.parse()?],
        None => [1920u32, 1080u32],
    };
    std::fs::create_dir_all(&dir)?;
    crate::play::open_assets()?;
    let mut overlay = Overlay::new(Box::new(d2r_ui::assets::GameReader::new()?), None)?;
    overlay.assets.set_large_font(false);
    let mut log = Vec::new();
    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, force_fallback_adapter: false, compatible_surface: None, apply_limit_buckets: false }))?;
    let info = adapter.get_info();
    log.push(format!("adapter {} ({:?}), frame {w} x {h}", info.name, info.backend));
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("loadscreen check"), ..Default::default() }))?;
    spawn::set_adapter(d2r_render::vram_tracking::adapter_key(&device, &device.adapter_info()));
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("loadscreen check"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        texture_binding_view_dimension: None,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let pitch = (w * 4).div_ceil(256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor { label: Some("loadscreen read-back"), size: u64::from(pitch * h), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, FORMAT);
    log.push(format!("before the first draw: {}", vram().trim_start_matches("; ")));
    let t0 = Instant::now();
    for name in sheet_names(&overlay.assets) {
        overlay.assets.sheet(&name);
    }
    log.push(format!("sheets read and decoded in {:.0} ms (a helper's work in the play window)", t0.elapsed().as_secs_f64() * 1e3));
    let mut names = Vec::new();
    for (i, p) in [0.0f32, 0.25, 0.5, 0.75, 1.0].into_iter().enumerate() {
        let t0 = Instant::now();
        let out = overlay.custom(&Input::default(), w, h, |ui| names = draw(ui, p));
        let cpu = t0.elapsed().as_secs_f64() * 1e3;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("loadscreen check") });
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("loadscreen clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 }), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        }));
        renderer.encode(&device, &queue, &mut encoder, &view, &out.list, overlay.glyphs(), w, h);
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()??;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        {
            let data = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?;
            for row in 0..h as usize {
                rgba.extend_from_slice(&data[row * pitch as usize..row * pitch as usize + w as usize * 4]);
            }
        }
        readback.unmap();
        let name = format!("loadscreen-{:03}.png", (p * 100.0).round() as u32);
        d2r_cinema::save_png(&dir.join(&name), &rgba, w, h)?;
        let frames = names.first().and_then(|n| overlay.assets.sheet(n)).map_or(0, |s| s.frames);
        log.push(format!("progress {p:.2}: image frame {} of {frames}, {} quads, list built in {cpu:.0} ms{}, {name}", frame_of(frames, p), out.list.quads.len(), if i == 0 { " (first draw)" } else { "" }));
    }
    for n in &names {
        if let Some(s) = overlay.assets.sheet(n) {
            log.push(format!("sheet {n}: {} frames of {} x {}, {:.1} MB RGBA", s.frames, s.frame_w, s.h, s.rgba.len() as f64 / 1e6));
        }
    }
    log.push(format!("after the draws: {}", vram().trim_start_matches("; ")));
    let mut freed = 0;
    for n in &names {
        if let Some(s) = overlay.assets.forget_sheet(n) {
            freed += usize::from(renderer.forget_sheet(&s));
        }
    }
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    log.push(format!("forget: {freed} of {} sheet textures left the device cache; {}", names.len(), vram().trim_start_matches("; ")));
    let text = log.join("\n") + "\n";
    print!("{text}");
    std::fs::write(dir.join("loadscreen-check.log"), text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    static COVER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Only a waypoint travel into another act shows its screen at the request.
    #[test]
    fn only_a_travel_to_another_act_shows_its_screen_at_the_request() {
        let _guard = COVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(super::act_travel(Some(1), 40), Some((1, 2)), "Rogue Encampment to Lut Gholein");
        assert_eq!(super::act_travel(Some(75), 103), Some((3, 4)), "Kurast Docks to the Pandemonium Fortress");
        assert_eq!(super::act_travel(Some(109), 1), Some((5, 1)), "Harrogath to the Rogue Encampment");
        assert_eq!(super::act_travel(Some(1), 3), None, "the Cold Plains: the same act (travel's screen)");
        assert_eq!(super::act_travel(Some(40), 74), None, "inside Act II");
        assert_eq!(super::act_travel(None, 40), None, "no confirmed level: no screen before the server answers");
        assert_eq!(super::act_travel(Some(0), 40), None, "no level id");
        assert_eq!(super::act_travel(Some(1), 2000), None, "past the level table");
        super::act_travel_sent(Some(1), 40);
        assert!(super::covering());
        super::act_travel_cancel();
        assert!(!super::act_travel_pending(true));
    }
    use super::*;

    /// The legacy frame rule: frame 0 at the start, the last frame only at the end, never past it.
    #[test]
    fn the_loading_bar_is_off_like_retail() {
        assert!(!super::bar_on(None), "retail: no bar under the loading image");
        assert!(!super::bar_on(Some("0")) && !super::bar_on(Some("")));
        assert!(super::bar_on(Some("1")) && super::bar_on(Some(" on ")));
    }

    #[test]
    fn loadscreen_frame_follows_progress() {
        assert_eq!(frame_of(10, 0.0), 0);
        assert_eq!(frame_of(10, 0.5), 4);
        assert_eq!(frame_of(10, 0.99), 8);
        assert_eq!(frame_of(10, 1.0), 9);
        assert_eq!(frame_of(10, 2.0), 9);
        assert_eq!(frame_of(0, 1.0), 0);
    }

    /// The Loading Screen row picks one cover. `fit` (the default) shows the panel,
    /// `corner` the corner logo (the panel stays away, so ui's `corner = loading && !panel && ...` draws it),
    /// `off` neither.
    #[test]
    fn loadscreen_panel_only_for_the_fit_row() {
        use d2r_ui::options::store::{self, MemBackend, Store};
        let shared = |doc: &str| -> store::Shared {
            let mut b = MemBackend::default();
            b.docs.insert(store::DOC.into(), doc.into());
            std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(b), |_| None)))
        };
        let row = |v: &str| shared(&format!(r#"{{"format":"d2rvs-options","version":2,"options":{{"viewer.loading_screen":"{v}"}}}}"#));
        let fit = shared(r#"{"format":"d2rvs-options","version":2,"options":{}}"#);
        let world = cfg!(feature = "world");
        assert_eq!(on(&fit), world, "the default row shows the panel");
        assert_eq!(on(&row("fit")), world);
        assert!(!on(&row("corner")), "corner: the corner logo, not the panel");
        assert_eq!(crate::ui::intro::corner_on(&row("corner")), true);
        assert!(!on(&row("off")));
    }

    #[test]
    fn clear_handoff_resets_covering_and_drains_cached_sheets() {
        let _guard = COVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        STATE.with_borrow_mut(|state| {
            state.since = Some(Instant::now());
            state.sheets = vec!["Loading/loadingscreen_blank".into(), "Loading/loadingBar".into()];
        });
        assert!(covering());
        let mut forgotten = Vec::new();
        clear_state(|name| forgotten.push(name.to_owned()));
        assert!(!covering());
        assert_eq!(forgotten, ["Loading/loadingscreen_blank", "Loading/loadingBar"]);
        STATE.with_borrow(|state| {
            assert!(state.since.is_none());
            assert!(state.sheets.is_empty());
        });

        #[cfg(d2r_world_host)]
        {
            STATE.with_borrow_mut(|state| {
                state.since = Some(Instant::now());
                state.sheets = vec!["Loading/loadingscreen_blank".into()];
            });
            assert!(covering());
            reset_attachment();
            assert!(!covering());
            STATE.with_borrow(|state| {
                assert!(state.since.is_none());
                assert!(state.sheets.is_empty());
            });
        }
    }
}

#[cfg(test)]
mod world_failed_tests {
    #[test]
    fn label_is_first_line_bounded() {
        let l = super::world_failed_label("
  sticky device health: uncaptured: Validation Error

Caused by: x");
        assert_eq!(l, "Rendering stopped: sticky device health: uncaptured: Validation Error (see the client log)");
        let long = "e".repeat(300);
        assert!(super::world_failed_label(&long).len() < 140);
        assert_eq!(super::world_failed_label(""), "Rendering stopped: unknown error (see the client log)");
    }
}
