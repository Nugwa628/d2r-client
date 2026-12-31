//! Character-select Standard receivers and stage-owned shadow maps.
use super::{mask, source, stage_receiver, Lighting, Receiver};
use glam::{Mat4, Vec3};
use d2r_map::renderer_prep::RendererPrepared;
use d2r_render::{
    map_alpha_threshold::AlphaThresholdWindow,
    map_bind_input::CasterBindInput,
    map_foliage_stream::{FoliageShared, FoliageWindow},
    map_lights,
    map_shadows as sh,
    map_standard as standard,
    map_terrain::BankRing,
    precise_stage::PreciseOwner,
    standard_rock_component::AuthoredFrame,
    standard_translate,
};
use std::sync::Arc;

const QUALITY: u32 = 4;
const SPOT_LAYERS: u32 = 4;
// Two identity 3x4 rows sets in VS b2 for the source's rigid spot draws.
const RIGID_SPOT_ROWS: [f32; 24] = [
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.,
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.,
];

pub(super) fn requested(act: u8) -> bool {
    match act {
        2 => std::env::var("D2R_CINEMATIC_ACT2_SHADOWS").as_deref() != Ok("0"),
        3 => std::env::var("D2R_CINEMATIC_ACT3_SHADOWS").as_deref() != Ok("0"),
        _ => false,
    }
}

pub(super) fn prepare_spot_casters(act: u8, root: &std::path::Path, owner: &PreciseOwner)
    -> Result<Option<sh::CasterPipeline>, String> {
    if !requested(act) {
        return Ok(None);
    }
    let backend = match owner.backend() {
        wgpu::Backend::Dx12 => "dx12",
        wgpu::Backend::Vulkan => "vulkan",
        backend => return Err(format!("No cinematic original spot caster for {backend:?}")),
    };
    let programs = sh::CasterPrograms::prepare_spot(root, backend).map_err(|e| e.to_string())?;
    sh::CasterPipeline::new(owner, &programs, sh::depth_policy()).map(Some).map_err(|e| e.to_string())
}

/// The Act II preset uses fixed world-space orthographic volumes independent of the presentation crop.
fn directional_slices() -> [sh::SliceView; 2] {
    let forward = sh::key_slice_forward([0.9998477, 0., -0.0174524], sh::DEFAULT_SHADOW_PITCH);
    [
        ([-136.39992, 146.4214, 92.56835], [31.229824, 49.861946], [249.86203, 150.13817]),
        ([-73.89991, 146.42138, 112.46827], [5.1301346, 8.899731], [208.89983, 191.10037]),
    ].map(|(eye, [width, height], [near, far])| {
        let projection = sh::ortho_off_center_rh(-width, width, -height, height, near, far);
        let clip = sh::mul(&sh::look_to_rh(eye, forward), &projection);
        sh::SliceView {
            clip,
            texture: sh::mul(&clip, &sh::TEXTURE_BIAS),
            inverse_projection: sh::inverse(&projection).expect("finite authored ortho volume"),
            pcss: [sh::SOFT_SHADOW_BLUR / (2. * width), sh::SOFT_SHADOW_BLUR / (2. * height), far],
        }
    })
}

/// +Z is authored cone forward, right is local −X, and the
/// projection uses reverse-infinite depth and the packed UNORM16 cosine.
fn spot_clip(light: &source::Light) -> Result<sh::M4, String> {
    let angle = light.fields["angle"].as_f64().ok_or("Missing source shadow cone angle")? as f32;
    if !(0. .. 180.).contains(&angle) || angle == 0. {
        return Err(format!("Invalid shadow cone on {}", light.entity));
    }
    let angle = angle.to_radians() * 0.5;
    let cosine = (angle.cos() * 65535.).floor() / 65535.;
    let cot = cosine / (1. - cosine * cosine).sqrt();
    let placement = light.placement;
    let basis = Mat4::from_cols(
        -placement.x_axis.truncate().normalize().extend(0.),
        placement.y_axis.truncate().normalize().extend(0.),
        -placement.z_axis.truncate().normalize().extend(0.),
        placement.w_axis.truncate().extend(1.),
    );
    let view = basis.inverse();
    let projection: sh::M4 = [cot, 0., 0., 0., 0., cot, 0., 0., 0., 0., 0., -1., 0., 0., 1., 0.];
    let clip = sh::mul(&view.to_cols_array(), &projection);
    if clip.iter().any(|lane| !lane.is_finite()) {
        return Err(format!("Invalid shadow cone placement on {}", light.entity));
    }
    Ok(clip)
}

const SPOT_ORDER: [&str; 3] = [
    "act2_vignette_character_spot01_01",
    "act2_vignette_character_spot02_02",
    "act2_vignette_character_faux_shadow01_01",
];

const ACT3_SPOTS: [&str; 3] = [
    "act3_vignette_character_spot01_01",
    "act3_vignette_character_spot03_rim_01",
    "act3_vignette_character_spot04_FakeDirect_01",
];

pub(super) fn character_spot_slot(entity: &str) -> Option<usize> {
    SPOT_ORDER.iter().position(|name| *name == entity)
}

pub(super) fn spot_slots(scene: &source::SceneSource) -> Result<[sh::M4; 3], String> {
    let order = match scene.act {
        2 => SPOT_ORDER,
        3 => ACT3_SPOTS,
        act => return Err(format!("Unsupported shadow rig for Act {act}")),
    };
    if scene.spots.iter().filter(|l| l.fields["shadowCaster"] == true).count() != SPOT_ORDER.len() {
        return Err(format!("Unexpected shadow cone count for Act {}", scene.act));
    }
    let clips = order.into_iter().map(|entity| {
        let mut choices = scene.spots.iter().filter(|l| l.entity == entity && l.fields["shadowCaster"] == true && l.fields["lightMask"] == 1);
        let light = choices.next().filter(|_| choices.next().is_none())
            .ok_or_else(|| format!("Shadow cone {entity} provenance"))?;
        spot_clip(light)
    }).collect::<Result<Vec<_>, _>>()?;
    clips.try_into().map_err(|_| "Cinematic shadow cone count".into())
}

struct Directional {
    slices: [sh::SliceView; 2],
    targets: sh::ShadowTargets,
    models: sh::CasterWindow,
}

/// A separate colour window only. Depth, sky, actors and all other consumers
/// keep the original donor. The decal program still declares t39/t40 and CB6
/// with directional quality zero and no shadow slots assigned to spot lights.
pub(super) struct UnshadowedDecals {
    window: standard::StandardWindow,
    lights: [wgpu::Buffer; 3],
    offsets: Vec<u32>,
}

impl UnshadowedDecals {
    pub(super) fn load(
        device: &wgpu::Device, queue: &wgpu::Queue, donor: &standard::StandardWindow,
        samplers: &standard::StandardPipeline, arrays: &d2r_render::decal_arrays::DecalArrays,
        receivers: Vec<bool>,
    ) -> Result<Self, String> {
        let pipeline = stage_decal_pipeline(device, samplers, arrays)?;
        let depth = sh::depth_policy();
        let empty = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cinematic unused shadow layer"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: sh::SHADOW_FORMAT, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let array = empty.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::DepthOnly, ..Default::default()
        });
        let (point_clamp, comparison) = sh::ShadowTargets::samplers(device, depth.compare);
        // wgpu initializes the unused uniform to zero. No caster updates this window.
        let spot_matrices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Cinematic unused spot CB6"), size: 1536,
            usage: wgpu::BufferUsages::UNIFORM, mapped_at_creation: false,
        });
        let bindings = standard::StandardShadows {
            directional: &array, spots: &array, point_clamp: &point_clamp, comparison: &comparison,
            spot_matrices: &spot_matrices, quality: 0,
        };
        let window = standard::StandardWindow::bind_own_decal_receiver(
            device, queue, &pipeline, donor.bind_input().clone(), bindings, receivers,
        ).map_err(|e| e.to_string())?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Cinematic clear unused shadow layer"),
        });
        drop(depth_pass(&mut encoder, &empty.create_view(&Default::default()), depth.clear));
        queue.submit([encoder.finish()]);
        Ok(Self { window, lights: pipeline.lights, offsets: Vec::new() })
    }

    pub(super) fn prepare(&mut self, queue: &wgpu::Queue, frame: &AuthoredFrame, lighting: &Lighting,
        ring: &mut BankRing, grid: Option<&stage_receiver::TiledGrid>) -> d2r_render::Result<()> {
        self.offsets.clear();
        self.window.set_decal_bit(queue, d2r_render::model_decals::bit(true, grid.is_some()));
        let Some(grid) = grid else { return Ok(()) };
        d2r_render::map_terrain::write_light_buffers(queue, &self.lights, &grid.counts, &grid.indices, &grid.data)?;
        let bank = |original: &[u8]| {
            let mut bank = lighting.bank(original, frame, Receiver::Stage)?;
            d2r_render::model_decals::bank(true, true, &mut bank)?;
            Ok(bank)
        };
        self.window.refresh_root0(queue, frame, &bank)?;
        let count = lighting.directional_set(Receiver::Stage).len() as u32;
        self.offsets = self.window.stage_frame_with_directional_set(&bank, ring, 0, count)?;
        Ok(())
    }

    pub(super) fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.window.record(pass, &self.offsets);
    }
}

pub(super) struct SceneShadows {
    act: u8,
    directional: Option<Directional>,
    pipeline: standard::StandardPipeline,
    spot_samplers: Option<(wgpu::Sampler, wgpu::Sampler)>,
    spot_view: wgpu::TextureView,
    window: standard::StandardWindow,
    offsets: Vec<u32>,
    original_spots: [sh::M4; 3],
    spots: [sh::M4; 3],
    pad_displacement: Vec3,
    spot_matrices: wgpu::Buffer,
    spot_view_cb: wgpu::Buffer,
    lights: [wgpu::Buffer; 3],
    spot_depth: [wgpu::TextureView; SPOT_LAYERS as usize],
    spot_models: sh::CasterWindow,
    foliage_view: wgpu::Buffer,
    foliage_gates: [Vec<Option<u8>>; 2],
    /// decal-receiver 1211: the stage window is bound with the Standard decal receiver pair (its `lights` are the
    /// decal-carrying grid buffers). Kept alive beside the window that binds it.
    decal_pipeline: Option<standard::StandardPipeline>,
}

impl SceneShadows {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn load(
        act: u8, device: &wgpu::Device, queue: &wgpu::Queue, source: &RendererPrepared,
        models: &standard::StandardWindow, samplers: &standard::StandardPipeline,
        casters: &sh::CasterPipeline, alpha: Option<&AlphaThresholdWindow>,
        spot_casters: &sh::CasterPipeline, spot_clips: [sh::M4; 3],
        decal_arrays: Option<&d2r_render::decal_arrays::DecalArrays>,
    ) -> Result<Self, String> {
        let err = |e: d2r_render::Error| e.to_string();
        if !device.features().contains(sh::ShadowTargets::required_features()) {
            return Err("Cinematic shadow receivers need the original clamp-to-border sampler".into());
        }
        let depth = sh::depth_policy();
        let targets = (act == 2).then(|| sh::ShadowTargets::new(device, depth.compare));
        let spots = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cinematic spot shadow D16 array"),
            size: wgpu::Extent3d { width: sh::SPOT_RESOLUTION, height: sh::SPOT_RESOLUTION, depth_or_array_layers: SPOT_LAYERS },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: sh::SHADOW_FORMAT, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let spot_view = spots.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::DepthOnly, ..Default::default()
        });
        // The original Standard block retains its full declaration. The
        // selected spot writer populates only the first four matrices.
        let spot_matrices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Cinematic spot receiver CB6"),
            size: 1536, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let program = standard_translate::shadow_receiver_program()?;
        let mut pipeline = standard::StandardPipeline::new(device, &program).map_err(err)?;
        pipeline.use_samplers(samplers.source_samplers());
        let decal_pipeline = decal_arrays.and_then(|arrays| match stage_decal_pipeline(device, samplers, arrays) {
            Ok(p) => Some(p),
            Err(error) => {
                eprintln!("906 cinematic Act {act} stage model decals withheld: {error}");
                None
            }
        });
        // The stage window binds the decal receiver when it was built; the actor bindings keep the shadow receiver.
        let window_pipeline = decal_pipeline.as_ref().unwrap_or(&pipeline);
        let lights = window_pipeline.lights.clone();
        let spot_samplers = targets.is_none().then(|| sh::ShadowTargets::samplers(device, depth.compare));
        let (directional, point_clamp, comparison, quality) = match (&targets, &spot_samplers) {
            (Some(key), _) => (&key.array_view, &key.s3, &key.s6, QUALITY),
            // The original quality-zero directional branches never sample t39.
            (_, Some((point, compare))) => (&spot_view, point, compare, 0),
            _ => unreachable!(),
        };
        let window = standard::StandardWindow::bind_own_shadows(device, queue, window_pipeline, models.bind_input().clone(),
            Some(standard::StandardShadows {
                directional, spots: &spot_view, point_clamp, comparison,
                spot_matrices: &spot_matrices, quality,
            })).map_err(err)?;
        let bounds = sh::caster_bounds(source, models.facts()).map_err(err)?;
        let input = Arc::new(CasterBindInput::from_standard(models.bind_input()));
        let directional = targets.map(|targets| {
            let slices = directional_slices();
            casters.write_view(queue, 0, &slices[0].clip);
            let models = sh::CasterWindow::bind_input(device, queue, casters, input.clone(), models.facts(), &bounds)?;
            Ok::<_, d2r_render::Error>(Directional { slices, targets, models })
        }).transpose().map_err(err)?;
        use wgpu::util::DeviceExt as _;
        let rigid = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Cinematic rigid spot deformation VS CB2"),
            contents: bytemuck::cast_slice(&RIGID_SPOT_ROWS),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        // All three reviewed cones have a source lightMask of 1.
        // Include the additional mask value 4 when selecting shadow casters.
        let spot_models = sh::CasterWindow::bind_masked(device, queue, spot_casters, input, models.facts(), &bounds,
            1 | 4, Some(&rigid)).map_err(err)?;
        for (layer, clip) in spot_clips.iter().enumerate() {
            spot_casters.write_view(queue, layer as u32, clip);
            if act == 3 { casters.write_view(queue, layer as u32, clip); }
        }
        let spot_depth = std::array::from_fn(|layer| {
            spots.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer as u32, array_layer_count: Some(1), ..Default::default()
            })
        });
        let view_blocks = directional.iter().map(|d| &d.slices[0].clip).chain(spot_clips.iter()).flat_map(|clip| {
            let mut block = [0.; 1536 / 4];
            block[21 * 4..25 * 4].copy_from_slice(clip);
            block
        }).collect::<Vec<_>>();
        let foliage_view = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Cinematic foliage caster CB3"),
            contents: bytemuck::cast_slice(&view_blocks),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Cinematic empty shadow slices") });
        // CB10[49].x is zero in the verified receiver. Layer 3 has no spot.
        if let Some(d) = &directional { drop(depth_pass(&mut encoder, &d.targets.slice_views[1], depth.clear)); }
        drop(depth_pass(&mut encoder, &spot_depth[3], depth.clear));
        queue.submit([encoder.finish()]);
        println!("906 cinematic Act {act} ready shadow casters: {} key rigid and {} spot rigid model sections, alpha={}, stage model decals={}",
            directional.as_ref().map_or(0, |d| d.models.draw_count()), spot_models.draw_count(), alpha.is_some(), window.receives_decals());
        Ok(Self {
            act, directional, pipeline, spot_samplers, spot_view, window, offsets: Vec::new(), original_spots: spot_clips, spots: spot_clips,
            pad_displacement: Vec3::ZERO, spot_matrices, spot_view_cb: spot_casters.view_cb.clone(), lights,
            spot_depth, spot_models, foliage_view, foliage_gates: Default::default(), decal_pipeline,
        })
    }

    pub(super) fn actor_bindings(&self) -> Option<(&standard::StandardPipeline, standard::StandardShadows<'_>)> {
        let (point_clamp, comparison) = self.spot_samplers.as_ref()?;
        Some((&self.pipeline, standard::StandardShadows { directional: &self.spot_view,
            spots: &self.spot_view, point_clamp, comparison, spot_matrices: &self.spot_matrices, quality: 0 }))
    }

    pub(super) fn foliage_view(&self) -> &wgpu::Buffer { &self.foliage_view }

    pub(super) fn bind_foliage(&mut self, root: &std::path::Path, window_key: &str, draws: &serde_json::Value,
        window: &FoliageWindow) -> Result<(), String> {
        let gate = sh::CasterGate::load(root).map_err(|e| e.to_string())?;
        let key = d2r_render::map_foliage_shadow::gate_key(window_key);
        gate.add_generated(root, &key, draws).map_err(|e| e.to_string())?;
        let rules = gate.rules(&key).map_err(|e| e.to_string())?;
        let foliage20 = window.gpu.foliage20_flags();
        if rules.len() != foliage20.len() || !window.gpu.has_caster_groups() {
            return Err("Cinematic original foliage caster resources do not cover the loaded window".into());
        }
        self.foliage_gates = [1, 1 | 4].map(|mask| {
            rules.iter().zip(&foliage20).map(|(r, &stride20)| {
                (!stride20 && r.shadow_mask & mask != 0).then(|| {
                    sh::caster_pipeline_index(r.cull, standard::mirror_selector(&r.world)) as u8
                })
            }).collect()
        });
        println!("906 cinematic Act {} foliage casters: key={}, spot={}", self.act,
            self.foliage_gates[0].iter().flatten().count(), self.foliage_gates[1].iter().flatten().count());
        Ok(())
    }

    /// `decals`: the frame's packed ground decal records ([`super::ground_decals::Stage::records`]); a decal receiver
    /// window takes them ahead of its point lights and opens the decal gate (CB2[20].x bit 16) for this frame.
    pub(super) fn prepare(&mut self, queue: &wgpu::Queue, frame: &AuthoredFrame, lighting: &Lighting,
        ambient_points: &[map_lights::WorldPointLight], ring: &mut BankRing, decals: &[[u8; 112]]) -> Result<(), String> {
        let err = |e: d2r_render::Error| e.to_string();
        let displacement = lighting.pad.displacement;
        if self.pad_displacement != displacement {
            self.pad_displacement = displacement;
            self.spots = self.original_spots.map(|clip| translated_spot_clip(clip, displacement));
            for (slot, clip) in self.spots.iter().enumerate() {
                let bytes = bytemuck::cast_slice(clip);
                queue.write_buffer(&self.spot_view_cb, (slot * 1536 + 21 * 16) as u64, bytes);
                queue.write_buffer(&self.foliage_view, ((slot + 1) * 1536 + 21 * 16) as u64, bytes);
            }
        }
        let rows = self.directional.as_ref().map(|d| sh::ReceiverRows::new(&frame.view, &d.slices[0], &d.slices[1], QUALITY, 0., 0.)).transpose().map_err(err)?;
        let inverse_view = (Mat4::from_scale(Vec3::new(1., 1., -1.)) * Mat4::from_cols_array(&frame.view)).inverse().to_cols_array();
        let mut matrices = [[0.; 16]; SPOT_LAYERS as usize];
        for (dst, spot) in matrices.iter_mut().zip(&self.spots) {
            *dst = sh::mul(&inverse_view, &sh::mul(spot, &sh::TEXTURE_BIAS));
        }
        queue.write_buffer(&self.spot_matrices, 0, bytemuck::cast_slice(&matrices));
        let decal_window = self.window.receives_decals();
        let decals_active = decal_window && !decals.is_empty();
        let point_bytes = (self.lights[2].size() as usize).saturating_sub(if decals_active { decals.len() * 112 } else { 0 });
        let mut grid = lighting.grid(&frame.view, Receiver::Stage, None, ambient_points, point_bytes)?;
        activate_spot_records(&mut grid, &lighting.spots, self.act, Receiver::Stage)?;
        if decals_active {
            grid = d2r_render::terrain_decals::prepend(&grid, decals).map_err(err)?;
        }
        queue.write_buffer(&self.lights[0], 0, &grid.count.repeat(map_lights::TILE_COUNT));
        queue.write_buffer(&self.lights[1], 0, &grid.grid.repeat(map_lights::TILE_COUNT));
        queue.write_buffer(&self.lights[2], 0, &grid.data);
        let bank = |original: &[u8]| {
            let mut bank = lighting.bank(original, frame, Receiver::Stage)?;
            if let Some(rows) = &rows {
                rows.patch_terrain_bank(&mut bank)?;
            } else {
                write_spot_offsets(&mut bank);
            }
            d2r_render::model_decals::bank(decal_window, decals_active, &mut bank)?;
            Ok(bank)
        };
        self.window.set_decal_bit(queue, d2r_render::model_decals::bit(decal_window, decals_active));
        self.window.refresh_root0(queue, frame, &bank).map_err(err)?;
        self.offsets = self.window.stage_frame_with_directional_set(&bank, ring, 0, lighting.directional_set(Receiver::Stage).len() as u32).map_err(err)?;
        Ok(())
    }

    pub(super) fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.window.record(pass, &self.offsets);
    }

    pub(super) fn record_depth(&self, encoder: &mut wgpu::CommandEncoder, alpha: Option<&AlphaThresholdWindow>,
        foliage: Option<(&FoliageShared, &FoliageWindow)>) -> Result<(), String> {
        let draw_foliage = |pass: &mut wgpu::RenderPass<'_>, slot, gate: &[Option<u8>]| {
            if let Some((shared, foliage)) = foliage {
                foliage.gpu.record_casters_with_gate(pass, &shared.pipeline, slot, gate)?;
            }
            Ok::<_, String>(())
        };
        let clear = sh::depth_policy().clear;
        if let Some(d) = &self.directional {
            let mut pass = depth_pass(encoder, &d.targets.slice_views[0], clear);
            let key_clip = &d.slices[0].clip;
            d.models.record(&mut pass, 0, key_clip);
            if let Some(alpha) = alpha {
                alpha.record_casters(&mut pass, 0, key_clip);
            }
            draw_foliage(&mut pass, 0, &self.foliage_gates[0])?;
        }
        for (slot, (view, clip)) in self.spot_depth.iter().zip(&self.spots).enumerate() {
            let mut pass = depth_pass(encoder, view, clear);
            self.spot_models.record(&mut pass, slot as u32, clip);
            if self.act == 3 && let Some(alpha) = alpha { alpha.record_casters(&mut pass, slot as u32, clip); }
            draw_foliage(&mut pass, slot + usize::from(self.directional.is_some()), &self.foliage_gates[1])?;
        }
        Ok(())
    }
}

pub(super) fn write_spot_offsets(bank: &mut [u8]) {
    let at = 24 * 1536 + 48 * 16 + 8;
    let size = sh::SPOT_RESOLUTION as f32;
    bank[at..at + 8].copy_from_slice(bytemuck::cast_slice(&[1.5 / size, 0.5 / size]));
}

fn translated_spot_clip(clip: sh::M4, displacement: Vec3) -> sh::M4 {
    if displacement == Vec3::ZERO { return clip; }
    (Mat4::from_cols_array(&clip) * Mat4::from_translation(-displacement)).to_cols_array()
}

/// decal-receiver 1211: the installed Standard decal receiver pair (`ps_models_p`: the shadow receiver with t30..t32
/// live) for the stage window. SOURCE: the frontend stage placements carry lightMask 19 (bit 16 = decal receiver),
/// so the original draws the ground decals on the stage models. Its t4 / t5 / t8 are own buffers sized for the decal
/// records ahead of the point lights; t30..t32 are the terrain receiver's arrays (same uploaded slots).
fn stage_decal_pipeline(device: &wgpu::Device, samplers: &standard::StandardPipeline,
    arrays: &d2r_render::decal_arrays::DecalArrays) -> Result<standard::StandardPipeline, String> {
    if !d2r_render::model_decals::on() {
        return Err("model decals off (D2R_MODEL_DECALS=0 or D2R_DECALS=0)".into());
    }
    let program = standard_translate::decal_receiver_program().map_err(|e| format!("decal receiver program: {e}"))?;
    let mut pipeline = standard::StandardPipeline::new(device, &program).map_err(|e| format!("decal receiver pipeline: {e}"))?;
    pipeline.use_samplers(samplers.source_samplers());
    pipeline.lights = d2r_render::map_decal_receiver::DECAL_GRID_BYTES.map(|size| device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Cinematic stage decal receiver light grid"), size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    }));
    pipeline.decal_arrays = Some(arrays.views.clone());
    Ok(pipeline)
}

pub(super) fn activate_spot_records(grid: &mut map_lights::LightGrid, spots: &[source::Light], act: u8, receiver: Receiver) -> Result<(), String> {
    let count = u32::from_le_bytes(grid.count);
    let point_count = ((count >> 6) & 0x3ff) as usize;
    let mut assigned = 0;
    let order = if act == 3 { &ACT3_SPOTS } else { &SPOT_ORDER };
    let admitted = receiver.light_mask();
    for (index, light) in spots.iter().filter(|light| mask(&light.fields) & admitted != 0).enumerate() {
        let Some(slot) = order.iter().position(|name| *name == light.entity) else { continue };
        let at = point_count * map_lights::POINT_RECORD + index * 64 + 32;
        grid.data.get_mut(at..at + 4).ok_or("Missing cinematic spot light record")?
            .copy_from_slice(&(slot as u32).to_le_bytes());
        assigned += 1;
    }
    if assigned != SPOT_ORDER.len() {
        return Err("Cinematic shadow receivers need all three authored spot records".into());
    }
    Ok(())
}

fn depth_pass<'a>(encoder: &'a mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: f32) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Cinematic source shadow caster depth"),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the installed Act II character light rig"]
    fn cinematic_followup_act2_pad_moves_photometry_and_shadow_clips_together() {
        use super::super::{Experiment, PadLighting, spot_record};

        d2r_assets::gamefiles::require();
        let root = std::path::PathBuf::from(std::env::var_os("D2R_ROOT").unwrap());
        let scene = source::SceneSource::load(&root, 2).unwrap();
        let delta = Vec3::new(-15., -0.52578646, -1.5);
        let original = PadLighting::default();
        let moved = PadLighting::for_actor(Some(2), true, delta, Experiment::Auto);
        let clips = spot_slots(&scene).unwrap();
        assert_eq!(scene.spots.iter().filter(|l| character_spot_slot(&l.entity).is_none()).count(), 6);
        for light in &scene.spots {
            let stock = spot_record(light, Mat4::IDENTITY, original);
            let positioned = spot_record(light, Mat4::IDENTITY, moved);
            let Some(slot) = character_spot_slot(&light.entity) else {
                assert_eq!(stock, positioned, "{}", light.entity);
                continue;
            };
            assert_eq!(stock[12..], positioned[12..], "{}", light.entity);
            let origin = |record: [u8; 64]| Vec3::from_array([0, 4, 8].map(|i| f32::from_le_bytes(record[i..i+4].try_into().unwrap())));
            assert_eq!(origin(positioned), origin(stock) + delta);
            let mut translated = (*light).clone();
            translated.placement.w_axis += delta.extend(0.);
            let expected = spot_clip(&translated).unwrap();
            let actual = translated_spot_clip(clips[slot], delta);
            assert!(expected.iter().zip(actual).all(|(&a, b)| (a - b).abs() < 0.0001), "{}", light.entity);
            assert_eq!(translated_spot_clip(clips[slot], Vec3::ZERO), clips[slot]);
            println!("Act II source cone {} {:?} -> {:?}", light.entity, origin(stock), origin(positioned));
        }
    }

    #[test]
    #[ignore = "uses installed Act II scene and the local extracted receiver rows"]
    fn cinematic_act2_shadow_geometry_matches_captured_light_spaces() {
        let _ = d2r_assets::gamefiles::require();
        let root = std::path::PathBuf::from(std::env::var_os("D2R_ROOT").unwrap());
        let scene = source::SceneSource::load(&root, 2).unwrap();
        let (original_view, projection) = scene.viewpoint.camera((1920, 1080));
        let (host_view, _) = super::super::host_camera(&original_view, &projection);
        let slices = directional_slices();
        let bank = sh::ReceiverRows::new(&host_view, &slices[0], &slices[1], QUALITY, 0., 0.).unwrap();
        let path = std::env::var_os("D2R_ACT2_CAPTURE_ROWS").unwrap();
        let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let compare = |root: &str, row: usize, actual: &[f32], tolerance: f32| {
            for (i, actual) in actual.iter().enumerate() {
                let expected = reference[root][row.to_string()][i].as_f64().unwrap() as f32;
                assert!((actual - expected).abs() <= tolerance, "{root}[{row}][{i}] {actual} vs {expected}");
            }
        };
        for (row, values) in bank.rows {
            if row != 49 {
                compare("b10", row, &values, 0.0003);
            }
        }
        let inverse_camera = sh::inverse(&original_view).unwrap();
        let spots = spot_slots(&scene).unwrap();
        for (slot, clip) in spots.iter().enumerate() {
            let matrix = sh::mul(&inverse_camera, &sh::mul(&clip, &sh::TEXTURE_BIAS));
            for (row, values) in matrix.chunks_exact(4).enumerate() {
                compare("b6", slot * 4 + row, values, 0.00008);
            }
        }
        let rows = std::env::var_os("D2R_ACT2_SPOT_CASTER_ROWS").unwrap();
        let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(rows).unwrap()).unwrap();
        let draws = reference.as_array().unwrap();
        assert_eq!(draws.len(), 6);
        for draw in draws {
            let slot = draw["slice"].as_u64().unwrap() as usize;
            for (row, lanes) in RIGID_SPOT_ROWS.chunks_exact(4).enumerate() {
                for (lane, value) in lanes.iter().enumerate() {
                    assert_eq!(Some(f64::from(*value)), draw["vs_b2"][row.to_string()][lane].as_f64());
                }
            }
            for (row, lanes) in spots[slot].chunks_exact(4).enumerate() {
                for (lane, value) in lanes.iter().enumerate() {
                    let expected = draw["vs_b3"][(row + 21).to_string()][lane].as_f64().unwrap() as f32;
                    assert!((expected - value).abs() < 0.00015);
                }
            }
        }
        let rigid_program = sh::CasterPrograms::prepare_spot(&root, "dx12").unwrap();
        assert_eq!(rigid_program.prepared.vertex.identity().source.dxbc_sha256, sh::CASTER_SPOT_VS.1);
        assert_eq!(rigid_program.prepared.fragment.identity().source.dxbc_sha256, sh::CASTER_PS.1);
        let lighting = Lighting::load(&root, &scene).unwrap();
        let mut grid = lighting.grid(&host_view, Receiver::Stage, None, std::iter::empty(), 1024).unwrap();
        let original_count = grid.count;
        activate_spot_records(&mut grid, &lighting.spots, 2, Receiver::Stage).unwrap();
        assert_eq!(original_count, grid.count);
        for (light, record) in lighting.spots.iter().filter(|l| mask(&l.fields) & 1 != 0).zip(grid.data.chunks_exact(64)) {
            let expected = SPOT_ORDER.iter().position(|entity| *entity == light.entity).map_or(u32::MAX, |i| i as u32);
            let actual = u32::from_le_bytes(record[32..36].try_into().unwrap());
            assert_eq!(actual, expected, "{}", light.entity);
        }
    }
    #[test]
    #[ignore = "uses the installed Act III frontend preset and visual profile"]
    fn act3_shadow_slots_follow_the_filtered_receiver_grid() {
        let _ = d2r_assets::gamefiles::require();
        let root = std::path::PathBuf::from(std::env::var_os("D2R_ROOT").unwrap());
        let source = source::SceneSource::load(&root, 3).unwrap();
        let lighting = Lighting::load(&root, &source).unwrap();
        let clips = spot_slots(&source).unwrap();
        let view = Mat4::IDENTITY.to_cols_array();
        for receiver in [Receiver::Stage, Receiver::PreviewActor, Receiver::LevelEnemy] {
            let mut grid = lighting.grid(&view, receiver, None, std::iter::empty(), 4096).unwrap();
            let original = grid.data.clone();
            activate_spot_records(&mut grid, &lighting.spots, 3, receiver).unwrap();
            let count = u32::from_le_bytes(grid.count);
            let points = ((count >> 6) & 0x3ff) as usize;
            let mut changed = Vec::new();
            for (i, light) in lighting.spots.iter().filter(|l| mask(&l.fields) & receiver.light_mask() != 0).enumerate() {
                let at = points * map_lights::POINT_RECORD + i * 64;
                let selector = u32::from_le_bytes(grid.data[at + 32..at + 36].try_into().unwrap());
                if let Some(slot) = ACT3_SPOTS.iter().position(|name| *name == light.entity) {
                    assert_eq!(selector, slot as u32);
                    assert_eq!(clips[slot], spot_clip(light).unwrap());
                    changed.push(at + 32..at + 36);
                } else { assert_eq!(selector, u32::MAX); }
            }
            assert_eq!(changed.len(), 3);
            assert!(original.iter().zip(&grid.data).enumerate().all(|(i, (a,b))| a == b || changed.iter().any(|r| r.contains(&i))));
        }
    }

}
