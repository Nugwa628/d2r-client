//! cinema: the front end's Cinematics menu and Credits roll in a window, and their headless GPU check.
//!
//! `d2r-client cinema [--credits]` opens the Cinematics menu (or the Credits) in a window; closing it ends the
//! process. The realm character select screen opens the same screens from its left-panel buttons through
//! [`d2r_cinema::open_cinematics`] and [`d2r_cinema::open_credits`] (its HOOK).
//! `d2r-client cinema --check DIR` renders headless 1920 x 1080 GPU frames: the menu over the character select
//! screen, one frame of the first cinematic, three frames of the credits roll, and compares the GPU movie picture
//! with the CPU conversion of the same decoded frame.
//! `d2r-client cinema --font-check DIR` renders headless 1920 x 1080 GPU frames of screens with much text for the
//! point size check, including the pause menu, the quest log, the Join Game lobby, the
//! character select screen, an item tooltip and the credits roll. The sample names and rows are AUTHORED.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2r_cinema::gpu::MoviePass;
use d2r_cinema::{CinemaEvent, CinemaScreen, Keys};
use d2r_ui::assets::GameReader;
use d2r_ui::frontend::character_select::CharacterSelect;
use d2r_ui::frontend::{CharacterRow, Layouts};
use d2r_ui::overlay::Overlay;
use d2r_ui::ui::Input;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

const USAGE: &str = "Usage: d2r-client cinema [--credits] [--check DIR] [--font-check DIR]";
const FRAME: Duration = Duration::from_millis(16);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut credits = false;
    let mut check = None;
    let mut font_check = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--credits" => credits = true,
            "--check" => check = Some(std::path::PathBuf::from(it.next().ok_or("--check needs a directory")?)),
            "--font-check" => font_check = Some(std::path::PathBuf::from(it.next().ok_or("--font-check needs a directory")?)),
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other}; {USAGE}").into()),
        }
    }
    crate::play::open_assets()?;
    let mut overlay = Overlay::new(Box::new(GameReader::new()?), None)?;
    overlay.assets.set_large_font(false);
    if let Some(dir) = font_check {
        return self::font_check(&dir, overlay).map_err(|e| format!("font check failed: {e}").into());
    }
    if let Some(dir) = check {
        return self::check(&dir, overlay).map_err(|e| format!("cinema check failed: {e}").into());
    }
    let screen = if credits { d2r_cinema::open_credits(&overlay.assets)? } else { d2r_cinema::open_cinematics(&overlay.assets)? };
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App { overlay, screen, gfx: None, input: Input::default(), keys: Keys::default(), last: Instant::now(), next_frame: None, done: false, error: None };
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}

struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: d2r_ui::gpu::Renderer,
    movie: MoviePass,
}

impl Gfx {
    /// The realm window's device setup (`realm_ui.rs` `Gfx::new`).
    fn new(window: Arc<Window>) -> Result<Self, String> {
        let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("graphics adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("d2r-client cinema"), ..Default::default() }))
            .map_err(|e| format!("graphics device: {e}"))?;
        let size = window.inner_size();
        let mut config = surface.get_default_config(&adapter, size.width.max(1), size.height.max(1)).ok_or("the window surface does not support this adapter")?;
        let caps = surface.get_capabilities(&adapter);
        if let Some(f) = [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Bgra8Unorm].into_iter().find(|f| caps.formats.contains(f)) {
            config.format = f;
        }
        config.present_mode = crate::display::initial_present_mode(true, &caps.present_modes);
        config.desired_maximum_frame_latency = crate::surface::frame_latency_for_window(&window, config.desired_maximum_frame_latency);
        crate::surface::configure_once(&surface, &device, &config)?;
        let renderer = d2r_ui::gpu::Renderer::new(&device, &queue, config.format);
        let movie = MoviePass::new(&device, config.format);
        Ok(Self { window, surface, device, queue, config, renderer, movie })
    }
}

struct App {
    overlay: Overlay,
    screen: CinemaScreen,
    gfx: Option<Gfx>,
    input: Input,
    keys: Keys,
    last: Instant,
    next_frame: Option<Instant>,
    done: bool,
    error: Option<String>,
}

impl App {
    fn draw(&mut self) {
        let Some(g) = self.gfx.as_mut() else { return };
        if self.error.is_some() {
            return;
        }
        let (acquired, error) = crate::surface::acquire_named(&g.surface, &g.device);
        let frame = match acquired {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                self.next_frame = Some(Instant::now() + crate::display::OCCLUDED_RETRY);
                return;
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.error = crate::surface::configure_once(&g.surface, &g.device, &g.config).err();
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                self.error = Some(error.unwrap_or_else(|| "surface texture validation error".into()));
                return;
            }
        };
        let (w, h) = (g.config.width, g.config.height);
        let now = Instant::now();
        self.input.dt = (now - self.last).as_secs_f32().min(0.25);
        self.last = now;
        let keys = std::mem::take(&mut self.keys);
        let screen = &mut self.screen;
        let mut event = None;
        let out = self.overlay.custom(&self.input, w, h, |ui| event = screen.draw(ui, keys));
        self.keys.down_held = keys.down_held;
        self.input.pressed = false;
        self.input.released = false;
        self.input.wheel = 0;
        match event {
            Some(CinemaEvent::Closed) => self.done = true,
            Some(CinemaEvent::Error(e)) => eprintln!("cinema: {e}"),
            None => {}
        }
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("d2r-client cinema") });
        let movie = self.screen.movie(w, h);
        g.movie.encode(&g.device, &g.queue, &mut encoder, &view, movie.as_ref(), w, h);
        g.renderer.encode(&g.device, &g.queue, &mut encoder, &view, &out.list, self.overlay.glyphs(), w, h);
        g.queue.submit([encoder.finish()]);
        crate::display::pre_present_notify(&g.window, g.window.has_focus());
        g.queue.present(frame);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attributes = Window::default_attributes().with_title("Diablo II - Cinematics").with_inner_size(LogicalSize::new(1600., 900.));
        match event_loop.create_window(attributes).map_err(|e| format!("window: {e}")).and_then(|w| Gfx::new(Arc::new(w))) {
            Ok(g) => self.gfx = Some(g),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.done || self.error.is_some() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        let wait = if let Some(g) = &self.gfx {
            let (due, next) = crate::display::poll_paced_redraw(&mut self.next_frame, now, FRAME);
            if due {
                g.window.request_redraw();
            }
            next
        } else {
            now + FRAME
        };
        event_loop.set_control_flow(ControlFlow::WaitUntil(wait));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(s) => {
                self.next_frame = None;
                if let Some(g) = self.gfx.as_mut()
                    && s.width > 0
                    && s.height > 0
                {
                    g.config.width = s.width;
                    g.config.height = s.height;
                    if self.error.is_none() {
                        self.error = crate::surface::configure_once(&g.surface, &g.device, &g.config).err();
                    }
                }
            }
            WindowEvent::Focused(focused) => {
                d2r_audio::music::set_window_focused(focused);
                if focused {
                    self.next_frame = None;
                } else {
                    self.keys = Keys::default();
                    self.input.down = false;
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.input.cursor = [position.x as f32, position.y as f32],
            WindowEvent::CursorLeft { .. } => self.input.cursor = [-1., -1.],
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.input.down = state == ElementState::Pressed;
                if self.input.down {
                    self.input.pressed = true;
                } else {
                    self.input.released = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::ArrowDown) => self.keys.down_held = pressed,
                    Key::Named(NamedKey::Escape) if pressed && !event.repeat => self.keys.escape = true,
                    Key::Named(NamedKey::Enter) if pressed && !event.repeat => self.keys.enter = true,
                    Key::Named(NamedKey::Space) if pressed && !event.repeat => self.keys.space = true,
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => self.draw(),
            _ => {}
        }
    }
}

/// The headless GPU target and its read-back.
struct Headless {
    device: wgpu::Device,
    queue: wgpu::Queue,
    target: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    renderer: d2r_ui::gpu::Renderer,
    movie: MoviePass,
    adapter: String,
}

const W: u32 = 1920;
const H: u32 = 1080;

impl Headless {
    fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("graphics adapter: {e}"))?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("d2r-client cinema check"), ..Default::default() }))
            .map_err(|e| format!("graphics device: {e}"))?;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cinema check target"),
            size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor { label: Some("cinema check readback"), size: u64::from(W * H * 4), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let renderer = d2r_ui::gpu::Renderer::new(&device, &queue, FORMAT);
        let movie = MoviePass::new(&device, FORMAT);
        Ok(Self { device, queue, target, view, readback, renderer, movie, adapter: format!("{} ({:?})", info.name, info.backend) })
    }

    /// One frame: the screen's movie (black without one) under the UI list.
    fn render(&mut self, screen: Option<&CinemaScreen>, list: &d2r_ui::draw::DrawList, glyphs: &d2r_ui::text::Atlas) -> Result<Vec<u8>, String> {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("cinema check") });
        let movie = screen.and_then(|s| s.movie(W, H));
        self.movie.encode(&self.device, &self.queue, &mut encoder, &self.view, movie.as_ref(), W, H);
        self.renderer.encode(&self.device, &self.queue, &mut encoder, &self.view, list, glyphs, W, H);
        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &self.readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: Some(H) } },
            wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let slice = self.readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let _ = self.device.poll(wgpu::PollType::Poll);
            match rx.try_recv() {
                Ok(r) => break r.map_err(|e| format!("map: {e}"))?,
                Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => return Err(format!("read-back: {e:?}")),
            }
        }
        let rgba = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?.to_vec();
        self.readback.unmap();
        Ok(rgba)
    }
}

fn sample_rows() -> Vec<CharacterRow> {
    // Use three expansion characters with sample names.
    [("Cinemaone", 1u8, 87u8), ("Cinematwo", 3, 74), ("Cinemathree", 6, 12)]
        .into_iter()
        .map(|(n, class, level)| CharacterRow { name: n.into(), class, level, hardcore: false, dead: false, expansion: true, ladder: false, title: None })
        .collect()
}

fn check(dir: &Path, mut overlay: Overlay) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t0 = Instant::now();
    let mut log = Vec::new();
    let layouts = Layouts::load(&overlay.assets)?;
    let mut gpu = Headless::new()?;
    log.push(format!("adapter {}", gpu.adapter));
    let idle = Input { cursor: [-1., -1.], dt: 1. / 30., ..Default::default() };
    let rows = sample_rows();
    let mut select = CharacterSelect::default();

    // 1. the Cinematics menu over character select (two frames: layouts settle from the previous frame)
    let mut menu = d2r_cinema::open_cinematics(&overlay.assets)?;
    menu.headless = true;
    let mut out = None;
    for _ in 0..2 {
        out = Some(overlay.custom(&idle, W, H, |ui| {
            select.draw(ui, &layouts, &rows, false, &[]);
            menu.draw(ui, Keys::default());
        }));
    }
    let shot = |gpu: &mut Headless, overlay: &Overlay, screen: &CinemaScreen, list: &d2r_ui::draw::DrawList, name: &str, log: &mut Vec<String>| -> Result<Vec<u8>, String> {
        let rgba = gpu.render(Some(screen), list, overlay.glyphs())?;
        let path = dir.join(name);
        d2r_cinema::save_png(&path, &rgba, W, H)?;
        log.push(format!("frame {}", path.display()));
        Ok(rgba)
    };
    shot(&mut gpu, &overlay, &menu, &out.take().expect("frame").list, "cinema-menu.png", &mut log)?;

    // 2. one frame of the first cinematic (as its button does), 30 s in
    let start_ms = 30_000;
    menu.play(0, start_ms);
    let t = Instant::now();
    let mut list = None;
    for _ in 0..3 {
        let mut ev = None;
        list = Some(overlay.custom(&idle, W, H, |ui| ev = menu.draw(ui, Keys::default())).list);
        if let Some(e) = ev {
            return Err(format!("cinematic: {e:?}"));
        }
    }
    let player = menu.player().ok_or("the cinematic did not start")?;
    let (pts, dropped) = (player.movie.shown().map(|f| f.pts_ms), player.movie.dropped);
    log.push(format!("cinematic {} at {:?} ms (asked {start_ms}), {:.1} s to the frame, {dropped} frames skipped, header {:?}", d2r_cinema::catalog::CINEMATICS[0].base, pts, t.elapsed().as_secs_f32(), player.movie.header()));
    let rgba = shot(&mut gpu, &overlay, &menu, &list.take().expect("frame"), "cinema-playing.png", &mut log)?;
    if let Some(v) = menu.movie(W, H) {
        let mut cpu = vec![0u8; (W * H * 4) as usize];
        for p in cpu.chunks_mut(4) {
            p[3] = 255;
        }
        d2r_cinema::movie::paint_rgba(v.frame, &mut cpu, W, H, v.dst);
        let (mut sum, mut max) = (0u64, 0u8);
        for (a, b) in rgba.iter().zip(&cpu) {
            let d = a.abs_diff(*b);
            sum += u64::from(d);
            max = max.max(d);
        }
        log.push(format!("GPU vs CPU conversion: mean abs {:.3} / 255, max {max} (bilinear vs nearest chroma)", sum as f64 / rgba.len() as f64));
    }

    // 3. the credits roll: three frames 3 s apart
    let mut credits = d2r_cinema::open_credits(&overlay.assets)?;
    credits.headless = true;
    let mut t_s = 0.;
    for (i, at) in [6.0f32, 9., 12.].into_iter().enumerate() {
        let mut list = None;
        while t_s < at {
            let mut ev = None;
            list = Some(overlay.custom(&idle, W, H, |ui| ev = credits.draw(ui, Keys::default())).list);
            if let Some(e) = ev {
                return Err(format!("credits closed early: {e:?}"));
            }
            t_s += idle.dt;
        }
        let roll = credits.credits_roll().ok_or("no roll")?;
        let scrolled = roll.scrolled;
        let shown = credits.player().and_then(|p| p.movie.shown().map(|f| f.pts_ms));
        log.push(format!("credits {t_s:.2} s: scrolled {scrolled:.0} layout units, background frame {shown:?} ms"));
        shot(&mut gpu, &overlay, &credits, &list.take().expect("frame"), &format!("cinema-credits-{}.png", i + 1), &mut log)?;
    }
    log.push(format!("total {:.1} s", t0.elapsed().as_secs_f32()));
    for l in &log {
        println!("cinema check: {l}");
    }
    std::fs::write(dir.join("cinema-check.log"), log.join("\n") + "\n").map_err(|e| e.to_string())?;
    println!("cinema check: ok");
    Ok(())
}

/// `--font-check DIR`: see the module notes. Each screen draws two frames (layouts settle from the previous frame).
fn font_check(dir: &Path, mut overlay: Overlay) -> Result<(), String> {
    use d2r_ui::assets::Files;
    use d2r_ui::draw::{DrawList, Rect};
    use d2r_ui::frontend::chat::ChatView;
    use d2r_ui::frontend::friends::FriendsView;
    use d2r_ui::frontend::ladder::LadderView;
    use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow, Lobby, LobbyFrame, TAB_JOIN};
    use d2r_ui::item_tooltip::{self, Line, Look, Tint};
    use d2r_ui::overlay::Screen;
    use d2r_ui::quest_log_panel::{self, QuestLogLayout, QuestLogPanel, QuestLogView, QuestNames};
    use d2r_ui::text::{PX_PER_POINT, em_px};

    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t0 = Instant::now();
    let mut log = vec![format!("PX_PER_POINT {PX_PER_POINT:.5}; em at 1080 lines: 26 pt {} px, 36 pt {} px, 38 pt {} px", em_px(26., 0.5), em_px(36., 0.5), em_px(38., 0.5))];
    let layouts = Layouts::load(&overlay.assets)?;
    let mut gpu = Headless::new()?;
    log.push(format!("adapter {}", gpu.adapter));
    let idle = Input { cursor: [-1., -1.], dt: 1. / 30., ..Default::default() };
    let shot = |gpu: &mut Headless, overlay: &Overlay, screen: Option<&CinemaScreen>, list: &DrawList, name: &str, log: &mut Vec<String>| -> Result<(), String> {
        let rgba = gpu.render(screen, list, overlay.glyphs())?;
        let path = dir.join(name);
        d2r_cinema::save_png(&path, &rgba, W, H)?;
        log.push(format!("frame {} ({} quads)", path.display(), list.quads.len()));
        Ok(())
    };
    let two = |overlay: &mut Overlay, f: &mut dyn FnMut(&mut d2r_ui::ui::Ui<'_>)| {
        let _ = overlay.custom(&idle, W, H, &mut *f);
        overlay.custom(&idle, W, H, f).list
    };

    // 1. the pause menu
    overlay.open(Screen::Pause);
    let _ = overlay.frame(&idle, W, H);
    let list = overlay.frame(&idle, W, H).list;
    overlay.open(Screen::Closed);
    shot(&mut gpu, &overlay, None, &list, "font-pause.png", &mut log)?;

    // 2. the quest log, Act I, the first quest selected
    let reader = GameReader::new().map_err(|e| e.to_string())?;
    let names = QuestNames::load(|p| reader.read(p), quest_log_panel::DEFAULT_LANGUAGE)?;
    let quest_layout = QuestLogLayout::load(&overlay.assets, quest_log_panel::Variant::Expansion)?;
    let mut quests = QuestLogPanel::default();
    quests.set_open(true);
    quests.select(&quest_layout, 0);
    let list = two(&mut overlay, &mut |ui| {
        let _ = quests.draw(ui, &quest_layout, &names, &QuestLogView::default());
    });
    shot(&mut gpu, &overlay, None, &list, "font-quest-log.png", &mut log)?;

    // 3. the Join Game lobby with a selected game and its details
    let me = CharacterRow { name: "Vexamara".into(), class: 1, level: 24, expansion: true, ..Default::default() };
    let games = vec![
        GameRow { name: "cows-4".into(), players: 3, ..Default::default() },
        GameRow { name: "baal run 12".into(), players: 7, ..Default::default() },
        GameRow { name: "trade".into(), players: 1, ..Default::default() },
    ];
    let details = GameDetailsRow { name: "baal run 12".into(), elapsed_s: 754, level_range: Some((14, 34)), description: "fast runs".into(), players: vec![("Orvalin".into(), 3, 61), ("Mirelle".into(), 0, 40)] };
    let mut lobby = Lobby::open(TAB_JOIN);
    lobby.selected = Some("baal run 12".into());
    lobby.join_name.set_text("baal run 12");
    let frame = LobbyFrame { character: &me, games: &games, details: Some(&details), max_difficulty: 1, busy: false, chat: ChatView::default(), friends: FriendsView::default(), ladder: LadderView::default(), members: &[], right_click: None }; // Lobby's new LobbyFrame fields (merge seam)
    let list = two(&mut overlay, &mut |ui| {
        let _ = lobby.draw(ui, &layouts, &frame, &[]);
    });
    shot(&mut gpu, &overlay, None, &list, "font-lobby-join.png", &mut log)?;

    // 4. the character select screen
    let rows = sample_rows();
    let mut select = CharacterSelect::default();
    let list = two(&mut overlay, &mut |ui| {
        let _ = select.draw(ui, &layouts, &rows, false, &[]);
    });
    shot(&mut gpu, &overlay, None, &list, "font-character-select.png", &mut log)?;

    // 5. an item tooltip (a set shield's rows)
    let look = Look::from_assets(&overlay.assets);
    let lines = [
        Line::new("Sigon's Guard", Tint::Set),
        Line::new("Tower Shield", Tint::Set),
        Line::new("Defense: 45", Tint::Default),
        Line::new("Chance to Block: 54%", Tint::Default),
        Line::new("Durability: 60 of 60", Tint::Default),
        Line::new("Required Strength: 75", Tint::Red),
        Line::new("Required Level: 6", Tint::Default),
        Line::new("+20% Increased Chance of Blocking", Tint::Magic),
        Line::new("+1 to All Skills", Tint::Magic),
    ];
    let mut tip = None;
    let mut tip_line = 0.;
    let list = two(&mut overlay, &mut |ui| {
        // a mid grey backdrop (check aid, not game art) so the installed 0.75 black box shows
        ui.list.rect(Rect::new(0., 0., ui.w, ui.h), [0.35, 0.35, 0.35, 1.]);
        tip_line = ui.line_h(&look.font);
        tip = item_tooltip::draw(ui, &look, Rect::new(900., 760., 112., 112.), &lines);
    });
    log.push(format!("item tooltip: line height {tip_line} px, box {tip:?} (grey backdrop is a check aid)"));
    shot(&mut gpu, &overlay, None, &list, "font-item-tooltip.png", &mut log)?;

    // 6. the credits roll at 6 s over its movie
    let mut credits = d2r_cinema::open_credits(&overlay.assets)?;
    credits.headless = true;
    let mut t_s = 0.;
    let mut list = None;
    while t_s < 6. {
        let mut ev = None;
        list = Some(overlay.custom(&idle, W, H, |ui| ev = credits.draw(ui, Keys::default())).list);
        if let Some(e) = ev {
            return Err(format!("credits closed early: {e:?}"));
        }
        t_s += idle.dt;
    }
    shot(&mut gpu, &overlay, Some(&credits), &list.take().ok_or("no credits frame")?, "font-credits.png", &mut log)?;

    log.push(format!("missing assets {:?}", overlay.assets.missing.borrow()));
    log.push(format!("total {:.1} s", t0.elapsed().as_secs_f32()));
    for l in &log {
        println!("font check: {l}");
    }
    std::fs::write(dir.join("font-check.log"), log.join("\n") + "\n").map_err(|e| e.to_string())?;
    println!("font check: ok");
    Ok(())
}
