//! The in-window recorder of the connected client (the Controls row `record`, K by default; the Video
//! page's Recording block, `d2r_options::record`).
//!
//! It is the viewer's recorder: `record.rs` of `map-viewer` is compiled into the client unchanged (`#[path]`,
//! cargo feature `map-record`, part of `world`): swap image after the UI -> NV12 compute pass -> staging ring ->
//! writer thread -> ffmpeg stdin. By default the recorder uses HEVC NVENC `-cq 26` if the probe succeeds
//! and libx264 CRF 26 otherwise. Mixed audio is encoded as AAC. The recorder uses `D2R_FFMPEG` or searches
//! beside the executable, on `PATH` and in common installation folders. Each recording reads the options
//! page's settings and `D2R_RECORD_*` overrides.
//!
//! Client glue (this file, AUTHORED):
//! - The recorder starts at the first record key or the first frame with the Options window open (it then fills the
//!   page's status board), so no encoder probe runs while the client loads.
//! - The key: the Controls row `record` (K; F9 stays the viewer's hidden alias only there), from the game screen
//!   and the menus, not while the chat box takes text or a Controls row captures a key.
//! - Files: `recordings/record-<unix time>-<n>.mp4` beside the exe (`D2R_CLIENT_RECORD_DIR` replaces the folder).
//! - The window image: `Rgba8Unorm` (the client's preferred swap format) and `Rgba16Float` go to the recorder as
//!   they are. A `Bgra8Unorm` window (a surface without `Rgba8Unorm`) is turned into RGBA first ([`BgraToRgba`],
//!   round 10): the recorder's copy into its `Rgba8Unorm` capture texture needs the same layout. Other formats refuse
//!   the start with a notice.
//! - A window size change ends the running recording (notice), and the idle recorder takes the new size.
//! - Sound: the output mixer's tap (`d2r_audio::mix::Mixer::tap`) while a recording wants audio, stereo blocks
//!   into `push_audio`, as the viewer's sound does.
//! - The pointer: the frame of the client's HD hand cursor ([`super::cursor`], round 9) is drawn at the pointer, as the
//!   viewer draws its hand into the video. No pointer while the system arrow shows (no focus, art not loaded, or
//!   `D2R_CLIENT_HAND_CURSOR=0`) or the pointer is outside the window.
//! - The running recording ends and its file is finished when the window closes (`Drop`).
//!
//! `D2R_CLIENT_RECORD=0` turns it off (the key passes to the game keys; the HUD hint goes).
use d2r_ui::bindings::{Bindings, Input, COMMANDS};

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_RECORD";
/// A scripted record key press (the unattended hand's `rec` segment), taken by
/// the next presented frame as the record key's toggle.
pub static SCRIPT_TOGGLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The recordings folder override (module note).
pub const DIR_ENV: &str = "D2R_CLIENT_RECORD_DIR";
/// approval-fixes 1211: `D2R_CLIENT_RECORD_AT_START=1` starts one recording at the first presented frame, as a
/// record key press would (test runs that record their own approval video; the window close finishes the file,
/// `D2R_CLIENT_EXIT_AFTER_WORLD_S` included). A window device change stops it and the new device's first frame
/// starts the next file. AUTHORED host tool.
pub const AT_START_ENV: &str = "D2R_CLIENT_RECORD_AT_START";

/// The viewer's recorder, copied at the repository split (module note).
#[cfg(feature = "map-record")]
#[path = "record.rs"]
pub mod rec;

/// What the viewer's recorder asks of its window (`crate::win32`, re-exported at the crate root): this frame's hand
/// cursor frame and rect (module note).
#[cfg(feature = "map-record")]
pub mod win32 {
    pub struct Window(pub(crate) Option<CaptureCursor>);
    impl Window {
        pub(crate) fn capture_cursor(&self) -> Option<CaptureCursor> {
            self.0
        }
    }
    #[allow(dead_code)]
    #[derive(Clone, Copy)]
    pub(crate) struct CaptureCursor {
        pub sheet: &'static d2r_ui::assets::Sheet,
        pub frame: u32,
        pub rect: [i32; 4],
    }
}

/// The swap image usage the capture needs (COPY_SRC with the recorder, nothing without).
#[cfg(feature = "map-record")]
pub const SURFACE_USAGE: wgpu::TextureUsages = rec::SURFACE_USAGE;
#[cfg(not(feature = "map-record"))]
pub const SURFACE_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::empty();

/// Whether this build has the recorder and the switch allows it.
pub fn available() -> bool {
    cfg!(feature = "map-record") && super::switch_on(ENV)
}

/// The row of the record command in the shared bindings table.
pub fn record_command() -> usize {
    COMMANDS.iter().position(|c| c.id == "record").expect("the bindings table has the record command")
}

/// Whether `vk` is bound to the record command.
pub fn is_record_key(b: &Bindings, vk: u16) -> bool {
    let ci = record_command();
    (0..2).any(|slot| b.get(ci, slot) == Some(Input::Key(vk)))
}

/// The HUD key row's part (`{K} REC`, the bound key's name), None without the recorder or with
/// `D2R_HUD_REC_KEY=0` (the viewer's hint switch).
pub fn hud_hint(b: &Bindings, strings: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let hint = std::env::var("D2R_HUD_REC_KEY").map_or(true, |v| v.trim() != "0");
    (available() && hint).then(|| format!("{{{}}} REC", b.hud_label(record_command(), 0, strings)))
}

/// How long a client notice stays (the viewer's `NOTICE_S`).
const NOTICE: std::time::Duration = std::time::Duration::from_secs(6);

/// The window's recorder state.
#[derive(Default)]
pub struct Rec {
    /// a record key press waits for the next frame (the recorder needs the device and the swap image)
    pending: bool,
    /// approval-fixes 1211: the start that [`AT_START_ENV`] asks for was made.
    started_at_start: bool,
    notice: Option<(String, std::time::Instant)>,
    #[cfg(feature = "map-record")]
    live: Option<Live>,
}

#[cfg(feature = "map-record")]
struct Live {
    r: rec::Recorder,
    device: wgpu::Device,
    size: [u32; 2],
    tap: Option<std::sync::mpsc::Receiver<std::sync::Arc<d2r_audio::mix::TapBlock>>>,
    /// the BGRA window image as RGBA, only while a recording of a `Bgra8Unorm` window runs.
    bgra: Option<BgraToRgba>,
}

/// The window image formats the recorder takes (module note).
pub fn recordable(format: wgpu::TextureFormat) -> bool {
    matches!(format, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Bgra8Unorm)
}

/// Round 10 (AUTHORED, host tool): a `Bgra8Unorm` window image as `Rgba8Unorm` for the recorder's copy.
/// - The swap image allows only COPY_SRC (`SURFACE_USAGE`), so it is first copied into an own `Bgra8Unorm` texture
///   (a same-format copy).
/// - One full-screen pass loads each texel and writes it to an own `Rgba8Unorm` texture. A texel load returns the
///   channels in logical order, so the bytes come out exact (unorm 8 to float to unorm 8).
/// - The recorder copies that texture instead of the swap image; the pointer and the NV12 pass are unchanged.
/// - Two window-sized textures: made at the first BGRA capture, dropped when the recording ends.
pub struct BgraToRgba {
    size: [u32; 2],
    bgra: wgpu::Texture,
    rgba: wgpu::Texture,
    view: wgpu::TextureView,
    pipe: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
}

const BGRA_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src, vec2<i32>(at.xy), 0);
}
"#;

impl BgraToRgba {
    pub fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
        let texture = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0].max(1), height: size[1].max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                texture_binding_view_dimension: None,
                view_formats: &[],
            })
        };
        let bgra = texture("clientui record bgra", wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING);
        let rgba = texture("clientui record rgba", wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("clientui record bgra"), source: wgpu::ShaderSource::Wgsl(BGRA_WGSL.into()) });
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("clientui record bgra"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let src = bgra.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("clientui record bgra"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) }],
        });
        let view = rgba.create_view(&Default::default());
        Self { size, bgra, rgba, view, pipe, bind }
    }

    /// Records the copy and the pass for `swap` (a `Bgra8Unorm` image of this size) and returns the RGBA texture.
    pub fn rgba(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, swap: &wgpu::Texture) -> &wgpu::Texture {
        let size = [swap.width(), swap.height()];
        if self.size != size {
            *self = Self::new(device, size);
        }
        enc.copy_texture_to_texture(swap.as_image_copy(), self.bgra.as_image_copy(), wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clientui record bgra"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &self.view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipe);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        &self.rgba
    }
}

impl Rec {
    /// The recorder holds objects of
    /// the window device; a running recording stops (its file is written by the recorder's own stop) and the next
    /// key press makes a recorder on the new device.
    pub fn release_gpu(&mut self) {
        #[cfg(feature = "map-record")]
        if let Some(mut l) = self.live.take() {
            if l.r.recording() {
                l.r.toggle();
                self.note("STOPPED: THE WINDOW DEVICE CHANGED");
                // approval-fixes 1211: an [`AT_START_ENV`] recording starts again (a new file) on the new device's
                // first frame, so a test run's video carries on into the world.
                self.started_at_start = false;
            }
            drop(l);
        }
    }

    /// A pressed key (the window's key arm, before the menus and the game keys). True: the record key, taken.
    pub fn key(&mut self, b: &Bindings, vk: u16, typing: bool) -> bool {
        if typing || !available() || !is_record_key(b, vk) {
            return false;
        }
        self.pending = true;
        true
    }

    /// Whether a recording runs or starts with the next frame.
    pub fn busy(&self) -> bool {
        self.recording() || available() && (self.pending || SCRIPT_TOGGLE.load(std::sync::atomic::Ordering::Relaxed) || self.start_due())
    }
    /// [`AT_START_ENV`] asks for a recording that has not started yet.
    fn start_due(&self) -> bool {
        !self.started_at_start && std::env::var(AT_START_ENV).is_ok_and(|v| v.trim() == "1")
    }
    /// Whether a recording runs.
    pub fn recording(&self) -> bool {
        #[cfg(feature = "map-record")]
        {
            self.live.as_ref().is_some_and(|l| l.r.recording())
        }
        #[cfg(not(feature = "map-record"))]
        {
            false
        }
    }

    fn note(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        println!("d2r-client record: {msg}");
        self.notice = Some((msg, std::time::Instant::now()));
    }

    /// The HUD line: the running recording, or a notice for a few seconds.
    pub fn hud_line(&self) -> Option<String> {
        #[cfg(feature = "map-record")]
        if let Some(line) = self.live.as_ref().and_then(|l| l.r.hud_line()) {
            return Some(line);
        }
        self.notice.as_ref().filter(|(_, at)| at.elapsed() < NOTICE).map(|(m, _)| format!("REC {m}"))
    }

    /// Once per presented frame, after the UI was encoded onto `swap` and before the submit (window HOOK).
    /// `options_open`: the Options window shows (the recorder starts to fill its status board). `pointer`: the hand
    /// cursor's frame and rect in the swap image ([`super::cursor::HandCursor::capture`]).
    #[allow(unused_variables)]
    pub fn frame(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, swap: &wgpu::Texture, options_open: bool, pointer: Option<(&'static d2r_ui::assets::Sheet, u32, [i32; 4])>) {
        let mut toggle = std::mem::take(&mut self.pending) | SCRIPT_TOGGLE.swap(false, std::sync::atomic::Ordering::Relaxed);
        if !available() {
            return;
        }
        if self.start_due() {
            self.started_at_start = true;
            toggle = !self.recording();
        }
        #[cfg(feature = "map-record")]
        {
            let size = [swap.width(), swap.height()];
            if self.live.is_none() && (toggle || options_open) {
                let r = rec::Recorder::new(device, size, &out_dir(), std::time::Instant::now());
                self.live = Some(Live { r, device: device.clone(), size, tap: None, bgra: None });
            }
            let Some(mut l) = self.live.take() else { return };
            if l.size != size {
                if l.r.recording() {
                    l.r.toggle();
                    self.note("STOPPED: THE WINDOW SIZE CHANGED");
                }
                match l.r.prepare_idle_extent(size) {
                    Ok(p) => l.r.install_idle_extent(p),
                    Err(e) => self.note(format!("NEW WINDOW SIZE REFUSED: {e}")),
                }
                l.size = size;
            }
            if toggle {
                let format = swap.format();
                if !l.r.recording() && !recordable(format) {
                    self.note(format!("REFUSED: THE WINDOW IMAGE IS {format:?}, THE RECORDER TAKES RGBA8UNORM, BGRA8UNORM OR RGBA16FLOAT"));
                } else {
                    l.r.toggle();
                }
            }
            audio(&mut l);
            if l.r.recording() {
                let pointer = pointer.map(|(sheet, frame, rect)| win32::CaptureCursor { sheet, frame, rect });
                let Live { r, bgra, .. } = &mut l;
                let image = if swap.format() == wgpu::TextureFormat::Bgra8Unorm { bgra.get_or_insert_with(|| BgraToRgba::new(device, size)).rgba(device, enc, swap) } else { swap };
                r.capture(device, queue, enc, image, &win32::Window(pointer));
            } else {
                l.bgra = None;
            }
            self.live = Some(l);
        }
    }
}

/// The recordings folder (module note): `out_dir()/recordings`.
pub fn out_dir() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os(DIR_ENV).filter(|d| !d.is_empty()) {
        return std::path::PathBuf::from(d);
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::Path::to_path_buf)).unwrap_or_else(|| ".".into())
}

/// The mixer tap while a recording wants sound (module note).
#[cfg(feature = "map-record")]
fn audio(l: &mut Live) {
    let wanted = rec::audio_wanted().is_some();
    match (wanted, l.tap.is_some()) {
        (true, false) => {
            if let Some(mixer) = super::audio::record_mixer() {
                if let Ok(mut m) = mixer.lock() {
                    rec::audio_source(m.rate, 2);
                    l.tap = Some(m.tap(64));
                    println!("d2r-client record: mixer tap open ({} Hz)", m.rate);
                }
            }
        }
        (false, true) => l.tap = None,
        _ => {}
    }
    if let Some(rx) = &l.tap {
        for b in rx.try_iter() {
            if b.channels == 2 {
                rec::push_audio(b.first_frame, &b.samples);
            } else {
                let st: Vec<f32> = b.samples.chunks_exact(usize::from(b.channels.max(1))).flat_map(|f| [f[0], *f.get(1).unwrap_or(&f[0])]).collect();
                rec::push_audio(b.first_frame, &st);
            }
        }
    }
}

#[cfg(feature = "map-record")]
impl Drop for Rec {
    fn drop(&mut self) {
        if let Some(l) = self.live.as_mut() {
            let device = l.device.clone();
            l.r.finish(&device, &out_dir());
        }
    }
}
