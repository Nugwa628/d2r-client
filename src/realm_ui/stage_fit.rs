//! Present the 3D front-end stage into the acquired swap image.
//!
//! The scene opens at the window's native render extent (within the engine dimension, pixel-budget, and 19:9
//! aspect limits) and live-resizes after a window resize settles. When the frame and swap image sizes match,
//! [`FramePresenter::present`] copies directly without an extra pass or intermediate texture. When they differ
//! (capped >19:9 ultrawide, >8.39M-pixel displays, or a transient resize before settle), the display route
//! presents into an intermediate texture of the frame's size and swap's format, clears the swap image to black,
//! and samples the full frame into the centred aspect-contain viewport ([`contain_rect`]). Keeping the full
//! displayed height matches Hor+ 3D projection (`fov_y`) to the `H / 2160` centred 2D UI hit-boxes with zero
//! crop and zero zoom distortion.

use d2r_render::display_capture::FramePresenter;

const SHADER: &str = r#"
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: V;
    o.pos = vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(xy.x, 1.0 - xy.y);
    return o;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    return textureSample(t, s, v.uv);
}
"#;

/// Centred aspect-contain viewport `[vx, vy, vw, vh]` for a `frame`-sized image inside `swap`.
pub fn contain_rect(frame: [u32; 2], swap: [u32; 2]) -> [f32; 4] {
    let (fw, fh, sw, sh) = (frame[0].max(1) as f32, frame[1].max(1) as f32, swap[0].max(1) as f32, swap[1].max(1) as f32);
    let scale = (sw / fw).min(sh / fh);
    let vw = (fw * scale).min(sw);
    let vh = (fh * scale).min(sh);
    let vx = (sw - vw) * 0.5;
    let vy = (sh - vh) * 0.5;
    [vx, vy, vw, vh]
}

struct Pass {
    image: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    group: wgpu::BindGroup,
}

#[derive(Default)]
pub struct Fit {
    pass: Option<Pass>,
    logged: bool,
}

impl Fit {
    /// Presents `frame` into `swap`: directly when the sizes match, else centred aspect-contain. True when the swap
    /// image holds the stage.
    pub fn present(&mut self, op: &mut FramePresenter, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, frame: &wgpu::Texture, swap: &wgpu::Texture) -> bool {
        if frame.size() == swap.size() {
            self.pass = None;
            return op.present(device, queue, encoder, frame, swap).is_some();
        }
        let format = swap.format();
        if self.pass.as_ref().is_none_or(|p| p.image.size() != frame.size() || p.image.format() != format) {
            self.pass = Some(pass(device, format, frame.size()));
        }
        let p = self.pass.as_mut().expect("made above");
        if op.present(device, queue, encoder, frame, &p.image).is_none() {
            return false;
        }
        let [vx, vy, vw, vh] = contain_rect([frame.width(), frame.height()], [swap.width(), swap.height()]);
        let target = swap.create_view(&Default::default());
        let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("d2r-client realm stage fit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
        rp.set_pipeline(&p.pipeline);
        rp.set_bind_group(0, &p.group, &[]);
        rp.draw(0..3, 0..1);
        drop(rp);
        if !self.logged {
            eprintln!("d2r-client realm: the stage frame {:?} fits the window {:?} (aspect contain, centred)", [frame.width(), frame.height()], [swap.width(), swap.height()]);
            self.logged = true;
        }
        true
    }
}

fn pass(device: &wgpu::Device, format: wgpu::TextureFormat, size: wgpu::Extent3d) -> Pass {
    let image = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("d2r-client realm stage fit"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        texture_binding_view_dimension: None,
        view_formats: &[],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("d2r-client realm stage fit"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("d2r-client realm stage fit"),
        layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("d2r-client realm stage fit"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let source = image.create_view(&Default::default());
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("d2r-client realm stage fit"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&source) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
        ],
    });
    Pass { image, pipeline, group }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_rect_preserves_aspect_and_centres() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;

        for native in [[2560, 1600], [2560, 1369], [1366, 768], [1280, 960], [1920, 1080]] {
            assert_eq!(contain_rect(native, native), [0.0, 0.0, native[0] as f32, native[1] as f32], "{native:?}");
        }

        assert_eq!(contain_rect([3040, 1440], [3440, 1440]), [200.0, 0.0, 3040.0, 1440.0]);
        assert_eq!(contain_rect([3040, 1440], [5120, 1440]), [1040.0, 0.0, 3040.0, 1440.0]);

        let [vx, vy, vw, vh] = contain_rect([3861, 2172], [5120, 2880]);
        let expected_w = 3861.0 * (2880.0 / 2172.0);
        assert!(near(vy, 0.0) && near(vh, 2880.0) && near(vw, expected_w) && near(vx, (5120.0 - expected_w) * 0.5));
        assert!(vx >= 0.0 && vx + vw <= 5120.0);

        let [vx, vy, vw, vh] = contain_rect([1600, 900], [1920, 1200]);
        assert!(near(vx, 0.0) && near(vy, 60.0) && near(vw, 1920.0) && near(vh, 1080.0));
    }

    #[test]
    fn select_hero_class_hor_plus_aligns_3d_and_2d_across_aspects() {
        let fov_y = 47.0_f32.to_radians();
        let f = 1.0 / (0.5 * fov_y).tan();
        let project = |cam: [f32; 3], frame: [u32; 2], swap: [u32; 2]| -> [f32; 2] {
            let aspect = frame[0] as f32 / frame[1] as f32;
            let depth = -cam[2];
            let x_ndc = (f / aspect) * (cam[0] / depth);
            let y_ndc = f * (cam[1] / depth);
            let [vx, vy, vw, vh] = contain_rect(frame, swap);
            [vx + (x_ndc * 0.5 + 0.5) * vw, vy + (0.5 - y_ndc * 0.5) * vh]
        };

        let heroes = [
            [-4.2, 0.90, -11.5],
            [-2.8, 0.85, -10.8],
            [-1.4, 0.90, -10.2],
            [0.0, 0.95, -10.0],
            [1.4, 0.90, -10.2],
            [2.8, 0.85, -10.8],
            [4.2, 0.90, -11.5],
        ];
        let cases = [
            ([2560, 1600], [2560, 1600]),
            ([1920, 1200], [1920, 1200]),
            ([1920, 1080], [1920, 1080]),
            ([2560, 1369], [2560, 1369]),
            ([1280, 960], [1280, 960]),
            ([3040, 1440], [3440, 1440]),
            ([3040, 1440], [5120, 1440]),
            ([3861, 2172], [5120, 2880]),
            ([3663, 2289], [3840, 2400]),
        ];

        for hero in heroes {
            let ref_px = project(hero, [3840, 2160], [3840, 2160]);
            let dx_layout = ref_px[0] - 1920.0;
            let y_layout = ref_px[1];
            for (frame, swap) in cases {
                let got = project(hero, frame, swap);
                let ui_scale = swap[1] as f32 / 2160.0;
                let ui_x = swap[0] as f32 * 0.5 + dx_layout * ui_scale;
                let ui_y = y_layout * ui_scale;
                assert!(
                    (got[0] - ui_x).abs() < 0.5 && (got[1] - ui_y).abs() < 0.5,
                    "hero {hero:?} frame {frame:?} swap {swap:?}: 3d={got:?} ui=[{ui_x}, {ui_y}]"
                );
            }
        }
    }

    /// DX12 check using one image with marker rows, changing the destination extent on the same presenter.
    #[test]
    #[ignore = "needs a Dx12 adapter (GPU run)"]
    fn the_contain_pass_on_the_gpu() {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("stage fit test"), ..Default::default() })).expect("device");
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let texture = |w: u32, h: u32, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("stage fit test"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                texture_binding_view_dimension: None,
                view_formats: &[],
            })
        };
        let frame = texture(160, 90, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING);
        let mut pixels = vec![0u8; 160 * 90 * 4];
        for y in 0..90 {
            for x in 0..160 {
                let c: [u8; 4] = if y < 5 { [0, 255, 0, 255] } else if x < 80 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
                pixels[(y * 160 + x) * 4..][..4].copy_from_slice(&c);
            }
        }
        queue.write_texture(frame.as_image_copy(), &pixels, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(160 * 4), rows_per_image: None }, frame.size());
        let mut fit = Fit::default();
        let mut op = FramePresenter::default();
        for (w, h) in [(160, 90), (192, 90), (160, 120), (240, 135), (160, 90)] {
            let swap = texture(w, h, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST);
            let mut encoder = device.create_command_encoder(&Default::default());
            assert!(fit.present(&mut op, &device, &queue, &mut encoder, &frame, &swap), "presented {w}x{h}");
            let pitch = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: u64::from(pitch * h), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            encoder.copy_texture_to_buffer(swap.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: None } }, swap.size());
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            read.slice(..).map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            device.poll(wgpu::PollType::wait_indefinitely()).expect("readback poll");
            rx.recv().expect("map callback").expect("map success");
            let data = read.slice(..).get_mapped_range().expect("mapped");
            let at = |x: u32, y: u32| <[u8; 4]>::try_from(&data[(y * pitch + x * 4) as usize..][..4]).unwrap();
            let [vx, vy, vw, vh] = contain_rect([160, 90], [w, h]);
            let (ix, iy, iw, ih) = (vx.round() as u32, vy.round() as u32, vw.round() as u32, vh.round() as u32);
            if ix > 1 {
                assert_eq!(at(0, h / 2), [0, 0, 0, 255], "left pillarbox at {w}x{h}");
                assert_eq!(at(w - 1, h / 2), [0, 0, 0, 255], "right pillarbox at {w}x{h}");
            }
            if iy > 1 {
                assert_eq!(at(w / 2, 0), [0, 0, 0, 255], "top letterbox at {w}x{h}");
                assert_eq!(at(w / 2, h - 1), [0, 0, 0, 255], "bottom letterbox at {w}x{h}");
            }
            assert_eq!(at(ix + iw / 16, iy + 1), [0, 255, 0, 255], "top marker at {w}x{h}");
            assert_eq!(at(ix + iw * 15 / 16, iy + ih / 2), [0, 0, 255, 255], "right half at {w}x{h}");
            assert_eq!(at(ix + iw / 16, iy + ih - 2), [255, 0, 0, 255], "bottom-left at {w}x{h}");
        }
        let errors: Vec<String> = pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
