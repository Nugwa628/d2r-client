//! The viewer's text HUD (`d2r_ui::text_hud`, the 5x7 bitmap rows and their wgpu pass) over the
//! client's frame, with the viewer's key (Show / Hide Text Overlay, H by default, the shared bindings table) and the
//! Viewer page row Text Overlay (`viewer.hud`, the viewer's sync rule: a stored value is applied, a store change is
//! applied, a key press is written to the store in memory and saved by Apply).
//!
//! The rows (AUTHORED, the viewer's style): the frame line (frames per second of the median presented interval, its
//! median and 99th percentile, the CPU time of the window's frame up to the submit), the connected world line (act,
//! area, the confirmed or predicted position, whether the world host drew), and the key line.
//!
//! The connected world line shows the game seed as `SEED n`. It takes the seed from the
//! server's Load Act message (`WorldIdentity::seed`) and displays it in decimal.
//! Set `D2R_CLIENT_HUD_SEED=0` to hide the seed.
//!
//! AREA is the level of the confirmed room under the hero (`Snapshot::hero_level`, from the room reveals); the Load
//! Act area is not resent after a waypoint inside the act, so it only fills in until a room is known.
use std::collections::VecDeque;
use std::time::Instant;

use d2r_ui::bindings::{Bindings, Input, COMMANDS};
use d2r_ui::options::store::{self, viewer::ids::HUD};

/// The seed on the connected world line (unset = on).
pub const SEED_ENV: &str = "D2R_CLIENT_HUD_SEED";

/// AREA from the hero's confirmed room level (unset = on).
pub const AREA_HERO_ENV: &str = "D2R_CLIENT_HUD_AREA_HERO";

/// The intervals the percentiles cover (frames).
pub const WINDOW: usize = 240;

#[derive(Default)]
pub struct Timing {
    intervals: VecDeque<f32>,
    cpu: VecDeque<f32>,
    last: Option<Instant>,
    begin: Option<Instant>,
}

fn push(v: &mut VecDeque<f32>, x: f32) {
    if v.len() == WINDOW {
        v.pop_front();
    }
    v.push_back(x);
}

impl Timing {
    /// The window's frame starts (its redraw).
    pub fn begin(&mut self, now: Instant) {
        if let Some(l) = self.last {
            push(&mut self.intervals, (now - l).as_secs_f32() * 1000.);
        }
        self.last = Some(now);
        self.begin = Some(now);
    }
    /// The frame was submitted.
    pub fn end(&mut self, now: Instant) {
        if let Some(b) = self.begin.take() {
            push(&mut self.cpu, (now - b).as_secs_f32() * 1000.);
        }
    }
    /// Percentile `p` (0..1) of `v` in ms (0 without samples).
    pub fn pct(v: &VecDeque<f32>, p: f32) -> f32 {
        if v.is_empty() {
            return 0.;
        }
        let mut s: Vec<f32> = v.iter().copied().collect();
        s.sort_by(f32::total_cmp);
        s[((s.len() - 1) as f32 * p).round() as usize]
    }
    /// Recent FPS from the median of the last 30 presented frame intervals (0 without samples).
    pub fn recent_fps(&self) -> f32 {
        let count = self.intervals.len().min(30);
        if count == 0 {
            return 0.;
        }
        let start = self.intervals.len() - count;
        let mut s: Vec<f32> = self.intervals.iter().skip(start).copied().collect();
        s.sort_by(f32::total_cmp);
        let p50 = s[(s.len() - 1) / 2];
        if p50 > 0. { 1000. / p50 } else { 0. }
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn intervals(&self) -> &VecDeque<f32> {
        &self.intervals
    }
}

/// The facts the rows show (from the window's snapshot).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub size: [u32; 2],
    pub act: Option<u8>,
    pub area: Option<u16>,
    /// The server's game seed; None before the first Load Act or with the switch off
    pub seed: Option<u32>,
    /// subtiles
    pub position: Option<[f32; 2]>,
    pub world_drawn: bool,
    /// the window presents without vertical sync (Video page VSync off, [`super::live`])
    pub no_vsync: bool,
}

impl Facts {
    pub fn of(snapshot: &crate::presentation::Snapshot, size: [u32; 2], world_drawn: bool) -> Self {
        let id = snapshot.world_identity;
        let position = snapshot.movement.as_ref().and_then(|m| m.confirmed)
            .or_else(|| snapshot.world_hero.as_ref().map(|h| [h.position.x as f32, h.position.y as f32]));
        let seed = id.map(|i| i.seed).filter(|_| super::switch_on(SEED_ENV));
        let hero_level = snapshot.hero_level.filter(|_| super::switch_on(AREA_HERO_ENV));
        Facts { size, act: id.map(|i| i.act), area: id.map(|i| area_of(i.area, hero_level)), seed, position, world_drawn, no_vsync: false }
    }
}

/// The AREA value: the hero's confirmed room level when known, else the Load Act area.
pub fn area_of(load_act_area: u16, hero_level: Option<u16>) -> u16 {
    hero_level.unwrap_or(load_act_area)
}

/// The HUD rows (module note); `keys` = the key line with `{X}` key marks.
pub fn lines(t: &Timing, f: &Facts, hud_key: &str) -> Vec<String> {
    let p50 = Timing::pct(&t.intervals, 0.5);
    let fps = if p50 > 0. { 1000. / p50 } else { 0. };
    let world = match (f.act, f.area) {
        (Some(act), Some(area)) => format!("ACT {}  AREA {area}{}", act + 1, f.seed.map_or(String::new(), |s| format!("  SEED {s}"))),
        _ => "NO WORLD YET".into(),
    };
    let pos = f.position.map_or(String::new(), |p| format!("  POS {:.1} {:.1}", p[0], p[1]));
    vec![
        format!(
            "D2R CLIENT  {}X{} {}  {fps:.1} FPS  FRAME {p50:.2} MS  P99 {:.2}  CPU {:.2} MS",
            f.size[0],
            f.size[1],
            if f.no_vsync { "NO VSYNC" } else { "VSYNC" },
            Timing::pct(&t.intervals, 0.99),
            Timing::pct(&t.cpu, 0.5)
        ),
        format!("CONNECTED  {world}{pos}  WORLD {}", if f.world_drawn { "DRAWN" } else { "NOT DRAWN" }),
        format!("{{{hud_key}}} HUD  {{ESC}} MENU"),
    ]
}

/// The index of the HUD command in the shared bindings table.
pub fn hud_command() -> usize {
    COMMANDS.iter().position(|c| c.id == "hud").expect("the bindings table has the hud command")
}

/// Whether `input` is bound to the HUD command.
pub fn is_hud_key(b: &Bindings, input: Input) -> bool {
    let ci = hud_command();
    (0..2).any(|slot| b.get(ci, slot) == Some(input))
}

/// The window's HUD state: visibility (the option and the key) and the wgpu pass, made on first use.
pub struct HudState {
    pub timing: Timing,
    pub visible: bool,
    /// the (stored, live) pair of the last sync (`ui::sync_hud` rule)
    synced: Option<(bool, bool)>,
    frame: u64,
    #[allow(clippy::type_complexity)]
    pass: Option<(wgpu::TextureFormat, d2r_ui::text_hud::Hud)>,
    /// The window device (`presentation::window::Gfx::device_epoch`) `pass` was made on.
    device: u64,
}

impl Default for HudState {
    fn default() -> Self {
        HudState { timing: Timing::default(), visible: true, synced: None, frame: 0, pass: None, device: 0 }
    }
}

/// Fast-path `HudState::sync` (shared read lock when unchanged) and `Automap::frame_with_party`
/// (slice plan-key match + skip hidden-automap party projection/encode; `D2R_SUBMIT_FAST_HUD=0` off).
pub(crate) fn submit_fast_hud_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SUBMIT_FAST_HUD").map_or(true, |v| v.trim() != "0"))
}

impl HudState {
    /// The HUD key was pressed.
    pub fn toggle(&mut self) {
        self.visible = !self.visible;
        println!("d2r-client HUD {} (H key) at frame {}", if self.visible { "shown" } else { "hidden" }, self.frame);
    }

    /// The Viewer page row Text Overlay and the key (module note).
    pub fn sync(&mut self, s: &store::Shared) {
        if submit_fast_hud_on() {
            let need_write = {
                let Ok(r) = s.read() else { return };
                let stored = r.get_bool(HUD);
                match self.synced {
                    None if r.source(HUD) == store::Source::Stored => {
                        self.visible = stored;
                        self.synced = Some((stored, self.visible));
                        return;
                    }
                    Some((st, _)) if st != stored => {
                        self.visible = stored;
                        self.synced = Some((stored, self.visible));
                        return;
                    }
                    Some((_, lv)) if lv != self.visible && self.visible != stored => true,
                    _ => {
                        self.synced = Some((stored, self.visible));
                        return;
                    }
                }
            };
            if need_write {
                let Ok(mut w) = s.write() else { return };
                w.set(HUD, self.visible.into());
                self.synced = Some((w.get_bool(HUD), self.visible));
            }
            return;
        }
        let Ok(mut s) = s.write() else { return };
        let stored = s.get_bool(HUD);
        match self.synced {
            None if s.source(HUD) == store::Source::Stored => self.visible = stored,
            Some((st, _)) if st != stored => self.visible = stored,
            Some((_, lv)) if lv != self.visible && self.visible != stored => {
                s.set(HUD, self.visible.into());
            }
            _ => {}
        }
        self.synced = Some((s.get_bool(HUD), self.visible));
    }

    /// The window's device of this frame (`presentation::window::Gfx::device_epoch`). The window moves
    /// onto the world host's device when a world opens and back onto its own on a level change: each is another
    /// wgpu instance, whose objects are looked up by id in that instance's own registry. A pass made on the previous
    /// device could write to a buffer or bind a pipeline with the same id on the new device. Drop the pass and
    /// recreate it on the new device. The window tracks its own epoch because wgpu compares devices only
    /// by their per-instance ids. Those ids can coincide across instances.
    /// The same epoch also identifies the device for the loading movie.
    pub fn on_device(&mut self, epoch: u64) {
        if pass_stale(self.device, epoch) {
            self.pass = None;
        }
        self.device = epoch;
    }

    /// The window device epoch of this frame (`on_device`; 0 before the first), for the window's
    /// other passes (the loading movie, `intro::Movie`).
    pub fn device(&self) -> u64 {
        self.device
    }

    /// The window lets go of its device (the world opens, a level change closes the world, the window
    /// exits): the pass goes first, so no object of a device the window gave up outlives the window's own handles
    /// (the order `reopen_world` keeps for the swap chain and the UI renderer before the host releases its device).
    pub fn release_device_pass(&mut self) {
        self.pass = None;
        self.device = 0;
    }

    /// Records the HUD pass over `target` (after the UI pass) when it is shown.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView,
        format: wgpu::TextureFormat, lines: &[String]) {
        self.frame += 1;
        if !self.visible || !super::switch_on(super::HUD_ENV) {
            return;
        }
        if self.pass.as_ref().is_none_or(|(f, _)| *f != format) {
            self.pass = Some((format, d2r_ui::text_hud::Hud::new(device, format)));
        }
        let (_, hud) = self.pass.as_mut().expect("made above");
        hud.visible = true;
        hud.write(queue, lines);
        hud.encode(encoder, target);
    }
}

/// Whether a pass made on window device `made_on` must be made again for device `now` (module note at
/// [`HudState::on_device`]).
pub fn pass_stale(made_on: u64, now: u64) -> bool {
    made_on != now
}

/// A new window device generation (every `presentation::window::Gfx` takes one; never 0).
pub fn next_device_epoch() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The key line's HUD key text from the bindings (`{H}` by default).
pub fn hud_key_text(b: &Bindings, strings: &dyn Fn(&str) -> Option<String>) -> String {
    b.hud_label(hud_command(), 0, strings)
}

#[cfg(test)]
mod device_epoch_tests {
    use super::*;

    /// A pass is made again only when the window device changed; every window device takes a new, non-zero epoch.
    #[test]
    fn hud_pass_follows_the_window_device() {
        assert!(!pass_stale(3, 3));
        assert!(pass_stale(3, 4));
        assert!(pass_stale(0, 1), "a state that never saw a device makes its pass on the first one");
        let (a, b) = (next_device_epoch(), next_device_epoch());
        assert!(a != 0 && b != 0 && a != b);
        let mut s = HudState::default();
        s.on_device(a);
        assert_eq!(s.device, a);
        s.on_device(b);
        assert_eq!(s.device, b);
        assert!(s.pass.is_none());
        s.release_device_pass();
        assert!(s.pass.is_none() && s.device == 0);
    }

    fn device(backends: wgpu::Backends) -> Option<(wgpu::Device, wgpu::Queue)> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("fix"), ..Default::default() })).ok()
    }

    fn target(device: &wgpu::Device) -> wgpu::TextureView {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("fix target"),
                size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                texture_binding_view_dimension: None,
                view_formats: &[],
            })
            .create_view(&Default::default())
    }

    /// The window's second device (the world host's, another wgpu instance) holds a 32-byte buffer, a 3136-byte one
    /// a depth-only pipeline and a bind group at the ids the HUD's uniform, text buffer, pipeline and bind group took on
    /// the first device.
    fn decoys(device: &wgpu::Device) -> (wgpu::Buffer, wgpu::Buffer, wgpu::RenderPipeline, wgpu::BindGroup) {
        let buffer = |size| device.create_buffer(&wgpu::BufferDescriptor { label: Some("fix decoy"), size, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let (a, b) = (buffer(32), buffer(3136));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fix decoy"),
            source: wgpu::ShaderSource::Wgsl("@vertex fn main() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }".into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fix decoy depth only"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("main"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("fix decoy"), entries: &[] });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("fix decoy"), layout: &layout, entries: &[] });
        (a, b, pipeline, group)
    }

    /// One HUD frame on `device`; the validation errors of the frame.
    fn frame(s: &mut HudState, epoch: Option<u64>, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<String> {
        let view = target(device);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        if let Some(e) = epoch {
            s.on_device(e);
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("fix frame") });
        s.encode(device, queue, &mut encoder, &view, wgpu::TextureFormat::Rgba8Unorm, &["fix HUD row".to_string()]);
        queue.submit([encoder.finish()]);
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()).collect()
    }

    /// The Dx12 test uses two instances for the window and world host. Without the epoch the
    /// HUD made on the first device writes the 15872-byte text into the second device's 3136-byte buffer and binds
    /// its depth-only pipeline in the colour pass; with the epoch the HUD is made again and the frame is clean.
    #[test]
    #[ignore = "needs a Dx12 adapter (GPU run)"]
    fn gpu_hud_after_the_device_move() {
        let (Some((a, qa)), Some((b, qb))) = (device(wgpu::Backends::DX12), device(wgpu::Backends::DX12)) else {
            panic!("no Dx12 adapter");
        };
        let _keep = decoys(&b);
        // Without the epoch, the second device reuses the stale pass.
        let mut stale = HudState::default();
        assert!(frame(&mut stale, None, &a, &qa).is_empty(), "first device clean");
        let errors = frame(&mut stale, None, &b, &qb);
        println!("fix without the epoch: {errors:?}");
        assert!(errors.iter().any(|e| e.contains("15872") && e.contains("3136")), "stale HUD pass write_buffer error: {errors:?}");
        // With the epoch (the fix).
        let (ea, eb) = (next_device_epoch(), next_device_epoch());
        let mut fixed = HudState::default();
        assert!(frame(&mut fixed, Some(ea), &a, &qa).is_empty(), "first device clean");
        let errors = frame(&mut fixed, Some(eb), &b, &qb);
        println!("fix with the epoch: {errors:?}");
        assert!(errors.is_empty(), "{errors:?}");
        println!("fix GPU: OK");
    }
}
