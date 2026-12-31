//! LIVE recordings under SMAA T2x keep the mean of both jitter phases.
//!
//! Grass can appear to jump in live recordings, especially while the mouse moves.
//! SMAA T2x alternates projection jitter by frame counter
//! (`(-0.25, +0.25)` / `(+0.25, -0.25)` px). The original resolve averages the current and the previous
//! SMAA 1x frame. It clamps the history where they differ, which the swaying grass does every frame, so
//! there each output frame keeps a jitter-phase term. On the window every rendered frame is shown in
//! turn and the eye averages the phases. A LIVE recording keeps one frame per 1/60 s slot (the first
//! one, see [`live_slot`]), and with an uncapped, irregular frame rate the kept frames take the two
//! phases at random. That turns the phase term into single-frame jumps. Mouse moves make the frame
//! times less regular, so the jumps come more often. With SMAA 1x (no jitter) the same recording
//! has none.
//!
//! The renderer stays unchanged (original jitter, resolve and values). AUTHORED recorder policy: in a
//! LIVE session with SMAA T2x, each video frame is the mean of the two newest presented frames, one per
//! jitter phase. That cancels the phase term the way the eye does on the window. The mean is taken in
//! linear light: an sRGB-encoded 8-bit target is decoded first and encoded again, and an `*Srgb` view
//! does this in hardware. OFFLINE recordings keep every frame (the phase alternates regularly) and stay
//! unchanged. `D2R_RECORD_T2X_MEAN=0` turns it off.
use d2r_render::map_smaa::AaMode;

/// Off switch (`0`); anything else or unset keeps the mean on.
pub const ENV: &str = "D2R_RECORD_T2X_MEAN";

/// The output slot of a LIVE frame `elapsed_s` after the session's first frame. A frame whose slot
/// was already written is skipped (record LIVE rule, shared with the CPU test).
pub fn live_slot(elapsed_s: f64, fps: f64) -> u64 {
    (elapsed_s * fps).floor() as u64
}

/// Whether a session keeps the two-phase mean: LIVE and the frame's AA is SMAA T2x, unless switched off.
pub fn wanted(offline: bool, aa: Option<AaMode>, env: Option<&str>) -> bool {
    !offline && aa == Some(AaMode::SmaaT2x) && env.is_none_or(|v| v.trim() != "0")
}

/// [`wanted`] for the current frame: the live AA value (or `D2R_ANTIALIASING`) and [`ENV`].
pub fn wanted_now(offline: bool) -> bool {
    static OFF: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    wanted(offline, AaMode::from_env().ok(), OFF.get_or_init(|| std::env::var(ENV).ok()).as_deref())
}

fn decode(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
fn encode(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// CPU form of `fs_encoded`: the linear-light mean of two sRGB-encoded 8-bit texels (alpha averaged).
pub fn mean_encoded(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let f = |v: u8| f32::from(v) / 255.;
    let c = |i: usize| q(encode(0.5 * (decode(f(a[i])) + decode(f(b[i])))));
    [c(0), c(1), c(2), q(0.5 * (f(a[3]) + f(b[3])))]
}

const SHADER: &str = r#"
@group(0) @binding(0) var newest: texture_2d<f32>;
@group(0) @binding(1) var previous: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn decode(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn encode(c: vec3<f32>) -> vec3<f32> {
    let k = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(k, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), k * 12.92, k <= vec3<f32>(0.0031308));
}

// An *Srgb target: the loads are already linear and the store encodes.
@fragment fn fs_linear(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(p.xy);
    return 0.5 * (textureLoad(newest, q, 0) + textureLoad(previous, q, 0));
}

// A Unorm target holding sRGB-encoded values (the SDR swap image): decode, average, encode.
@fragment fn fs_encoded(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(p.xy);
    let a = textureLoad(newest, q, 0);
    let b = textureLoad(previous, q, 0);
    return vec4<f32>(encode(0.5 * (decode(a.rgb) + decode(b.rgb))), 0.5 * (a.a + b.a));
}
"#;

struct Gpu {
    format: wgpu::TextureFormat,
    size: wgpu::Extent3d,
    /// The two newest presented frames (ping-pong), `newest` indexes the latest.
    frames: [wgpu::Texture; 2],
    /// `binds[i]`: newest = frames[i], previous = frames[i ^ 1].
    binds: [wgpu::BindGroup; 2],
    out: wgpu::Texture,
    out_view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
}

/// The two-phase mean of a LIVE T2x session (no GPU objects until the first [`Mean::push`]).
#[derive(Default)]
pub struct Mean {
    gpu: Option<Gpu>,
    newest: usize,
    /// Frames pushed since the last [`Mean::reset`] (saturates at 2).
    filled: u8,
}

impl Mean {
    /// A new session, or a frame without the mean: the next frame starts a new pair.
    pub fn reset(&mut self) {
        self.filled = 0;
    }

    /// Every presented frame of the session: `source` (its top-left `size` region) becomes the newest frame.
    pub fn push(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, source: &wgpu::Texture, size: wgpu::Extent3d) {
        let format = source.format();
        if self.gpu.as_ref().is_none_or(|g| g.format != format || g.size != size) {
            self.gpu = Some(Gpu::new(device, format, size));
            self.filled = 0;
        }
        let g = self.gpu.as_ref().unwrap();
        self.newest ^= 1;
        enc.copy_texture_to_texture(source.as_image_copy(), g.frames[self.newest].as_image_copy(), size);
        self.filled = (self.filled + 1).min(2);
    }

    /// The frame to record: the mean of the two newest pushed frames (the newest alone after one push).
    pub fn mean(&mut self, enc: &mut wgpu::CommandEncoder) -> Option<&wgpu::Texture> {
        let g = self.gpu.as_ref()?;
        match self.filled {
            0 => None,
            1 => Some(&g.frames[self.newest]),
            _ => {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("record grassmouse T2x phase mean"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &g.out_view, depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&g.pipeline);
                pass.set_bind_group(0, &g.binds[self.newest], &[]);
                pass.draw(0..3, 0..1);
                drop(pass);
                Some(&g.out)
            }
        }
    }
}

impl Gpu {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: wgpu::Extent3d) -> Self {
        let texture = |label: &str, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label), size, format, usage, mip_level_count: 1, sample_count: 1,
                dimension: wgpu::TextureDimension::D2, texture_binding_view_dimension: None, view_formats: &[],
            })
        };
        let frame_usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING;
        let frames = [texture("record grassmouse frame a", frame_usage), texture("record grassmouse frame b", frame_usage)];
        let out = texture("record grassmouse mean", wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let out_view = out.create_view(&Default::default());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("record grassmouse"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("record grassmouse"), entries: &[tex_entry(0), tex_entry(1)] });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("record grassmouse"), bind_group_layouts: &[Some(&bind_layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("record grassmouse"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if format.has_srgb_suffix() { "fs_linear" } else { "fs_encoded" }),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            multiview_mask: None, cache: None,
        });
        let views = [frames[0].create_view(&Default::default()), frames[1].create_view(&Default::default())];
        let bind = |newest: usize| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("record grassmouse"),
                layout: &bind_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&views[newest]) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[newest ^ 1]) },
                ],
            })
        };
        let binds = [bind(0), bind(1)];
        Self { format, size, frames, binds, out, out_view, pipeline }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grassmouse_mean_only_for_live_t2x_unless_switched_off() {
        assert!(wanted(false, Some(AaMode::SmaaT2x), None));
        assert!(wanted(false, Some(AaMode::SmaaT2x), Some("1")));
        assert!(!wanted(false, Some(AaMode::SmaaT2x), Some(" 0 ")));
        assert!(!wanted(true, Some(AaMode::SmaaT2x), None), "OFFLINE keeps every frame unchanged");
        assert!(!wanted(false, Some(AaMode::Smaa1x), None), "no jitter: nothing to average");
        assert!(!wanted(false, Some(AaMode::Off), None));
        assert!(!wanted(false, None, None));
    }

    #[test]
    fn grassmouse_linear_light_mean_of_srgb_texels() {
        assert_eq!(mean_encoded([0, 0, 0, 255], [255, 255, 255, 255]), [188, 188, 188, 255]);
        for v in [0u8, 1, 10, 54, 128, 200, 254, 255] {
            assert_eq!(mean_encoded([v, v, v, v], [v, v, v, v]), [v, v, v, v], "a still texel stays exact");
        }
        let (a, b) = ([12, 90, 230, 255], [40, 60, 200, 255]);
        assert_eq!(mean_encoded(a, b), mean_encoded(b, a), "the mean does not depend on the phase order");
    }

    /// The invariant behind the bug: the content of a LIVE T2x recording advances with time only, whatever
    /// jitter phase the kept frame has and however irregular the frame times are (mouse moves).
    /// Model: rendered frame n at time t_n shows s(t_n) + J * (-1)^n, s rising slowly (swaying grass that
    /// the resolve does not converge), J the jitter-phase term, larger than one frame's motion.
    #[test]
    fn grassmouse_live_t2x_recording_is_monotonic_under_irregular_frame_times() {
        let fps = 60.;
        let (motion_per_s, phase_term) = (0.3, 0.01);
        let mut lcg = 0x1211_u64;
        let mut rnd = || {
            lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (lcg >> 33) as f64 / (1u64 << 31) as f64
        };
        // Frame times: about 160 fps, with mouse-move stretches of 6-30 ms frames.
        let mut times = vec![0.];
        for n in 1..2400 {
            let moving = (n / 300) % 2 == 1;
            let dt = if moving { 0.006 + 0.024 * rnd() * rnd() } else { 0.0062 + 0.0004 * rnd() };
            times.push(times[n - 1] + dt);
        }
        let shown = |n: usize| motion_per_s * times[n] + if n % 2 == 0 { phase_term } else { -phase_term };
        let (mut single, mut mean) = (vec![], vec![]);
        let mut last_k = None;
        for n in 1..times.len() {
            let k = live_slot(times[n] - times[0], fps);
            if last_k.is_some_and(|l| k <= l) {
                continue;
            }
            last_k = Some(k);
            single.push(shown(n));
            mean.push(0.5 * (shown(n) + shown(n - 1)));
        }
        let back = |v: &[f64]| v.windows(2).filter(|w| w[1] < w[0]).count();
        assert!(back(&single) > 20, "the model reproduces the jumps of one-frame picks ({} back steps)", back(&single));
        assert_eq!(back(&mean), 0, "the two-phase mean only moves forward");
    }
}
