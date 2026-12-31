use crate::win32::CaptureCursor;

const SHADER: &str = r#"
@group(0) @binding(0) var<uniform> rect: vec4f;
@group(0) @binding(1) var sprite: texture_2d<f32>;
@group(0) @binding(2) var filtering: sampler;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) index: u32) -> Vertex {
    let uv = array(vec2f(0, 0), vec2f(0, 1), vec2f(1, 0),
                   vec2f(1, 0), vec2f(0, 1), vec2f(1, 1))[index];
    return Vertex(vec4f(rect.xy + uv * rect.zw, 0, 1), uv);
}

@fragment
fn fs(vertex: Vertex) -> @location(0) vec4f {
    return textureSample(sprite, filtering, vertex.uv);
}
"#;

#[derive(Default)]
pub(super) struct Capture {
    paint: Option<Paint>,
    scratch: Option<wgpu::Texture>,
}

impl Capture {
    pub(super) fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder, target: &wgpu::Texture, cursor: &CaptureCursor,
    ) {
        paint(&mut self.paint, device, queue, encoder, target, cursor);
    }

    // RGBA recording has no NV12 input texture. Keep the overlay off the live swapchain.
    pub(super) fn copy_with_pointer(&mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder, source: &wgpu::Texture, size: wgpu::Extent3d,
        cursor: &CaptureCursor,
    ) -> &wgpu::Texture {
        if self.scratch.as_ref().is_none_or(|tex| tex.size() != size || tex.format() != source.format()) {
            self.scratch = Some(texture(device, "record RGBA with cursor", size, source.format(),
                wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT));
        }
        let target = self.scratch.as_ref().unwrap();
        encoder.copy_texture_to_texture(source.as_image_copy(), target.as_image_copy(), size);
        paint(&mut self.paint, device, queue, encoder, target, cursor);
        target
    }
}

struct Paint {
    format: wgpu::TextureFormat,
    sprite: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind: wgpu::BindGroup,
    frame: Option<(&'static d2r_ui::assets::Sheet, u32)>,
    pixels: Vec<u8>,
}

impl Paint {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, height: u32) -> Self {
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let sprite = texture(device, "record cursor sprite", size, wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("record cursor"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("record cursor"),
            layout: None,
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            multiview_mask: None, cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("record cursor rectangle"), size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let view = sprite.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default()
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("record cursor"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        Self { format, sprite, pipeline, uniforms, bind, frame: None, pixels: Vec::new() }
    }

    fn upload(&mut self, queue: &wgpu::Queue, cursor: &CaptureCursor) {
        let sheet = cursor.sheet;
        if self.frame.is_some_and(|(last, frame)| std::ptr::eq(last, sheet) && frame == cursor.frame) {
            return;
        }
        let [x, y, w, h] = sheet.frame_rect(cursor.frame);
        self.pixels.clear();
        for row in y..y + h {
            let from = ((row * sheet.strip_w + x) * 4) as usize;
            for pixel in sheet.rgba[from..from + (w * 4) as usize].chunks_exact(4) {
                let alpha = u16::from(pixel[3]);
                self.pixels.extend(pixel[..3].iter().map(|&value| ((u16::from(value) * alpha + 127) / 255) as u8));
                self.pixels.push(pixel[3]);
            }
        }
        queue.write_texture(
            self.sprite.as_image_copy(), &self.pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            self.sprite.size(),
        );
        self.frame = Some((sheet, cursor.frame));
    }
}

fn paint(slot: &mut Option<Paint>, device: &wgpu::Device, queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder, target: &wgpu::Texture, cursor: &CaptureCursor,
) {
    let format = target.format();
    let width = cursor.sheet.frame_w;
    let height = cursor.sheet.h;
    if slot.as_ref().is_none_or(|p| p.format != format || p.sprite.width() != width || p.sprite.height() != height) {
        *slot = Some(Paint::new(device, format, width, height));
    }
    let paint = slot.as_mut().unwrap();
    paint.upload(queue, cursor);
    let [x, y, w, h] = cursor.rect.map(|value| value as f32);
    let dx = 2.0 / target.width() as f32;
    let dy = -2.0 / target.height() as f32;
    let rect = [x * dx - 1.0, y * dy + 1.0, w * dx, h * dy];
    queue.write_buffer(&paint.uniforms, 0, bytemuck::cast_slice(&rect));
    let view = target.create_view(&Default::default());
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("record cursor"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view, depth_slice: None, resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    });
    pass.set_pipeline(&paint.pipeline);
    pass.set_bind_group(0, &paint.bind, &[]);
    pass.draw(0..6, 0..1);
}

fn texture(device: &wgpu::Device, label: &str, size: wgpu::Extent3d, format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label), size, format, usage, mip_level_count: 1, sample_count: 1,
        dimension: wgpu::TextureDimension::D2, texture_binding_view_dimension: None, view_formats: &[],
    })
}
