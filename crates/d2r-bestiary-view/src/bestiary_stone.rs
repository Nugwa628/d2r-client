//! Live Bestiary floor from an interior Chaos Sanctuary terrain patch.
use d2r_assets::{gamefiles, gr2::Reader, model, texture};
use d2r_map::captured_inputs::terrain_cb4;
use d2r_render::{map_actor::ActorSet, map_environment as environment, map_shadows as shadow, map_terrain as terrain, terrain_cache_compute as composite};
use d2r_render::standard_rock_component::AuthoredFrame;
use std::{collections::BTreeMap, path::Path, sync::mpsc, time::Instant};
use wgpu::util::DeviceExt;

const BIOME: &str = "data/hd/env/biome/act4_diab.json";
const PRESET: &str = "data/hd/env/preset/act4/diab/winge1/terrain_lod0.model";
const DS1: &str = "data/global/tiles/act4/diab/winge1.ds1";
const LAYER: &str = "act4_diab_terrainLayers_0";
const PATCH_MIN: [f32; 2] = [10., 100.];
const HD_PER_TILE: f32 = 10.;
const PATCH_TILES: u32 = 4;
const PATCH: f32 = PATCH_TILES as f32 * HD_PER_TILE;
const REPEATS: u32 = 6;
const SIDE: f32 = PATCH * REPEATS as f32;
const TILE_PIXELS: u32 = 128;
const RAW_STRIDE: usize = 1536;
const CB7_STRIDE: usize = 512;
const HEIGHT_SHEAR: f32 = 1.224_744_9;
// Original heart-room coordinates. Its source paving has a closed level apron
// at these four edges. The opening spans exactly three Stone material periods.
const HEART_LOW: f32 = 60.;
const HEART_HIGH: f32 = 180.;
const HEART_CENTER: f32 = (HEART_LOW + HEART_HIGH) * 0.5;

fn read(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    gamefiles::read_under(&root.join(".local/extracted"), path).map_err(|e| format!("{path}: {e}"))
}

#[derive(Clone, Copy)]
struct Vertex {
    p: [f32; 3],
    n: [f32; 3],
}

struct Mesh {
    raw: Vec<f32>,
    indices: Vec<u32>,
    floor_height: f32,
}

fn clip_edge(poly: Vec<Vertex>, axis: usize, edge: f32, sign: f32) -> Vec<Vertex> {
    let Some(mut a) = poly.last().copied() else { return poly };
    let mut out = Vec::with_capacity(poly.len() + 1);
    for b in poly {
        let da = sign * (a.p[axis] - edge);
        let db = sign * (b.p[axis] - edge);
        if (da >= 0.) != (db >= 0.) {
            let t = da / (da - db);
            let lerp = |a: [f32; 3], b: [f32; 3]| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
            let mut p = lerp(a.p, b.p);
            p[axis] = edge;
            out.push(Vertex { p, n: lerp(a.n, b.n) });
        }
        if db >= 0. { out.push(b); }
        a = b;
    }
    out
}

fn triangle_area([a, b, c]: [Vertex; 3]) -> f32 {
    ((b.p[0] - a.p[0]) * (c.p[2] - a.p[2]) - (b.p[2] - a.p[2]) * (c.p[0] - a.p[0])).abs() * 0.5
}

fn source_faces(bytes: &[u8]) -> Result<Vec<[Vertex; 3]>, String> {
    let model = model::read_model(&mut Reader::new(bytes).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut faces = Vec::new();
    for mesh in model.meshes.iter().filter(|mesh| mesh.render_layer & 1 != 0) {
        for group in mesh.groups.iter().filter(|group| group.texture_maps.contains_key("BiomeTexture")) {
            let range = group.first_index as usize..(group.first_index + group.index_count) as usize;
            for face in mesh.indices[range].chunks_exact(3) {
                faces.push(std::array::from_fn(|i| {
                    let v = &mesh.vertices[face[i] as usize];
                    Vertex { p: v.position, n: v.normal }
                }));
            }
        }
    }
    Ok(faces)
}

fn cut_faces(faces: &[[Vertex; 3]], min: [f32; 2], max: [f32; 2]) -> Vec<[Vertex; 3]> {
    let mut clipped = Vec::new();
    for face in faces {
        let mut poly = face.to_vec();
        for (dim, axis) in [0, 2].into_iter().enumerate() {
            poly = clip_edge(poly, axis, min[dim], 1.);
            poly = clip_edge(poly, axis, max[dim], -1.);
        }
        for pair in poly.get(1..).unwrap_or_default().windows(2) {
            let tri = [poly[0], pair[0], pair[1]];
            if triangle_area(tri) > 0. { clipped.push(tri); }
        }
    }
    clipped
}

fn mesh(bytes: &[u8], ds1: &[u8]) -> Result<Mesh, String> {
    let source_side = |offset| ds1.get(offset..offset + 4).map(|v| u32::from_le_bytes(v.try_into().unwrap()));
    if source_side(4) != Some(24) || source_side(8) != Some(24) {
        return Err("Chaos wing DS1 span differs from 24 by 24 tiles".into());
    }
    let patch = cut_faces(&source_faces(bytes)?, PATCH_MIN, PATCH_MIN.map(|p| p + PATCH));
    let floor_height = patch.first().ok_or("source patch is empty")?[0].p[1];
    let area = patch.iter().copied().map(triangle_area).sum::<f32>();
    if (area - PATCH * PATCH).abs() > 0.01
        || patch.iter().flatten().any(|v| v.p[1] != floor_height || v.n != [0., 1., 0.])
    {
        return Err(format!("Chaos floor patch changed (area {area:.3}, source y {floor_height:.5})"));
    }
    let mut raw = Vec::new();
    let mut indices = Vec::new();
    for z in 0..REPEATS {
        for x in 0..REPEATS {
            let low = [x as f32 * PATCH - SIDE / 2., z as f32 * PATCH - SIDE / 2.];
            for v in patch.iter().flatten() {
                indices.push((raw.len() / 7) as u32);
                raw.extend([v.p[0] - PATCH_MIN[0] + low[0], 0., v.p[2] - PATCH_MIN[1] + low[1], 0., v.n[0], v.n[1], v.n[2]]);
            }
        }
    }
    Ok(Mesh { raw, indices, floor_height })
}

fn heart_apron(bytes: &[u8]) -> Result<(f32, Vec<[Vertex; 3]>), String> {
    let faces = cut_faces(&source_faces(bytes)?, [HEART_LOW; 2], [HEART_HIGH; 2]);
    let y = faces.first().ok_or("heart source pavement is empty")?[0].p[1];
    if faces.iter().flatten().any(|v| v.p[1] != y || v.n != [0., 1., 0.]) {
        return Err("heart source pavement is no longer a horizontal plane".into());
    }

    for (axis, across) in [(0, 2), (2, 0)] {
        for boundary in [HEART_LOW, HEART_HIGH] {
            let mut edges = Vec::new();
            for tri in &faces {
                for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                    if a.p[axis] == boundary && b.p[axis] == boundary {
                        edges.push([a.p[across].min(b.p[across]), a.p[across].max(b.p[across])]);
                    }
                }
            }
            edges.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
            let mut end = HEART_LOW;
            for [low, high] in edges {
                if low - end > 0.0001 {
                    return Err(format!("source heart pavement has a gap at axis {axis}, edge {boundary}, span {end}..{low}"));
                }
                end = end.max(high);
            }
            if HEART_HIGH - end > 0.0001 {
                return Err(format!("source heart pavement does not reach the corner at axis {axis}, edge {boundary}"));
            }
        }
    }
    Ok((y, faces))
}

pub(crate) fn compact_walkable(bytes: &[u8]) -> Result<Vec<[[f32; 3]; 3]>, String> {
    let (y, heart) = heart_apron(bytes)?;
    let mut output: Vec<_> = heart.into_iter().map(|face| face.map(|v| v.p)).collect();
    // The four finite strips correspond to the nearest 240 HD Stone instance.
    // Local lava remains a hole, so it can never supply an actor support height.
    for (min, max) in surround_strips() {
        let a = [min[0] + HEART_CENTER, y, min[1] + HEART_CENTER];
        let b = [max[0] + HEART_CENTER, y, min[1] + HEART_CENTER];
        let c = [max[0] + HEART_CENTER, y, max[1] + HEART_CENTER];
        let d = [min[0] + HEART_CENTER, y, max[1] + HEART_CENTER];
        output.extend([[a, b, c], [a, c, d]]);
    }
    Ok(output)
}

fn surround_strips() -> [([f32; 2], [f32; 2]); 4] {
    let outer = SIDE * 0.5;
    let inner = HEART_HIGH - HEART_CENTER;
    [
        ([-outer, -outer], [-inner, outer]),
        ([inner, -outer], [outer, outer]),
        ([-inner, -outer], [inner, -inner]),
        ([-inner, inner], [inner, outer]),
    ]
}

fn compact_square(stone: &Mesh, pavement: &[u8]) -> Result<Mesh, String> {
    let (y, heart) = heart_apron(pavement)?;
    let faces: Vec<[Vertex; 3]> = stone.raw.chunks_exact(21).map(|words| std::array::from_fn(|i| {
        let v = &words[i * 7..];
        Vertex { p: [v[0], v[1], v[2]], n: [v[4], v[5], v[6]] }
    })).collect();
    let surrounding = surround_strips().into_iter()
        .flat_map(|(min, max)| cut_faces(&faces, min, max));
    let heart = heart.into_iter().map(|face| face.map(|mut v| {
        v.p = [v.p[0] - HEART_CENTER, 0., v.p[2] - HEART_CENTER];
        v
    }));
    let mut raw = Vec::new();
    let mut indices = Vec::new();
    for v in surrounding.chain(heart).flatten() {
        indices.push((raw.len() / 7) as u32);
        raw.extend([v.p[0], v.p[1], v.p[2], 0., v.n[0], v.n[1], v.n[2]]);
    }
    Ok(Mesh { raw, indices, floor_height: y })
}

struct Material {
    cb4: [u8; 672],
    maps: Vec<(String, texture::Texture)>,
}

impl Material {
    fn load(root: &Path) -> Result<Self, String> {
        let bytes = read(root, BIOME)?;
        let mut biome: serde_json::Value = serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).map_err(|e| e.to_string())?;
        let tier = d2r_map::model_detail::biome_tier();
        let original = biome["terrainDataUltra"]["terrainLayers"].as_array()
            .and_then(|rows| rows.iter().find(|row| row["name"] == LAYER)).ok_or("no Chaos stone source layer")?;
        let maps = ["Albedo", "Normal", "ORM", "Noise"].map(|k| original[k].clone());
        let layers = biome[tier.key()]["terrainLayers"].as_array_mut().ok_or("no Chaos terrain layers for selected tier")?;
        let layer = layers.iter().find(|row|
            ["Albedo", "Normal", "ORM", "Noise"].into_iter().zip(&maps).all(|(k,v)| &row[k] == v)
        ).cloned().ok_or("selected Chaos block lacks the source stone layer")?;
        let scale = layer["NoiseScale"].as_f64().ok_or("Chaos stone has no NoiseScale")?;
        if (scale * 0.5 * f64::from(PATCH_TILES) - 1.).abs() > f64::EPSILON {
            return Err("Chaos stone material cycle differs from the source patch".into());
        }
        let maps = ["Albedo", "Normal", "ORM", "Noise"].iter().map(|name| {
            let path = layer[name].as_str().ok_or_else(|| format!("missing stone {name}"))?;
            texture::read_texture(&read(root, path)?).map(|t| (path.to_string(), t)).map_err(|e| format!("{path}: {e}"))
        }).collect::<Result<_, _>>()?;
        layers.clear();
        layers.push(layer);
        let biome = serde_json::to_vec(&biome).map_err(|e| e.to_string())?;
        let cb4 = terrain_cb4(&biome, tier).map_err(|e| e.to_string())?;
        Ok(Self { cb4, maps })
    }

    /// Exactly one material cycle of the original terrain cache kernel. No path or stamp
    /// is selected, so the unused array slots take the same stand-in as the map compute path.
    fn compile(self, root: &Path, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<[wgpu::TextureView; 2], String> {
        let program = composite::prepare(root, &device.limits())?;
        let source = program.wgsl().map_err(|e| e.to_string())?;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = d2r_render::shader_checks::module(device, wgpu::ShaderModuleDescriptor {
            label: Some("stone original terrain material compute"), source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let layouts = composite::layout_entries(composite::RING_FORMAT).each_ref().map(|entries| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("stone material compute layout"), entries })
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("stone material compute"), bind_group_layouts: &[Some(&layouts[0]), Some(&layouts[1]), Some(&layouts[2])], immediate_size: 0 });
        let entry_point = program.entry_point().map_err(|e| e.to_string())?;
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("stone original terrain material compute"), layout: Some(&layout), module: &module,
            entry_point: Some(entry_point), compilation_options: Default::default(), cache: None,
        });
        let texture_array = |tex: &wgpu::Texture| tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        // Keep the full mip chain for all four stone layers, just as for map terrain arrays.
        // This gives every quality tier the same baked patch. Drop the inputs after baking.
        let images = d2r_render::map_actor::upload_textures_at(device, queue, &self.maps, texture::TextureQuality::VeryHigh).map_err(|e| e.to_string())?;
        let inputs: Vec<_> = images.iter().map(|(_, view)| texture_array(view.texture())).collect();
        let dummy = texture_array(&device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stone unused path, stamp and decal input"), size: extent(1), dimension: wgpu::TextureDimension::D2,
            mip_level_count: 1, sample_count: 1, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, texture_binding_view_dimension: None, view_formats: &[],
        }));
        let samplers = composite::SAMPLERS.map(|(_, address)| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: address, address_mode_v: address, address_mode_w: address,
                mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear, lod_max_clamp: f32::MAX,
                ..Default::default()
            })
        });
        let out = ["stone immutable ground albedo", "stone immutable ground normal/ORM"].map(|label| device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label), size: extent(PATCH_TILES * TILE_PIXELS), dimension: wgpu::TextureDimension::D2,
            mip_level_count: 2, sample_count: 1, format: composite::uav_format(composite::RING_FORMAT),
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC, texture_binding_view_dimension: None, view_formats: &[],
        }));
        let out_views = std::array::from_fn::<_, 4, _>(|i| out[i % 2].create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: (i / 2) as u32, mip_level_count: Some(1), ..Default::default()
        }));
        let records = material_records();
        let cb4 = buffer(device, "stone original terrain layer parameters", &self.cb4, wgpu::BufferUsages::UNIFORM);
        let cb7 = buffer(device, "stone 4 by 4 source tile records", &records, wgpu::BufferUsages::UNIFORM);
        let g0 = group(device, &layouts[0], [entry(4, cb4.as_entire_binding()), entry(7, uniform(&cb7, 0, 400))]);
        let mut srvs = Vec::new();
        for (slot, sampler) in composite::SAMPLERS.iter().zip(&samplers) {
            srvs.push(entry(64 + slot.0, wgpu::BindingResource::Sampler(sampler)));
        }
        for slot in composite::SRV_SLOTS {
            let view = inputs.get(slot as usize - 10).unwrap_or(&dummy);
            srvs.push(entry(slot, wgpu::BindingResource::TextureView(view)));
        }
        let g1 = group(device, &layouts[1], srvs);
        let g2 = group(device, &layouts[2], std::array::from_fn::<_, 4, _>(|i| entry(i as u32 + 4, wgpu::BindingResource::TextureView(&out_views[i]))));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stone original material dispatch") });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("stone one stone material period"), timestamp_writes: None });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(1, &g1, &[]);
            pass.set_bind_group(2, &g2, &[]);
            for tile in 0..PATCH_TILES * PATCH_TILES {
                pass.set_bind_group(0, &g0, &[tile * CB7_STRIDE as u32]);
                pass.dispatch_workgroups(16, 16, 1);
            }
        }
        let submission = queue.submit([encoder.finish()]);
        if let Some(e) = terrain::pollster_block(scope.pop()) { return Err(format!("stone material validation: {e}")); }
        submission.ok_or("stone material submission failed")?;
        if let Some(path) = std::env::var_os("D2R_STONE_MATERIAL_PROOF") {
            material_proof(device, queue, &out, Path::new(&path))?;
        }
        Ok(out.map(|t| t.create_view(&Default::default())))
    }
}

fn material_proof(device: &wgpu::Device, queue: &wgpu::Queue, textures: &[wgpu::Texture; 2], path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    let planes = [(0, 0, "t35-mip0"), (1, 0, "t36-mip0"), (0, 1, "t35-mip1"), (1, 1, "t36-mip1")];
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stone material proof") });
    let readbacks = planes.map(|(texture, mip, name)| {
        let size = extent(PATCH_TILES * TILE_PIXELS >> mip);
        let row = size.width * 4;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stone proof readback"), size: u64::from(row * size.height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { mip_level: mip, ..textures[texture].as_image_copy() },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size.height) } }, size,
        );
        (buf, size.width, name)
    });
    let submission = queue.submit([encoder.finish()]).ok_or("stone material proof submission failed")?;
    let mut maps = Vec::new();
    for (buf, _, _) in &readbacks {
        let (tx, rx) = mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
        maps.push(rx);
    }
    let timeout = std::time::Duration::from_secs(10);
    device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(timeout) }).map_err(|e| e.to_string())?;
    for ((buf, size, name), map) in readbacks.into_iter().zip(maps) {
        map.recv_timeout(timeout).map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let data = buf.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        let mut bytes = size.to_le_bytes().repeat(2);
        bytes.extend_from_slice(&data);
        std::fs::write(path.join(format!("{name}.rgba")), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn material_records() -> Vec<u8> {
    let mut records = vec![0; (PATCH_TILES * PATCH_TILES) as usize * CB7_STRIDE];
    for z in 0..PATCH_TILES {
        for x in 0..PATCH_TILES {
            let b = &mut records[(z * PATCH_TILES + x) as usize * CB7_STRIDE..];
            for (i, v) in [x, z, x, z].into_iter().enumerate() {
                b[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
            b[388..392].copy_from_slice(&TILE_PIXELS.to_le_bytes());
        }
    }
    records
}

fn extent(edge: u32) -> wgpu::Extent3d {
    wgpu::Extent3d { width: edge, height: edge, depth_or_array_layers: 1 }
}

fn buffer(device: &wgpu::Device, label: &str, contents: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage })
}

fn uniform(b: &wgpu::Buffer, at: usize, size: u64) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: b, offset: at as u64, size: wgpu::BufferSize::new(size) })
}

fn entry(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}

fn group<'a>(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, entries: impl AsRef<[wgpu::BindGroupEntry<'a>]>) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("stone native terrain bindings"), layout, entries: entries.as_ref() })
}

fn vertex_instances(source: &str) -> Result<String, String> {
    let signature = "fn main(@builtin(vertex_index) terrain_generated_vertex_index: u32) -> VertexOutput {";
    let private = "var<private> terrain_generated_vertex_index_1: u32;";
    let rows = "member: array<vec4<f32>, 4>,";
    if [signature, private, rows].into_iter().any(|s| source.matches(s).count() != 1) {
        return Err("original Terrain vertex wrapper changed".into());
    }
    let mut output = source.replace(rows, "member: array<vec4<f32>, 5>,").replace(private, &format!("{private}\nvar<private> stone_instance_origin: vec2<f32>;"));
    for (axis, channel) in [(0, 'x'), (2, 'y')] {
        let field = format!("terrain_original_cb0_.member[3u][{axis}u]");
        if !output.contains(&field) { return Err("original Terrain world translation changed".into()); }
        output = output.replace(&field, &format!("({field} + stone_instance_origin.{channel})"));
    }
    Ok(output.replace(signature, &format!(
        "fn main(@builtin(vertex_index) terrain_generated_vertex_index: u32, @builtin(instance_index) stone_instance: u32) -> VertexOutput {{\n    let columns = u32(terrain_original_cb0_.member[4u].x);\n    stone_instance_origin = vec2<f32>(f32(stone_instance % columns), f32(stone_instance / columns)) * {SIDE:.1};"
    )))
}

fn material_period(source: &str) -> Result<String, String> {
    // t35/t36 use the same derivative-based repeat lookup. The installed stage contains the
    // 40 HD cycle of that ring. Specialize the physical ring extent in the caller's projection.
    let scale = "vec2<f32>(0.0055555557f, 0.0055555557f)";
    if source.matches(scale).count() != 1 { return Err("original Terrain ring projection changed".into()); }
    Ok(source.replace(scale, &format!("vec2<f32>({:.9})", PATCH.recip())))
}

pub struct GpuFloor {
    reflection: Option<crate::bestiary_view::light::PointGrid>,
    pipeline: terrain::TerrainPipeline,
    shadow: Option<(shadow::TerrainShadowPipeline, shadow::ShadowTargets)>,
    decal_stage: Option<crate::bestiary_view::cinematic::ground_decals::Stage>,
    material: [wgpu::TextureView; 2],
    samplers: [wgpu::Sampler; 2],
    bank: terrain::BankRing,
    world_group: wgpu::BindGroup,
    geometry: FloorGeometry,
    donor_group: Option<(String, wgpu::BindGroup)>,
    motion: MovementTables,
    phase: [f32; 2],
}

struct FloorGeometry {
    source_group: wgpu::BindGroup,
    vertices: u32,
    bytes: usize,
}

impl FloorGeometry {
    fn new(device: &wgpu::Device, pipeline: &terrain::TerrainPipeline, mesh: Mesh) -> Result<Self, String> {
        let vertex_bytes: Vec<_> = mesh.raw.iter().flat_map(|v| v.to_le_bytes()).collect();
        let index_bytes: Vec<_> = mesh.indices.iter().flat_map(|v| v.to_le_bytes()).collect();
        let vertices = mesh.indices.len() as u32;
        let domain = terrain::domain_basis(vertices).map_err(|e| e.to_string())?;
        let draw = d2r_shader::terrain::DrawParameters {
            vertex_word_base: 0, index_word_base: 0, first_index: 0, generated_first_vertex: 0, domain_word_base: 0,
            source_base_vertex: 0, vertex_count: (mesh.raw.len() / 7) as u32, generated_vertex_count: vertices,
        };
        let vb = buffer(device, "stone immutable floor vertices", &vertex_bytes, wgpu::BufferUsages::STORAGE);
        let ib = buffer(device, "stone immutable floor indices", &index_bytes, wgpu::BufferUsages::STORAGE);
        let db = buffer(device, "stone immutable terrain domain", &domain, wgpu::BufferUsages::STORAGE);
        let params = buffer(device, "stone immutable terrain draw", &draw.uniform_bytes(), wgpu::BufferUsages::UNIFORM);
        let source_group = group(device, &pipeline.pipeline.get_bind_group_layout(2), [
            entry(0, vb.as_entire_binding()), entry(1, ib.as_entire_binding()),
            entry(2, db.as_entire_binding()), entry(3, params.as_entire_binding()),
        ]);
        let bytes = vertex_bytes.len() + index_bytes.len() + domain.len();
        Ok(Self { source_group, vertices, bytes })
    }
}

impl GpuFloor {
    fn new(root: &Path, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, String> {
        let mesh = mesh(&read(root, PRESET)?, &read(root, DS1)?)?;
        Self::with_mesh(root, device, queue, mesh, None)
    }

    fn with_mesh(root: &Path, device: &wgpu::Device, queue: &wgpu::Queue, mesh: Mesh, light_buffers: Option<[wgpu::Buffer; 3]>) -> Result<Self, String> {
        let start = Instant::now();
        let material = Material::load(root)?.compile(root, device, queue)?;
        let source = terrain::TerrainPrograms::prepare(root).map_err(|e| e.to_string())?;
        let source = terrain::TerrainPrograms {
            vertex_wgsl: vertex_instances(&source.vertex_wgsl)?,
            pixel_wgsl: material_period(&source.pixel_wgsl)?,
            receipt: source.receipt.clone(),
        };
        let mut pipeline = terrain::TerrainPipeline::new(device, &source).map_err(|e| e.to_string())?;
        let standalone = light_buffers.is_none();
        let (reflection, shadow) = if let Some(lights) = light_buffers {
            pipeline.lights = lights;
            (None, None)
        } else {
            let targets = shadow::ShadowTargets::new(device, shadow::depth_policy().compare);
            let mut program = shadow::TerrainShadowProgram::prepare(root).map_err(|e| e.to_string())?;
            program.pixel_wgsl = material_period(&program.pixel_wgsl)?;
            let shader = shadow::TerrainShadowPipeline::new(device, &source, &program, &targets).map_err(|e| e.to_string())?;
            let point = crate::bestiary_view::light::PointGrid::new(device);
            (Some(point), Some((shader, targets)))
        };
        let bank = terrain::BankRing::new(device, 3, if standalone { 1 } else { 5 }).map_err(|e| e.to_string())?;
        let world_group = group(device, &pipeline.pipeline.get_bind_group_layout(0), [entry(0, uniform(&bank.buffer, 0, RAW_STRIDE as u64)), entry(3, uniform(&bank.buffer, 3 * RAW_STRIDE, RAW_STRIDE as u64))]);
        let table = environment::original_sampler_table(root).map_err(|e| e.to_string())?;
        let samplers = [device.create_sampler(&environment::wgpu_sampler(&table[0]).map_err(|e| e.to_string())?), device.create_sampler(&environment::wgpu_sampler(&table[1]).map_err(|e| e.to_string())?)];
        let source_y = mesh.floor_height;
        let phase = PATCH_MIN.map(|p| (p - HEIGHT_SHEAR * source_y).rem_euclid(PATCH));
        let geometry = FloorGeometry::new(device, &pipeline, mesh)?;
        let motion = if standalone { MovementTables::load(root) } else { MovementTables::default() };
        let decal_stage = standalone.then(|| crate::bestiary_view::cinematic::ground_decals::Stage::new(root));
        if standalone {
            println!("906 bestiary stone ready after {:.1} ms: shared squares=1 side={SIDE} source_y={source_y:.6} triangles={} mesh_bytes={} material_textures=2 material_bytes={} immutable_uploads=1",
                start.elapsed().as_secs_f64() * 1000., geometry.vertices / 3, geometry.bytes, 2 * 4 * (512 * 512 + 256 * 256));
        }
        Ok(Self { reflection, pipeline, shadow, decal_stage, material, samplers, bank, world_group, geometry, donor_group: None, motion, phase })
    }

    pub fn decal_stage(&self) -> Option<&crate::bestiary_view::cinematic::ground_decals::Stage> {
        self.decal_stage.as_ref()
    }

    pub fn shadow_depth(&self) -> &wgpu::TextureView {
        &self.shadow.as_ref().expect("standalone Stone shadow").1.slice_views[0]
    }

    fn bind_donor(&mut self, device: &wgpu::Device, key: &str, donor: &terrain::TerrainWindow) -> Result<(), String> {
        if self.donor_group.as_ref().is_some_and(|(old, _)| old == key) { return Ok(()); }
        let lit = donor.lit_images().map_err(|e| e.to_string())?;
        let mut entries: Vec<_> = [0, 1, 2, 3, 6, 10].into_iter().map(|root| entry(root, uniform(&self.bank.buffer, (14 + root as usize) * RAW_STRIDE, RAW_STRIDE as u64))).collect();
        let lights = self.reflection.as_ref().map_or(&self.pipeline.lights, |grid| &grid.buffers);
        for (binding, light) in [36, 37, 40].into_iter().zip(lights) {
            entries.push(entry(binding, light.as_entire_binding()));
        }
        for (binding, texture) in [(66, &lit[0].1), (67, &self.material[0]), (68, &self.material[1]), (69, &lit[1].1)] {
            entries.push(entry(binding, wgpu::BindingResource::TextureView(texture)));
        }
        for (binding, sampler) in [128, 129].into_iter().zip(&self.samplers) {
            entries.push(entry(binding, wgpu::BindingResource::Sampler(sampler)));
        }
        self.donor_group = Some((key.to_owned(), group(device, &self.pipeline.pipeline.get_bind_group_layout(1), entries)));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, env: &environment::MapEnvironment, donor: (&str, &terrain::TerrainWindow), frame: &AuthoredFrame, feet: [f32; 3], travel: [f64; 2], ordinal: u64, light: Option<&shadow::FrameLight>, brightness_pct: i32, reflections_pct: i32,
        ambient: &[d2r_render::map_lights::WorldPointLight],
        events: &[crate::bestiary_view::cinematic::ground_decals::Event<'_>]) -> Result<(u32, u32), String> {
        self.bind_donor(device, donor.0, donor.1)?;
        let mut bank = env.bank(donor.1.original_bank(), frame).map_err(|e| e.to_string())?;
        if let Some(light) = light { light.receiver.patch_terrain_bank(&mut bank).map_err(|e| e.to_string())?; }
        let (brightness, specular) = stone_light_strengths(brightness_pct, reflections_pct);
        let reflection = if specular == 0. {
            None
        } else {
            let key = env.key_world().map_err(|error| error.to_string())?;
            stone_reflection_point(key, frame, feet).map(|(at, mut point)| {
                point.power *= specular;
                (at, point)
            })
        };
        set_stone_lights(&mut bank, brightness);
        let grid = self.reflection.as_mut().ok_or("standalone Stone reflection grid")?;
        grid.set_point(reflection)?;
        let light_grid = grid.pack_with_cast_points(queue, &frame.view, ambient)?;
        if let Some(decal) = self.decal_stage.as_mut() {
            let shadow_targets = self.shadow.as_ref().filter(|_| light.is_some()).map(|(_, t)| t);
            if let Err(e) = decal.stage_with_shadow_and_rewrite(
                events,
                &frame.view,
                device,
                queue,
                &self.pipeline,
                shadow_targets,
                &mut bank,
                || Ok(light_grid),
                |wgsl| material_period(&wgsl),
            ) {
                if decal.error.is_none() {
                    eprintln!("906 Bestiary Stone terrain decals withheld: {e}");
                    decal.error = Some(e);
                }
            }
        }
        if ordinal % 8 == 0 && std::env::var("D2R_BESTIARY_NATIVE_DRAG_TRACE").as_deref() == Ok("1") {
            println!("906 bestiary Stone reflection frame={ordinal} floor={feet:?} brightness={brightness_pct} reflections={reflections_pct} point={reflection:?}");
        }
        let centre = floor_centre(feet, travel);
        let grid = instance_grid(frame, feet[1], centre)?;
        self.bank.begin_frame(ordinal);
        let draw = self.stage_grid(&mut bank, centre, feet[1], grid)?;
        self.bank.flush(queue);
        Ok(draw)
    }

    fn stage_grid(&mut self, bank: &mut [u8], centre: [f32; 2], y: f32, grid: Grid) -> Result<(u32, u32), String> {
        let first = [centre[0] + grid.min[0] as f32 * SIDE, y, centre[1] + grid.min[1] as f32 * SIDE];
        let write = |b: &mut [u8], at, values: &[f32]| {
            for (i, v) in values.iter().enumerate() { b[at + i * 4..at + i * 4 + 4].copy_from_slice(&v.to_le_bytes()); }
        };
        write(bank, 3 * 16, &first);
        write(bank, 4 * 16, &[grid.count[0] as f32]);
        let origin: [f32; 2] = std::array::from_fn(|i| centre[i] - SIDE / 2. - HEIGHT_SHEAR * y - self.phase[i]);
        write(bank, 24 * RAW_STRIDE + 3 * 16 + 8, &origin);
        let offset = self.bank.stage(bank).map_err(|e| e.to_string())?;
        Ok((offset, grid.count[0] * grid.count[1]))
    }

    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>, draw: (u32, u32), shadowed: bool) {
        let _ = self.record_with_ground_counts(pass, draw, shadowed);
    }

    pub fn record_with_ground_counts(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        draw: (u32, u32),
        shadowed: bool,
    ) -> crate::bestiary_view::cinematic::ground_decals::GroundDraws {
        let mut draws = crate::bestiary_view::cinematic::ground_decals::GroundDraws {
            terrain: 1,
            with_decals: 0,
            unshadowed_receiver: false,
        };
        if let Some(decal) = self.decal_stage.as_ref().and_then(|s| s.pipeline_for(shadowed)) {
            pass.set_pipeline(&decal.pipeline);
            pass.set_bind_group(3, &decal.decal_group, &[]);
            draws.with_decals = 1;
        } else if let Some((shader, _)) = self.shadow.as_ref().filter(|_| shadowed) {
            pass.set_pipeline(&shader.pipeline);
            pass.set_bind_group(3, &shader.shadow_group, &[]);
        } else {
            pass.set_pipeline(&self.pipeline.pipeline);
        }
        self.record_geometry(pass, draw, &self.geometry);
        draws
    }

    fn record_geometry(&self, pass: &mut wgpu::RenderPass<'_>, (offset, instances): (u32, u32), geometry: &FloorGeometry) {
        pass.set_bind_group(0, &self.world_group, &[offset; 2]);
        pass.set_bind_group(1, &self.donor_group.as_ref().expect("staged stone donor").1, &[offset; 6]);
        pass.set_bind_group(2, &geometry.source_group, &[]);
        pass.draw(0..geometry.vertices, 0..instances);
    }
}

/// The one heart tile and its four surrounding blocks share all material and
/// lighting bindings. Their separate geometry preserves the original lava holes.
pub(crate) struct CompactSurround {
    floor: GpuFloor,
    heart: FloorGeometry,
    centre: [f32; 2],
    floor_y: f32,
    draws: Option<[(u32, u32); 5]>,
}

impl CompactSurround {
    pub fn new(root: &Path, device: &wgpu::Device, queue: &wgpu::Queue, pavement: &[u8], offset: [f32; 3],
        lights: [wgpu::Buffer; 3]) -> Result<Self, String> {
        let start = Instant::now();
        let base = mesh(&read(root, PRESET)?, &read(root, DS1)?)?;
        let heart = compact_square(&base, pavement)?;
        let floor_y = heart.floor_height + offset[1];
        let centre = [HEART_CENTER + offset[0], HEART_CENTER + offset[2]];
        let floor = GpuFloor::with_mesh(root, device, queue, base, Some(lights))?;
        let heart = FloorGeometry::new(device, &floor.pipeline, heart)?;
        println!("906 bestiary compact Chaos floor ready after {:.1} ms: join=[{HEART_LOW},{HEART_HIGH}] source_y={floor_y:.6} ring_triangles={} heart_triangles={} mesh_bytes={} material_textures=2 material_bytes={}",
            start.elapsed().as_secs_f64() * 1000., floor.geometry.vertices / 3,
            heart.vertices / 3, floor.geometry.bytes + heart.bytes, 2 * 4 * (512 * 512 + 256 * 256));
        Ok(Self { floor, heart, centre, floor_y, draws: None })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, env: &environment::MapEnvironment,
        donor: (&str, &terrain::TerrainWindow), frame: &AuthoredFrame, ordinal: u64, brightness_pct: i32,
        reflections_pct: i32) -> Result<(), String> {
        self.draws = None;
        self.floor.bind_donor(device, donor.0, donor.1)?;
        let mut bank = env.bank(donor.1.original_bank(), frame).map_err(|e| e.to_string())?;
        let brightness = brightness_pct as f32 / 100.;
        let reflections = reflections_pct as f32 / 100.;
        let start = environment::CB1_PS + 32;
        for (i, gain) in [brightness, brightness * reflections].into_iter().enumerate() {
            let value = &mut bank[start + 4 * i..start + 4 * i + 4];
            let scaled = f32::from_le_bytes(value.try_into().unwrap()) * gain;
            value.copy_from_slice(&scaled.to_le_bytes());
        }
        let grid = instance_grid(frame, self.floor_y, self.centre)?;
        self.floor.bank.begin_frame(ordinal);
        let mut draws = [(0, 0); 5];
        for (draw, block) in draws.iter_mut().zip(grid.with_centre_split()) {
            *draw = self.floor.stage_grid(&mut bank, self.centre, self.floor_y, block)?;
        }
        self.floor.bank.flush(queue);
        self.draws = Some(draws);
        Ok(())
    }

    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.floor.pipeline.pipeline);
        self.record_draws(pass);
    }

    pub fn record_depth(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.floor.pipeline.depth_only);
        self.record_draws(pass);
    }

    fn record_draws(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(draws) = self.draws else { return };
        let [heart, ring @ ..] = draws;
        self.floor.record_geometry(pass, heart, &self.heart);
        for draw in ring { self.floor.record_geometry(pass, draw, &self.floor.geometry); }
    }
}

fn floor_centre(feet: [f32; 3], travel: [f64; 2]) -> [f32; 2] {
    std::array::from_fn(|i| {
        let side = f64::from(SIDE);
        let phase = (travel[i] + side / 2.).rem_euclid(side) - side / 2.;
        feet[2 * i] - phase as f32
    })
}

#[derive(Clone, Copy)]
pub(super) struct FloorSpecularMaterial {
    max_half_tilt_deg: f32,
    roughness: f32,
}

// The periodic Chaos-wing Stone patch has dielectric normals, a median
// tangent-space tilt of 14.66 degrees, and t35.a lower quartile of .608.
// Use the compact central lobe and the smoother stones that show its peaks.
const STONE_SPECULAR: FloorSpecularMaterial = FloorSpecularMaterial {
    max_half_tilt_deg: 7.33,
    roughness: 0.608,
};

#[derive(Clone, Copy)]
pub(super) struct FloorSpecularLight {
    direction: [f32; 4],
    gain: f32,
}

/// The original Terrain PS multiplies the half-vector distribution by
/// Schlick Fresnel, correlated visibility, and N·L. At the lobe's peak
/// N = H, so N·L = N·V = H·V. The GGX distribution and multiple scatter
/// factors cancel in the ratio for a fixed material at that peak.
fn specular_peak_weight(half_view_cos: f32, roughness: f32) -> f32 {
    let nl = half_view_cos.clamp(0., 1.);
    let nv = nl + 0.001;
    let fresnel = 0.04 + 0.96 * (1. - nl).powi(5);
    let visibility = 0.5 / (nv * nl + roughness.powi(2) * (nv + nl - nv * nl));
    fresnel * visibility * nl
}

fn normalized(v: [f32; 3]) -> Option<[f32; 3]> {
    let length = v[0].hypot(v[1]).hypot(v[2]);
    (length.is_finite() && length > 1e-6).then(|| v.map(|n| n / length))
}

fn stone_reflection_point(key: [f32; 3], frame: &AuthoredFrame, feet: [f32; 3]) -> Option<([f32; 3], d2r_render::map_lights::PointLightDefinition)> {
    use d2r_render::map_lights::PointLightDefinition;
    // Sweep the lobe across the stones beside the actor as pitch changes.
    // The finite source also makes the half-vector vary across the slab.
    let rise = (-frame.view[6]).clamp(0., 1.);
    let right = 3.5 - 5.0 * rise;
    let centre = [feet[0] + right * frame.view[0], feet[1], feet[2] + right * frame.view[8]];
    let specular = floor_specular_light(key, frame, centre, Some(STONE_SPECULAR))?;
    let inverse = shadow::inverse(&frame.view)?;
    let [x, y, z, _] = specular.direction;
    let source = d2r_render::map_viewer::transform([-x, -y, z, 0.], &inverse);
    let direction = normalized([source[0], source[1], source[2]])?;
    let at = std::array::from_fn(|i| centre[i] + 28. * direction[i]);
    Some((at, PointLightDefinition {
        color: [1., 1., 1.],
        power: 44_000. * specular.gain,
        radius: 52.,
        attenuation: 2.,
        diffuse_contribution: 0.,
        specular_contribution: 1.,
    }))
}

/// Reflect the floor-to-eye ray about the desired half-vector. Turn the
/// reference azimuth with the camera. Stone also compensates the remaining
/// grazing gain, keeping the original roughness/normal map response per pixel.
pub(super) fn floor_specular_light(
    key: [f32; 3],
    frame: &AuthoredFrame,
    feet: [f32; 3],
    material: Option<FloorSpecularMaterial>,
) -> Option<FloorSpecularLight> {
    let look = d2r_render::map_viewer::look_to_original;
    let neutral = AuthoredFrame {
        view: look([0.; 3], crate::bestiary_stage::stage_forward()), ..frame.clone()
    };
    // At the overhead reference the existing light was packed in the neutral
    // view basis. Unpack it into the reference world before finding the lobe.
    let [x, y, z, _] = environment::view_direction(key, &neutral);
    let pitch = (crate::bestiary_stage::STAGE_PITCH_DEG
        + d2r_ui::bestiary::PREVIEW_TILT_DEG[1]).to_radians();
    let (s, c) = pitch.sin_cos();
    let reference_view = look([0.; 3], [0., -s, c]);
    let inverse = shadow::inverse(&reference_view)?;
    let source = d2r_render::map_viewer::transform([-x, -y, z, 0.], &inverse);
    let light = normalized([source[0], source[1], source[2]])?;
    let reference_ray = [0., s, -c];
    let mut reference_half = normalized(std::array::from_fn(|i| light[i] + reference_ray[i]))?;
    if let Some(material) = material {
        let max_slope = material.max_half_tilt_deg.to_radians().tan();
        let xy = reference_half[0].hypot(reference_half[2]);
        if xy <= f32::EPSILON {
            reference_half = [0., 1., 0.];
        } else if xy > max_slope * reference_half[1] {
            let k = max_slope / xy;
            reference_half = normalized([reference_half[0] * k, 1., reference_half[2] * k])?;
        }
    }

    let yaw = (-frame.view[2]).atan2(frame.view[10]);
    let (sin, cos) = yaw.sin_cos();
    // At the overhead reference, favour the same facets as the supplied Stone
    // capture. As the camera descends, move the highlight toward the viewer
    // across the range of normals actually present in the Stone material.
    // Rotating this slope with yaw lets a turn pick out different stones.
    let orbit_half = if let Some(material) = material {
        let shallow_tilt = (2. * material.max_half_tilt_deg).to_radians();
        let shallow_half = [0., shallow_tilt.cos(), -shallow_tilt.sin()];
        let weight = (1. - (-frame.view[6]).clamp(0., 1.) / s).clamp(0., 1.);
        normalized(std::array::from_fn(|i| reference_half[i] + weight * (shallow_half[i] - reference_half[i])))?
    } else {
        reference_half
    };
    let [x, y, z] = orbit_half;
    let desired = [x * cos - z * sin, y, x * sin + z * cos];
    let eye = shadow::inverse(&frame.view)?;
    let view_ray = normalized(std::array::from_fn(|axis| eye[12 + axis] - feet[axis]))?;
    if view_ray[1] <= 0. { return None; }
    let dot = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    let mirror = |half: [f32; 3]| {
        let cos = dot(half, view_ray);
        std::array::from_fn::<_, 3, _>(|axis| 2. * cos * half[axis] - view_ray[axis])
    };
    let mut half = desired;
    let mut light = mirror(half);
    if light[1] <= 0. {
        // When the exact authored lobe puts its source below the slab, keep the
        // closest attainable half-vector above the physical surface.
        let (mut low, mut high) = (0., 1.);
        half = [0., 1., 0.];
        light = mirror(half);
        for _ in 0..8 {
            let t = (low + high) * 0.5;
            let candidate = normalized([desired[0] * t, 1. + (desired[1] - 1.) * t, desired[2] * t])?;
            let sample = mirror(candidate);
            if sample[1] > view_ray[1] * 0.1 {
                half = candidate;
                light = sample;
                low = t;
            } else {
                high = t;
            }
        }
    }
    let gain = material.map_or(1., |material| {
        let reference = specular_peak_weight(dot(reference_half, reference_ray), material.roughness);
        let current = specular_peak_weight(dot(half, view_ray), material.roughness);
        (reference / current).clamp(0.05, 2.)
    });
    let direction = environment::view_direction(light.map(|component| -component), frame);
    Some(FloorSpecularLight { direction, gain })
}

pub(super) fn preserve_specular_light(bank: &mut [u8], light: FloorSpecularLight) {
    let start = environment::CB1_PS;
    let specular = start + 36;
    let count = u32::from_le_bytes(bank[start..start + 4].try_into().unwrap()) as usize;
    let strength = f32::from_le_bytes(bank[specular..specular + 4].try_into().unwrap());
    let current = bank[start + 48..start + 64].chunks_exact(4).map(|bytes| {
        f32::from_le_bytes(bytes.try_into().unwrap())
    });
    if !(1..3).contains(&count) || strength == 0.
        || ((light.gain - 1.).abs() < 1e-6
            && current.zip(light.direction).all(|(original, reference)| (original - reference).abs() < 1e-6))
    {
        return;
    }
    // Keep the original diffuse direction and shadow selector. The source
    // terrain shader evaluates the same specular term from a second, specular-only slot.
    let row = start + 16 + count * 48;
    bank.copy_within(start + 16..start + 64, row);
    bank[start..start + 4].copy_from_slice(&((count + 1) as u32).to_le_bytes());
    bank[specular..specular + 4].fill(0);
    bank[row + 16..row + 20].fill(0);
    bank[row + 20..row + 24].copy_from_slice(&(strength * light.gain).to_le_bytes());
    for (bytes, value) in bank[row + 32..row + 48].chunks_exact_mut(4).zip(light.direction) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
}

fn stone_light_strengths(brightness_pct: i32, reflections_pct: i32) -> (f32, f32) {
    let brightness = brightness_pct.clamp(0, 200) as f32 / 100.;
    (brightness, brightness * reflections_pct.clamp(0, 200) as f32 / 100.)
}

/// Scale both Stone diffuse keys, keeping the original terrain shadow. All
/// direct specular comes from the separately controlled finite reflection.
fn set_stone_lights(bank: &mut [u8], brightness: f32) {
    let start = environment::CB1_PS;
    let original_count = u32::from_le_bytes(bank[start..start + 4].try_into().unwrap());
    let key_count = u32::from(original_count > 0);
    if key_count > 0 {
        let diffuse = f32::from_le_bytes(bank[start + 32..start + 36].try_into().unwrap());
        bank[start + 32..start + 36].copy_from_slice(&(diffuse * brightness).to_le_bytes());
        bank[start + 36..start + 40].fill(0);
    }
    let row = start + 16 + key_count as usize * 48;
    let camera = [1., 1., 1., 1., brightness, 0., 8., -1., 0., 0., -1., 0.];
    for (bytes, value) in bank[row..row + 48].chunks_exact_mut(4).zip(camera) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
    bank[start..start + 4].copy_from_slice(&(key_count + 1).to_le_bytes());
}

struct Grid { min: [i32; 2], count: [u32; 2] }

impl Grid {
    fn with_centre_split(self) -> [Grid; 5] {
        let [x, z] = self.min;
        let [width, height] = self.count;
        let right = (x + width as i32 - 1) as u32;
        let bottom = (z + height as i32 - 1) as u32;
        [
            Grid { min: [0, 0], count: [1, 1] },
            Grid { min: [x, z], count: [width, (-z) as u32] },
            Grid { min: [x, 1], count: [width, bottom] },
            Grid { min: [x, 0], count: [(-x) as u32, 1] },
            Grid { min: [1, 0], count: [right, 1] },
        ]
    }
}

fn instance_grid(frame: &AuthoredFrame, floor_y: f32, centre: [f32; 2]) -> Result<Grid, String> {
    let eye = shadow::inverse(&frame.view).ok_or("singular stone view")?;
    let p = &frame.projection;
    if [p[0], p[5]].iter().any(|v| !v.is_finite() || *v <= 0.) {
        return Err("singular stone camera".into());
    }
    let project = |x: f32, y: f32| -> Result<[f32; 2], String> {
        let ray_x = (x - p[8]) / p[0];
        let ray_y = (y - p[9]) / p[5];
        // Rotate the perspective ray directly. Subtracting an unprojected
        // near point from a distant eye loses the ray's low-angle component.
        let d: [f32; 3] = std::array::from_fn(|i| {
            frame.view[4 * i] * ray_x + frame.view[4 * i + 1] * ray_y + frame.view[4 * i + 2]
        });
        if d[1] >= 0. || eye[13] <= floor_y { return Err("stone camera sees past the floor horizon".into()); }
        let reach = (floor_y - eye[13]) / d[1];
        Ok([eye[12] + reach * d[0], eye[14] + reach * d[2]])
    };
    let corners = [project(-1., -1.)?, project(1., -1.)?, project(-1., 1.)?, project(1., 1.)?];
    let bound = |axis: usize, fold: fn(f32, f32) -> f32| {
        let p = corners.iter().map(|p| p[axis]).fold(centre[axis], fold);
        ((p - centre[axis] + SIDE / 2.) / SIDE).floor() as i32
    };
    let min = [bound(0, f32::min).min(-1), bound(1, f32::min).min(-1)];
    let max = [bound(0, f32::max).max(1), bound(1, f32::max).max(1)];
    Ok(Grid { min, count: std::array::from_fn(|i| (max[i] - min[i] + 1) as u32) })
}

#[derive(Default)]
pub struct StoneStage {
    pending: Option<mpsc::Receiver<Result<GpuFloor, String>>>,
    pub gpu: Option<GpuFloor>,
    failure: Option<String>,
    pub motion: Motion,
    actor: Option<String>,
    framing: Option<(u64, [f32; 3])>,
}

impl StoneStage {
    pub fn reset_actor(&mut self) {
        self.motion = Motion::default();
        self.actor = None;
        self.framing = None;
    }

    fn select_actor(&mut self, id: &str) {
        if self.actor.as_deref() != Some(id) {
            self.reset_actor();
            self.actor = Some(id.to_owned());
        }
    }

    pub fn poll(&mut self, root: &Path, device: &wgpu::Device, queue: &wgpu::Queue) {
        if self.gpu.is_some() || self.failure.is_some() { return; }
        if self.pending.is_none() {
            let (tx, rx) = mpsc::channel();
            let (root, device, queue) = (root.to_owned(), device.clone(), queue.clone());
            match std::thread::Builder::new().name("Bestiary Chaos stone".into()).spawn(move || { let _ = tx.send(GpuFloor::new(&root, &device, &queue)); }) {
                Ok(_) => self.pending = Some(rx),
                Err(e) => self.failure = Some(e.to_string()),
            }
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(Ok(gpu)) => { self.gpu = Some(gpu); self.pending = None; }
                Ok(Err(e)) => { self.failure = Some(e); self.pending = None; }
                Err(mpsc::TryRecvError::Disconnected) => { self.failure = Some("worker disconnected".into()); self.pending = None; }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(e) = &self.failure { eprintln!("906 bestiary stone unavailable: {e}"); }
    }

    pub fn notice(&self) -> Option<String> {
        if self.gpu.is_some() { return None; }
        Some(if self.failure.is_some() { "Stone floor unavailable. See the viewer log." } else { "Loading the Chaos stone floor..." }.into())
    }

    pub fn movement(&mut self, set: &ActorSet, id: &str, mode: &str, clip: &str, serial: u64, elapsed: f64, pose_time: f32, world: &[f32; 16], skill: Option<SkillDisplacement>) -> [f32; 3] {
        // Distinct Bestiary entries can share an HD actor directory.
        self.select_actor(id);
        if self.gpu.is_none() { return [0.; 3]; }
        if let Some(skill) = skill {
            self.motion.apply_skill(skill);
            return [0.; 3];
        }
        let speed = self.gpu.as_ref().map_or(0., |gpu| gpu.motion.speed(id, mode));
        self.motion.advance(set, mode, clip, serial, elapsed, pose_time, world, speed)
    }

    pub fn head(&mut self, set: &ActorSet, clip: &str, serial: u64, world: &[f32; 16], stance: [f32; 3], reference: &[[f32; 3]]) -> [f32; 3] {
        if let Some((last, head)) = self.framing && last == serial { return head; }
        let bone = set.bone_index("head").or_else(|| set.skeleton().bones.iter().position(|b| {
            let name = b.name.to_ascii_lowercase();
            (name.starts_with("head_") || name.ends_with("_head")) && !name.contains("end")
        }));
        let head = bone.and_then(|i| {
            let pose = set.pose_matrices(clip, 0.).ok()?;
            let bone = pose.world.get(i)?;
            let b = d2r_animation::multiply(bone, world);
            Some([b[12], b[13], b[14]])
        }).unwrap_or_else(|| {
            let top = reference.iter().map(|p| p[1]).fold(stance[1], f32::max);
            [stance[0], stance[1] + 0.8 * (top - stance[1]), stance[2]]
        });
        let local = std::array::from_fn(|i| head[i] - stance[i]);
        self.framing = Some((serial, local));
        local
    }
}

#[derive(Default)]
struct MovementTables {
    monsters: BTreeMap<String, [f32; 2]>,
}

impl MovementTables {
    fn load(root: &Path) -> Self {
        let mut result = Self::default();
        if let Ok(raw) = read(root, "data/global/excel/monstats.txt") {
            let text = String::from_utf8_lossy(&raw);
            let mut lines = text.lines();
            let cols: Vec<_> = lines.next().unwrap_or_default().trim_start_matches('\u{feff}').split('\t').collect();
            let indices = ["Id", "Velocity", "Run"].map(|name| cols.iter().position(|c| c.eq_ignore_ascii_case(name)));
            if let [Some(id), Some(walk), Some(run)] = indices {
                for line in lines {
                    let values: Vec<_> = line.split('\t').collect();
                    let Some(name) = values.get(id).filter(|name| !name.is_empty()) else { continue };
                    let velocity = [walk, run].map(|i| values.get(i).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.).unwrap_or(0.));
                    result.monsters.insert((*name).to_owned(), velocity);
                }
            }
        }
        result
    }

    fn speed(&self, id: &str, mode: &str) -> f32 {
        let i = match mode { "WL" => 0, "RN" => 1, _ => return 0. };
        self.monsters.get(id).map_or(0., |v| v[i]) * d2r_render::map_monsters::HD_PER_S_PER_VELOCITY
    }
}

#[derive(Default)]
pub struct Motion {
    pub travel: [f64; 2],
    serial: Option<u64>,
    elapsed: f64,
    root: Option<RootPath>,
    previous: [f64; 2],
    skill: Option<SkillDisplacement>,
}

/// Cumulative HD travel in the skill controller's world directions, including automatic cycles.
/// Its serial changes when the selection is restarted. Actor and camera consume the same origin.
#[derive(Clone, Copy)]
pub struct SkillDisplacement { pub serial: u64, pub offset: [f64; 2] }

struct RootPath { bone: usize, start: [f32; 2], cycle: [f32; 2], duration: f64 }

impl RootPath {
    fn load(set: &ActorSet, clip: &str) -> Option<Self> {
        let root = set.skeleton().bones.iter().enumerate().filter(|(_, b)| b.parent < 0).map(|(i, _)| i);
        let mut roots = root;
        let bone = roots.next()?;
        if roots.next().is_some() { return None; }
        let duration = set.duration(clip).ok()?;
        if duration <= 0. || !duration.is_finite() { return None; }
        let start = Self::sample(set, clip, 0., bone)?;
        let end = Self::sample(set, clip, duration, bone)?;
        let cycle = [end[0] - start[0], end[1] - start[1]];
        (cycle[0].hypot(cycle[1]) > 0.01).then_some(Self { bone, start, cycle, duration: f64::from(duration) })
    }

    fn sample(set: &ActorSet, clip: &str, time: f32, bone: usize) -> Option<[f32; 2]> {
        let pose = set.pose_matrices(clip, time).ok()?;
        let m = pose.world.get(bone)?;
        Some([m[12], m[14]])
    }
}

impl Motion {
    pub(super) fn path_kind(&self, mode: &str) -> &'static str {
        if self.skill.is_some() { "skill" }
        else if self.root.is_some() { "root" }
        else if matches!(mode, "WL" | "RN") { "gait" }
        else { "idle" }
    }

    fn apply_skill(&mut self, sample: SkillDisplacement) {
        if sample.offset.iter().any(|v| !v.is_finite()) { return; }
        let old = self.skill.filter(|s| s.serial == sample.serial).map_or([0.; 2], |s| s.offset);
        for i in 0..2 { self.travel[i] += sample.offset[i] - old[i]; }
        self.skill = Some(sample);
        self.serial = None;
    }

    pub(super) fn advance(&mut self, set: &ActorSet, mode: &str, clip: &str, serial: u64, elapsed: f64, time: f32, world: &[f32; 16], speed: f32) -> [f32; 3] {
        self.skill = None;
        let moving = matches!(mode, "WL" | "RN");
        let new = self.serial != Some(serial);
        if new {
            self.serial = Some(serial);
            self.root = moving.then(|| RootPath::load(set, clip)).flatten();
            self.elapsed = elapsed;
            self.previous = [0.; 2];
        }
        let to_world = |[x, z]: [f64; 2]| [
            x * f64::from(world[0]) + z * f64::from(world[8]),
            x * f64::from(world[2]) + z * f64::from(world[10]),
        ];
        let mut correction = [0.; 3];
        if let Some(path) = &self.root {
            if let Some(now) = RootPath::sample(set, clip, time, path.bone) {
                let local: [f64; 2] = std::array::from_fn(|i| f64::from(now[i] - path.start[i]));
                let complete = (elapsed / path.duration).floor();
                let total: [f64; 2] = std::array::from_fn(|i| local[i] + complete * f64::from(path.cycle[i]));
                let delta = to_world(std::array::from_fn(|i| total[i] - self.previous[i]));
                if !new { for (p, d) in self.travel.iter_mut().zip(delta) { *p += d; } }
                self.previous = total;
                let correction_xz = to_world(local);
                correction[0] = -correction_xz[0] as f32;
                correction[2] = -correction_xz[1] as f32;
            }
        } else if moving {
            let distance = (elapsed - self.elapsed).max(0.) * f64::from(speed);
            for (p, component) in self.travel.iter_mut().zip(crate::bestiary_view::actor_forward(world).unwrap_or_default()) {
                *p += f64::from(component) * distance;
            }
        }
        self.elapsed = elapsed;
        correction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bestiary_compact_ring_splits_every_visible_instance_once() {
        for grid in [
            Grid { min: [-1, -1], count: [3, 3] },
            Grid { min: [-3, -2], count: [8, 9] },
        ] {
            let mut covered = std::collections::BTreeSet::new();
            let expected = grid.count[0] * grid.count[1];
            let [centre, rest @ ..] = grid.with_centre_split();
            assert_eq!(centre.min, [0, 0]);
            assert_eq!(centre.count, [1, 1]);
            for block in std::iter::once(centre).chain(rest) {
                for z in block.min[1]..block.min[1] + block.count[1] as i32 {
                    for x in block.min[0]..block.min[0] + block.count[0] as i32 {
                        assert!(covered.insert([x, z]), "instance {x},{z} drawn twice");
                    }
                }
            }
            assert_eq!(covered.len(), expected as usize);
        }
    }

    #[test]
    fn bestiary_reflective_floor_uses_a_live_ray_and_keeps_the_light_above_the_stone() {
        let feet = [16., 3., -35.];
        let key = [0.25, -0.92, 0.30];
        let p11 = 1. / 15f32.to_radians().tan();
        let look = crate::bestiary_stage::orbit_camera;
        let mut default_positions = Vec::new();
        for yaw in [0., 1.8, 3.1, 4.8] {
            let mut shallow_lobe = [0.; 3];
            for tilt_deg in [-5., 0., 30., 72.] {
                let pose = crate::bestiary_orbit::OrbitCamera { yaw, half: 8., tilt_deg, focus: [0.2, 4., -0.6] };
                let cam = look(feet, pose, p11);
                let frame = AuthoredFrame { width: 1072, height: 603, seconds: 0., view: cam.view(), projection: [0.; 16] };
                let (position, point) = stone_reflection_point(key, &frame, feet).unwrap();
                assert!(position[1] > feet[1] && point.radius > 28.);
                assert!(point.power > 0. && point.diffuse_contribution == 0. && point.specular_contribution > 0.);
                if tilt_deg == 0. { default_positions.push(position); }
                let specular = floor_specular_light(key, &frame, feet, Some(STONE_SPECULAR)).unwrap();
                let packed = specular.direction;
                let inverse = shadow::inverse(&frame.view).unwrap();
                let world = d2r_render::map_viewer::transform([-packed[0], -packed[1], packed[2], 0.], &inverse);
                assert!(world[1] > 0., "{yaw} {tilt_deg}: {world:?}");
                assert!((world[0].hypot(world[1]).hypot(world[2]) - 1.).abs() < 1e-5);
                let eye_ray = normalized(std::array::from_fn(|i| inverse[12 + i] - feet[i])).unwrap();
                let lobe = normalized(std::array::from_fn(|i| world[i] + eye_ray[i])).unwrap();
                assert!(lobe[1] >= (2. * STONE_SPECULAR.max_half_tilt_deg).to_radians().cos() - 1e-5);
                assert!(specular.gain.is_finite() && specular.gain > 0.);
                if tilt_deg == -5. { shallow_lobe = lobe; }
                if tilt_deg == 72. {
                    let alignment: f32 = lobe.iter().zip(shallow_lobe).map(|(a, b)| a * b).sum();
                    assert!(alignment < 4f32.to_radians().cos(), "pitch must select different Stone normals");
                }
            }
        }
        assert!(default_positions.windows(2).all(|pair| {
            (pair[0][0] - pair[1][0]).hypot(pair[0][2] - pair[1][2]) > 10.
        }));
    }

    #[test]
    fn stone_controls_scale_the_key_and_reflection_independently() {
        let start = environment::CB1_PS;
        let mut donor = vec![0; start + 160];
        donor[start..start + 4].copy_from_slice(&1u32.to_le_bytes());
        donor[start + 32..start + 36].copy_from_slice(&0.6f32.to_le_bytes());
        donor[start + 36..start + 40].copy_from_slice(&0.8f32.to_le_bytes());
        donor[start + 40..start + 44].copy_from_slice(&3.1f32.to_le_bytes());
        donor[start + 44..start + 48].copy_from_slice(&1f32.to_le_bytes());
        for (value, reflect, diffuse, specular) in [(100, 100, 1., 1.), (100, 0, 1., 0.), (50, 200, 0.5, 1.), (0, 200, 0., 0.)] {
            let mut bank = donor.clone();
            assert_eq!(stone_light_strengths(value, reflect), (diffuse, specular));
            set_stone_lights(&mut bank, diffuse);
            assert_eq!(&bank[start..start + 4], &2u32.to_le_bytes());
            assert_eq!(&bank[start + 32..start + 36], &(0.6 * diffuse).to_le_bytes());
            assert_eq!(&bank[start + 36..start + 40], &[0; 4]);
            assert_eq!(&bank[start + 40..start + 44], &3.1f32.to_le_bytes());
            assert_eq!(&bank[start + 44..start + 48], &1f32.to_le_bytes());
            assert_eq!(&bank[start + 80..start + 84], &diffuse.to_le_bytes());
            assert_eq!(&bank[start + 84..start + 88], &[0; 4]);
        }
    }

    #[test]
    fn floor_bank_changes_only_the_preview_specular_term() {
        use d2r_map::environment::SetLight;
        let start = environment::CB1_PS;
        let frame = AuthoredFrame { width: 474, height: 599, seconds: 0., view: d2r_animation::identity(), projection: [0.; 16] };
        let key = SetLight {
            entity: String::new(), color: [1., 0.9, 0.8], diffuse: 1., specular: 0.8,
            power: 13.5, shadow_select: 1., world_direction: [0., -1., 0.],
        };
        let mut bank = vec![19; start + 192];
        bank[start..start + 160].copy_from_slice(&environment::cb1_set_rows(&[key], &frame).unwrap());
        let original = bank.clone();
        preserve_specular_light(&mut bank, FloorSpecularLight { direction: [0., -0.8, -0.6, 0.], gain: 0.25 });
        assert_eq!(&bank[..start], &original[..start]);
        assert_eq!(&bank[start..start + 4], &2u32.to_le_bytes());
        assert_eq!(&bank[start + 4..start + 36], &original[start + 4..start + 36]);
        assert_eq!(&bank[start + 36..start + 40], &0f32.to_le_bytes());
        assert_eq!(&bank[start + 40..start + 64], &original[start + 40..start + 64]);
        assert_eq!(&bank[start + 64..start + 80], &original[start + 16..start + 32]);
        assert_eq!(&bank[start + 80..start + 84], &0f32.to_le_bytes());
        assert_eq!(&bank[start + 84..start + 88], &0.2f32.to_le_bytes());
        assert_eq!(&bank[start + 88..start + 96], &original[start + 40..start + 48]);
        assert_eq!(&bank[start + 112..], &original[start + 112..]);
    }

    #[test]
    fn same_actor_keeps_floor_phase_and_another_entry_starts_at_the_center() {
        let mut stage = StoneStage::default();
        stage.select_actor("diabloclone");
        stage.motion.apply_skill(SkillDisplacement { serial: 4, offset: [-240., 40.] });
        stage.select_actor("diabloclone");
        assert_eq!(stage.motion.travel, [-240., 40.]);
        stage.select_actor("uberdiablo");
        assert_eq!(stage.motion.travel, [0., 0.]);
        stage.motion.apply_skill(SkillDisplacement { serial: 4, offset: [1., 2.] });
        assert_eq!(stage.motion.travel, [1., 2.]);
    }

    fn phase(world: [f32; 2], centre: [f32; 2]) -> [f32; 2] {
        std::array::from_fn(|i| (world[i] - centre[i] + SIDE / 2.).rem_euclid(PATCH))
    }

    #[test]
    fn step_skill_uses_each_source_delta_once_and_preserves_phase_at_stop() {
        let mut motion = Motion::default();
        let sample = |serial, offset| SkillDisplacement { serial, offset };
        motion.apply_skill(sample(1, [35., -35.]));
        motion.apply_skill(sample(1, [35., -35.]));
        assert_eq!(motion.travel, [35., -35.]);
        motion.apply_skill(sample(1, [170., -170.]));
        assert_eq!(motion.travel, [170., -170.]);
        motion.apply_skill(sample(2, [0., 0.]));
        motion.apply_skill(sample(2, [-170., 170.]));
        assert_eq!(motion.travel, [0., 0.]);
    }

    #[test]
    fn periodic_instances_keep_their_phase_across_both_signed_edges() {
        let feet = [10_000., 30., 100.];
        let probe = [10_021., 86.];
        assert_eq!(floor_centre(feet, [0.; 2]), [feet[0], feet[2]]);
        for [x, z] in [[120., 120.], [-120., -120.], [120., -120.], [-360., 360.]] {
            let before = phase(probe, floor_centre(feet, [x - 0.01, z - 0.01]));
            let after = phase(probe, floor_centre(feet, [x + 0.01, z + 0.01]));
            for (a, b) in before.into_iter().zip(after) { assert!(((b - a).rem_euclid(PATCH) - 0.02).abs() < 0.001); }
        }
        assert_eq!(phase(probe, floor_centre(feet, [0.; 2])), phase(probe, floor_centre(feet, [SIDE as f64 * -17., SIDE as f64 * 24.])));
    }

    #[test]
    fn compact_original_dispatch_visits_each_material_tile_once() {
        let data = material_records();
        let words: Vec<_> = data.chunks_exact(CB7_STRIDE).map(|b| {
            let field = |i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
            assert!(b[16..388].iter().all(|&v| v == 0));
            assert_eq!(field(388), 128);
            assert_eq!([field(0), field(4)], [field(8), field(12)]);
            [field(0), field(4)]
        }).collect();
        assert_eq!(words.len(), 16);
        assert_eq!(words.into_iter().collect::<std::collections::BTreeSet<_>>().len(), 16);
    }

    #[test]
    fn stage_camera_keeps_head_centered_and_covers_all_corners() {
        use crate::bestiary_stage::OrbitFit;
        use crate::bestiary_view::local_preview_camera;
        use d2r_ui::bestiary::PREVIEW_TILT_DEG;

        let focus = [755., 7.5, -920.];
        let head = [1., 16., 0.];
        let points = [[-8., 0., -5.], [8., 17., 5.]];
        let [low, high] = PREVIEW_TILT_DEG;
        for yaw in [0., 0.9, 4.7] {
            for width in [1080, 1920, 3840] {
                for tilt in [low, 0., high] {
                    let fit = OrbitFit { envelope: &points, origin: focus, stance: focus, focus: head,
                        strip: 0.4, fill: 0.82, target_h: 1080, floor_only: true };
                    let (view, projection) = local_preview_camera(&fit, width, 1080, yaw, tilt, 0.72).unwrap();
                    let (x, y, _, _) = crate::bestiary_stage::projected_fill(&[head], focus, &view, &projection, 0.4).unwrap();
                    assert!(x.abs() < 0.0001 && y.abs() < 0.0001);
                    let frame = AuthoredFrame { width, height: 1080, seconds: 0., view, projection };
                    let centre = floor_centre(focus, [-119.99, 120.01]);
                    let grid = instance_grid(&frame, focus[1], centre).unwrap();
                    assert!(grid.count.iter().all(|&n| n >= 3));
                    let eye = shadow::inverse(&view).unwrap();
                    for nx in [-1., 1.] {
                        for ny in [-1., 1.] {
                            let x = (nx - projection[8]) / projection[0];
                            let y = (ny - projection[9]) / projection[5];
                            let dir: [f32; 3] = std::array::from_fn(|i| view[4 * i] * x + view[4 * i + 1] * y + view[4 * i + 2]);
                            let t = (focus[1] - eye[13]) / dir[1];
                            assert!(t > 0.);
                            for axis in 0..2 {
                                let p = eye[12 + axis * 2] + dir[axis * 2] * t;
                                let start = centre[axis] + (grid.min[axis] as f32 - 0.5) * SIDE;
                                assert!((start..=start + grid.count[axis] as f32 * SIDE).contains(&p));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn installed_chaos_square_has_flat_edges_and_complete_coverage() {
        let game = d2r_assets::gamefiles::require();
        let get = |p: &str| game.read(p).unwrap_or_else(|e| panic!("{p}: {}", e.0));
        let mesh = mesh(&get(PRESET), &get(DS1)).unwrap();
        assert!((mesh.floor_height - 7.5).abs() < 0.002);
        let vertices: Vec<_> = mesh.raw.chunks_exact(7).collect();
        let half = SIDE / 2.;
        for a in [0, 2] {
            for edge in [-half, half] {
                let mut edge_span = [f32::INFINITY, f32::NEG_INFINITY];
                for v in vertices.iter().filter(|v| v[a] == edge) {
                    assert_eq!([v[1], v[4], v[5], v[6]], [0., 0., 1., 0.]);
                    let fixed = v[2 - a];
                    edge_span[0] = edge_span[0].min(fixed);
                    edge_span[1] = edge_span[1].max(fixed);
                }
                assert_eq!(edge_span, [-half, half]);
            }
        }
        assert_eq!(mesh.indices.len(), vertices.len());
        for x in [-half, half] { for z in [-half, half] { assert!(vertices.iter().any(|v| v[0] == x && v[2] == z)); } }
    }
}
