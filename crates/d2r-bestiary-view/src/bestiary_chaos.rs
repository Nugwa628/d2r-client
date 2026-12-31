//! Persistent original Chaos Sanctuary geometry and animation in the preview pass.
use glam::Vec2;
#[cfg(test)]
use glam::Vec3;
#[cfg(test)]
use crate::bestiary_stage::{PENTAGRAM_LOD, pentagram_centre};
use d2r_map::generation::piece_environment::{PieceEnvironment, PieceEnvironmentSet};
use d2r_map::generation::stream_source::{GeneratedDriver, GeneratedWorld};
use d2r_map::generation::window_producer::{PieceProvider, WindowOutcome};
use d2r_map::streaming::Priority;
use d2r_map::streaming_runtime::{self as rt, Event, RequestedWindow, UploadBudget, Uploads};
use d2r_render::map_environment::{self as envm, MapEnvironment};
use d2r_render::map_lava::LavaPass;
use d2r_render::map_lights::{self, TiledLights, WorldPointLight};
use d2r_render::map_shadows as sh;
use d2r_render::map_standard::{self as sm, StandardPipeline, StandardWindow};
use d2r_render::map_streaming_gpu::{UploadQueue, WindowLeaseProbe};
use d2r_render::map_terrain::{self as terrain, BankRing, HOST_DEPTH, TerrainPipeline, TerrainWindow};
use d2r_render::standard_rock_component::AuthoredFrame;
use d2r_ui::bestiary::PreviewLighting;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[path = "bestiary_compact.rs"]
mod compact;

use crate::bestiary_stone::CompactSurround;
use compact::CompactSource;

const WINDOW_COUNT: usize = 1;
// This is the normalized attachment range consumed by LavaMaterial, independent
// of the projection's near plane. It covers the stage and all admitted cameras.
const DEPTH_RANGE: (f32, f32) = (0., 2048.);

pub(crate) struct StageInputs<'a> {
    pub terrain: &'a TerrainPipeline,
    pub standard: &'a StandardPipeline,
    pub uploads: &'a UploadQueue,
    pub world_windows: usize,
    pub display_programs: &'a Arc<d2r_render::map_display::DisplayPrograms>,
    pub alpha: Option<&'a Arc<d2r_render::map_alpha_threshold::AlphaThresholdPipelines>>,
    pub casters: &'a Arc<d2r_render::map_shadows::CasterPipeline>,
    pub caster_owner: &'a Arc<d2r_render::precise_stage::PreciseOwner>,
    pub foliage: Option<&'a Arc<d2r_render::map_foliage_stream::FoliageShared>>,
    pub foliage_enabled: bool,
    pub foliage_refused: [bool; 2],
}

#[derive(Default)]
pub(crate) enum ChaosStage {
    #[default]
    Empty,
    Loading(Load),
    Ready(Box<LiveChaos>),
    Failed(String),
}

pub(crate) struct Load {
    receive: mpsc::Receiver<Result<LiveChaos, String>>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl ChaosStage {
    pub fn poll(&mut self, root: &Path, device: &wgpu::Device, queue: &wgpu::Queue, inputs: &StageInputs<'_>) {
        if matches!(self, Self::Empty) {
            let (send, receive) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_cancel = cancel.clone();
            let (root, device, queue) = (root.to_owned(), device.clone(), queue.clone());
            let (terrain, standard, uploads) = (inputs.terrain.clone(), inputs.standard.clone(), inputs.uploads.clone());
            let started = Instant::now();
            println!("906 bestiary live Chaos load started");
            *self = match std::thread::Builder::new().name("Bestiary Chaos original scene".into()).spawn(move || {
                let result = LiveChaos::load(&root, &device, &queue, terrain, standard, uploads, &worker_cancel);
                if send.send(result).is_err() {
                    println!("906 bestiary live Chaos discarded closed session load");
                }
            }) {
                Ok(_) => Self::Loading(Load { receive, cancel, started }),
                Err(e) => Self::Failed(e.to_string()),
            };
        }
        let Self::Loading(load) = self else { return };
        match load.receive.try_recv() {
            Ok(Ok(scene)) => {
                println!("906 bestiary live Chaos ready ms={:.1} windows={} standard={} lava={} star={:?} platform_radius={:.3} upload={:?}",
                    load.started.elapsed().as_secs_f64() * 1000., scene.terrain.len(),
                    scene.standard.values().map(StandardWindow::draw_count).sum::<usize>(), scene.lava.placements(),
                    scene.star, scene.platform_radius, scene._uploads.queue().accounting());
                *self = Self::Ready(Box::new(scene));
            }
            Ok(Err(e)) => {
                eprintln!("906 bestiary live Chaos unavailable: {e}");
                *self = Self::Failed(e);
            }
            Err(mpsc::TryRecvError::Disconnected) => *self = Self::Failed("loader disconnected".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    pub fn ready(&mut self) -> Option<&mut LiveChaos> {
        match self { Self::Ready(scene) => Some(scene), _ => None }
    }

    pub fn star(&self) -> Option<[f32; 3]> {
        match self { Self::Ready(scene) => Some(scene.star), _ => None }
    }

    pub fn floor(&self) -> Option<&WalkableFloor> {
        match self { Self::Ready(scene) => Some(&scene.floor), _ => None }
    }

    pub fn status(&self) -> Option<String> {
        match self {
            Self::Ready(_) => None,
            Self::Failed(e) => Some(format!("Chaos backdrop unavailable ({e})")),
            _ => Some("Loading the Chaos Sanctuary...".into()),
        }
    }

    pub fn resident_probes(&self) -> Vec<WindowLeaseProbe> {
        let Self::Ready(stage) = self else { return Vec::new() };
        stage._uploads.resident_windows().iter().filter_map(|w| {
            stage._uploads.resident(&w.key).map(|(_, _, uploaded)| uploaded.observe_leases())
        }).collect()
    }
}

fn check_load(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) || d2r_assets::stop::requested() {
        Err("Chaos preview closed while loading".into())
    } else {
        Ok(())
    }
}

pub(crate) struct LiveChaos {
    _source: GeneratedDriver,
    _uploads: Uploads<UploadQueue>,
    env: MapEnvironment,
    lights: [wgpu::Buffer; 3],
    surround: CompactSurround,
    standard_pipeline: StandardPipeline,
    terrain: BTreeMap<String, TerrainWindow>,
    standard: BTreeMap<String, StandardWindow>,
    bank: BankRing,
    lava: LavaPass,
    linear: Option<LinearDepth>,
    clock: Instant,
    load_started: Option<Instant>,
    pub star: [f32; 3],
    platform_radius: f32,
    floor: WalkableFloor,
    receiver: StandardWindow,
    receiver_offsets: Vec<u32>,
    shadow_resolve: Option<ShadowResolve>,
    effect_tiles: Option<TiledLights>,
    has_effect_lights: bool,
    standard_offsets: Vec<(String, Vec<u32>)>,
}

impl LiveChaos {
    fn load(root: &Path, device: &wgpu::Device, queue: &wgpu::Queue, mut terrain_pipeline: TerrainPipeline,
        mut standard_pipeline: StandardPipeline, upload_queue: UploadQueue, cancel: &AtomicBool) -> Result<Self, String> {
        let err = |e: d2r_render::Error| e.to_string();
        let started = Instant::now();
        let files = d2r_assets::gamefiles::active();
        let archive_before = files.map(|files| files.stats()).unwrap_or_default();
        check_load(cancel)?;
        let CompactSource { engine, key, star, platform_radius, walkable, lava: places, pavement, pavement_offset } = CompactSource::load(root)?;
        let owner = key.to_string();
        let PieceProvider::Plan(plan) = &engine.inputs().pieces else { return Err("missing compact Chaos preset".into()) };
        let (act, level) = (u32::from(plan.plan.act), u32::from(plan.plan.level));

        let floor = WalkableFloor::new(walkable);
        let preset_done = started.elapsed();

        let piece = engine.piece(0).map_err(|e| e.to_string())?;
        let area = PieceEnvironment::from_plan(&piece.record, act, level, plan.tiles).map_err(|e| e.to_string())?;
        let environment = PieceEnvironmentSet::from_pieces(act, level, [Arc::new(area)]).map_err(|e| e.to_string())?;
        let mut env = MapEnvironment::load_generated(root, &environment, envm::ClockStart::Allocated).map_err(err)?;
        env.update([star[0], star[2]], 0, 0.).map_err(err)?;
        let admission = env.admission_rows().map_err(err)?;

        let world = GeneratedWorld::new(&serde_json::json!({"preview": "chaos-sanctuary-center"})).map_err(|e| e.to_string())?;
        let mut source = GeneratedDriver::start(&world, 1, rt::Limits {
            windows: WINDOW_COUNT, completed: WINDOW_COUNT, total_row_bytes: 16 << 20, source_fact_cache_bytes: 32 << 20,
        }).map_err(|e| e.to_string())?;
        // Separate session tickets, shared actual device allocator.
        let mut uploads = Uploads::new(upload_queue, WINDOW_COUNT).map_err(|e| e.to_string())?;
        let produced = {
            let _gate = d2r_render::prodgate::enter();
            check_load(cancel)?;
            engine.produce_for_stream(key).map_err(|e| e.to_string())?
        };
        let produced = match produced {
            WindowOutcome::Ready(produced) => produced,
            WindowOutcome::Outside(_) => return Err("compact Chaos donor is outside the authored preset".into()),
            WindowOutcome::ComputeUnavailable(reason) => return Err(reason.reason),
        };
        let (key, row) = world.add_stream_window(produced.window).map_err(|e| e.to_string())?;
        source.publish(1, vec![RequestedWindow { key, row: Arc::new(row), priority: Priority::Current }])
            .map_err(|e| e.to_string())?;
        let packet_done = started.elapsed();
        let mut prepared_at = None;
        while uploads.resident_count() < WINDOW_COUNT {
            check_load(cancel)?;
            while let Some(event) = source.poll().map_err(|e| e.to_string())? {
                match event {
                    Event::Prepared(handoff) => {
                        prepared_at = Some(started.elapsed());
                        uploads.begin(handoff).map_err(|e| e.to_string())?;
                    }
                    Event::Failed { key, error } => return Err(format!("Chaos source window {key}: {error}")),
                    Event::Stale { key } => return Err(format!("Chaos source window {key} became stale")),
                }
            }
            let mut budget = UploadBudget::priming(Duration::from_millis(3), 16 << 20, 4 << 20).map_err(|e| e.to_string())?;
            uploads.pump(&mut budget).map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(2));
        }

        let resident_at = started.elapsed();

        // Isolate shader resources from the live gameplay scene.
        let lights = terrain::LIGHT_BUFFER_BYTES.map(|size| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Bestiary Chaos stage light data"), size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        }));
        terrain_pipeline.lights = lights.clone();
        standard_pipeline.lights = lights.clone();
        let bank = BankRing::new(device, 3, WINDOW_COUNT as u32).map_err(err)?;
        let (mut terrain, mut standard) = (BTreeMap::new(), BTreeMap::new());
        for w in uploads.resident_windows() {
            check_load(cancel)?;
            let (win, src, resident) = uploads.resident(&w.key).ok_or("lost Chaos window upload")?;
            let ground = TerrainWindow::bind(device, &terrain_pipeline, resident, win, src, &bank)
                .map_err(|e| format!("Chaos terrain {}: {e}", w.key))?;
            let frames = [ground.camera.frame(star, 0.), ground.camera.frame(star, 1.)];
            let mut facts = sm::check_standard_source(src, [&frames[0], &frames[1]], &admission)
                .map_err(|e| format!("Chaos model source {}: {e}", w.key))?;
            let (row, _) = world.row(&w.key).map_err(|e| e.to_string())?.ok_or("missing Chaos source row")?;
            let range_start = |name| row["provenance"][name].as_u64().map(|n| n as usize);
            facts.alpha_threshold_first = range_start("alphaThresholdFirst");
            facts.grunge_first = range_start("grungeFirst");
            if !facts.models.is_empty() {
                let models = StandardWindow::bind_own(device, queue, &standard_pipeline, resident, win, src, Arc::new(facts))
                    .map_err(|e| format!("Chaos models {}: {e}", w.key))?;
                standard.insert(w.key.clone(), models);
            } else if w.key == owner {
                return Err(format!("Chaos platform window {owner} has no admitted Standard model ({:?})", facts.refused.first()));
            }
            terrain.insert(w.key.clone(), ground);
        }
        let input = standard.get(&owner).ok_or("compact Chaos platform model is not resident")?.bind_input().clone();
        let receiver = StandardWindow::bind_own_input(device, queue, &standard_pipeline, input).map_err(err)?;
        let bindings_at = started.elapsed();
        check_load(cancel)?;
        let surround = CompactSurround::new(root, device, queue, &pavement, pavement_offset, lights.clone())?;
        let surround_at = started.elapsed();
        check_load(cancel)?;
        let samplers = envm::original_sampler_table(root).map_err(err)?;
        let lava = crate::lava::load_original_lava(root, device, queue, &samplers, &places)?;
        if lava.placements() != 1 {
            return Err("compact Chaos requires one original local LavaMaterial placement".into());
        }
        let archive_after = files.map(|files| files.stats()).unwrap_or_default();
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        let prepared_at = prepared_at.ok_or("compact Chaos donor was never prepared")?;
        println!("906 bestiary compact Chaos profile preset_ms={:.1} packet_ms={:.1} prepare_ms={:.1} upload_ms={:.1} bindings_ms={:.1} surround_ms={:.1} lava_ms={:.1} process_archive_files={} process_archive_bytes={}",
            ms(preset_done), ms(packet_done - preset_done), ms(prepared_at - packet_done),
            ms(resident_at - prepared_at), ms(bindings_at - resident_at), ms(surround_at - bindings_at),
            ms(started.elapsed() - surround_at), archive_after.extracted - archive_before.extracted,
            archive_after.extracted_bytes - archive_before.extracted_bytes);
        Ok(Self { _source: source, _uploads: uploads, env, lights, surround, standard_pipeline,
            terrain, standard, bank, lava, linear: None, clock: Instant::now(), load_started: Some(started),
            star, platform_radius, floor, receiver, receiver_offsets: Vec::new(), shadow_resolve: None,
            effect_tiles: None, has_effect_lights: false, standard_offsets: Vec::new() })
    }

    pub fn shadow(&self, frame: &AuthoredFrame) -> Option<sh::SliceView> {
        let direction = sh::key_slice_forward(self.env.key_world().ok()?, sh::DEFAULT_SHADOW_PITCH);
        sh::fit_slice_opt(direction, self.star, &frame.view, &frame.projection, sh::DIRECTIONAL_RESOLUTION, true).ok()?
    }

    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, mut frame: AuthoredFrame,
        ordinal: u64, settings: PreviewLighting, shadow: bool, effect_lights: &[WorldPointLight]) -> Result<(), String> {
        let err = |e: d2r_render::Error| e.to_string();
        frame.seconds = self.clock.elapsed().as_secs_f32();
        self.stage_effect_lights(queue, &frame, effect_lights).map_err(err)?;
        let (key, donor) = self.terrain.first_key_value().ok_or("missing compact Chaos terrain donor")?;
        self.surround.stage(device, queue, &self.env, (key, donor), &frame, ordinal,
            settings.map_brightness_pct, settings.map_reflections_pct)?;
        let models_bank = |source: &[u8]| {
            let mut bank = self.env.bank_unit(source, &frame, sm::STANDARD_UNIT_LIGHT)?;
            scale_key(&mut bank, settings);
            Ok(bank)
        };
        self.bank.begin_frame(ordinal);
        self.standard_offsets.clear();
        for (key, window) in &mut self.standard {
            window.refresh_root0(queue, &frame, &models_bank).map_err(err)?;
            self.standard_offsets.push((key.clone(), window.stage_frame_audited(&models_bank, &mut self.bank, 0).map_err(err)?));
        }
        if shadow {
            let key_off_bank = |source: &[u8]| {
                let mut bank = models_bank(source)?;
                scale_key(&mut bank, PreviewLighting { map_brightness_pct: 0, ..settings });
                Ok(bank)
            };
            self.receiver.refresh_root0(queue, &frame, &key_off_bank).map_err(err)?;
            self.receiver_offsets = self.receiver.stage_frame_audited(&key_off_bank, &mut self.bank, 0).map_err(err)?;
        }
        self.bank.flush(queue);
        self.lava.stage_at_depth_range(device, queue, &self.standard_pipeline, &models_bank, &self.standard, &self.terrain,
            ordinal, DEPTH_RANGE).map_err(err)?;
        Ok(())
    }

    fn stage_effect_lights(&mut self, queue: &wgpu::Queue, frame: &AuthoredFrame, points: &[WorldPointLight]) -> d2r_render::Result<()> {
        if points.is_empty() && !self.has_effect_lights { return Ok(()); }
        let grid = map_lights::pack(points, None, &frame.view)?;
        let buffers = &self.lights;
        if map_lights::tiles() {
            let tiles = map_lights::tile_lights(&grid, points, &frame.view, &frame.projection, [frame.width, frame.height], true)?;
            map_lights::write_tiled(queue, buffers.each_ref(), &tiles, self.effect_tiles.as_ref(), Some(&grid.data))?;
            self.effect_tiles = Some(tiles);
        } else {
            terrain::write_light_buffers(queue, buffers, &grid.count, &grid.grid, &grid.data)?;
        }
        self.has_effect_lights = !points.is_empty();
        Ok(())
    }

    pub fn prepass(&self, enc: &mut wgpu::CommandEncoder, depth: &wgpu::TextureView) -> bool {
        if !terrain::terrain_last() { return false; }
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Bestiary Chaos original depth"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(HOST_DEPTH.clear()), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        for (key, offsets) in &self.standard_offsets { self.standard[key].record_depth(&mut pass, offsets); }
        self.surround.record_depth(&mut pass);
        true
    }

    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        if !terrain::terrain_last() { self.surround.record(pass); }
        for (key, offsets) in &self.standard_offsets { self.standard[key].record(pass, offsets); }
        if terrain::terrain_last() { self.surround.record(pass); }
    }

    pub fn opaque(&self, enc: &mut wgpu::CommandEncoder, colors: &[wgpu::TextureView; 2], depth: &wgpu::TextureView) {
        let prepass = self.prepass(enc, depth);
        let clear = |view| Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Bestiary Chaos original map"),
            color_attachments: &[clear(&colors[0]), clear(&colors[1])],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth, depth_ops: Some(wgpu::Operations {
                    load: if prepass { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(HOST_DEPTH.clear()) },
                    store: wgpu::StoreOp::Store,
                }), stencil_ops: None,
            }),
            ..Default::default()
        });
        self.record(&mut pass);
    }

    /// The Standard permutation has no admitted shadow sampler. Reuse its
    /// original key-off color for the one platform window, then select between
    /// lit and key-off with the existing original caster's depth comparison.
    pub fn resolve_shadow(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder,
        colors: &[wgpu::TextureView; 2], depth: &wgpu::TextureView, key_depth: &wgpu::TextureView,
        frame: &AuthoredFrame, light: &sh::SliceView,
    ) {
        let Some(inverse) = sh::inverse(&d2r_animation::multiply(&frame.view, &frame.projection)) else { return };
        let extent = [frame.width, frame.height];
        if self.shadow_resolve.as_ref().is_none_or(|s| s.extent != extent) {
            self.shadow_resolve = Some(ShadowResolve::new(device, extent));
        }
        let resolve = self.shadow_resolve.as_ref().unwrap();
        {
            let color = |view, load| Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Bestiary Chaos Standard key-off receiver"),
                color_attachments: &[color(&resolve.key_off, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)), color(&colors[1], wgpu::LoadOp::Load)],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }), stencil_ops: None,
                }),
                ..Default::default()
            });
            self.receiver.record(&mut pass, &self.receiver_offsets);
        }
        resolve.encode(device, queue, enc, &colors[0], depth, key_depth, inverse, light.texture,
            [self.star[0], self.star[1], self.star[2], self.platform_radius.powi(2)]);
    }

    pub fn lava(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder,
        colors: &[wgpu::TextureView; 2], depth: &wgpu::TextureView, extent: [u32; 2], near: f32) -> Result<usize, String> {
        if self.linear.as_ref().is_none_or(|linear| linear.depth != *depth) {
            self.linear = Some(LinearDepth::new(device, depth, extent));
        }
        let linear = self.linear.as_ref().ok_or("missing Chaos linear depth")?;
        linear.encode(queue, enc, near);
        let draws = self.lava.encode(device, enc, &colors[0], &colors[1], depth, &linear.view).map_err(|e| e.to_string())?;
        if draws != 0 && let Some(started) = self.load_started.take() {
            println!("906 bestiary compact Chaos first complete frame ms={:.1} lava={draws}",
                started.elapsed().as_secs_f64() * 1000.);
        }
        Ok(draws)
    }

    pub fn elapsed(&self) -> f32 { self.clock.elapsed().as_secs_f32() }
}

#[derive(Clone)]
pub(crate) struct WalkableFloor {
    triangles: Vec<[[f32; 3]; 3]>,
    cells: HashMap<[i32; 2], Vec<usize>>,
    min: Vec2,
    max: Vec2,
}

#[cfg(test)]
pub(crate) fn platform(
    root: &Path,
    engine: &d2r_map::generation::window_producer::WindowEngine,
) -> Result<([f32; 3], f32, WalkableFloor, String), String> {
    let ([x, z], _, visible, world) = crate::generated::model_place_in(engine, PENTAGRAM_LOD).map_err(|e| e.to_string())?;
    let bytes = d2r_assets::gamefiles::require().read_io(PENTAGRAM_LOD).map_err(|e| e.to_string())?;
    let model = d2r_assets::model::read_model(&mut d2r_assets::gr2::Reader::new(&bytes).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let (local, radius) = pentagram_centre(&model, visible).ok_or("missing installed Chaos star surface")?;
    let star = std::array::from_fn(|i| (world[3][i] + (0..3).map(|j| f64::from(local[j]) * world[j][i]).sum::<f64>()) as f32);
    let radius = radius * world[0][0].hypot(world[0][2]).min(world[2][0].hypot(world[2][2])) as f32;
    Ok((star, radius, WalkableFloor::from_model(&model, visible, world, star)?, format!("{x}-{z}")))
}

#[cfg(test)]
pub(crate) fn compact_platform(root: &Path) -> Result<([f32; 3], WalkableFloor), String> {
    use d2r_map::generation::window_producer::{ProducerError, Result, TerrainCompute};
    struct GeometryOnly;
    impl TerrainCompute for GeometryOnly {
        fn compute(&self, _: &[u8]) -> Result<d2r_map::generation::window_packets::RingOutputs> {
            Err(ProducerError::Unresolved("Only source placement geometry is needed".into()))
        }
        fn label(&self) -> String { "footing geometry".into() }
    }
    let source = CompactSource::load_with_compute(root, Arc::new(GeometryOnly))?;
    Ok((source.star, WalkableFloor::new(source.walkable)))
}

impl WalkableFloor {
    const CELL_HD: f32 = 4.;
    const SITE_STEP_HD: f32 = 0.25;

    fn cell(point: Vec2) -> [i32; 2] {
        (point / Self::CELL_HD).floor().as_ivec2().to_array()
    }

    fn new(triangles: Vec<[[f32; 3]; 3]>) -> Self {
        let mut cells = HashMap::<_, Vec<_>>::new();
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = Vec2::splat(f32::NEG_INFINITY);
        for (i, tri) in triangles.iter().enumerate() {
            let [a, b, c] = tri.map(|v| Vec2::new(v[0], v[2]));
            let lo = a.min(b).min(c);
            let hi = a.max(b).max(c);
            min = min.min(lo);
            max = max.max(hi);
            // Keep the same edge tolerance on both sides of a cell boundary.
            let pad = (hi - lo) * 0.0002 + Vec2::splat(0.0001);
            let [x0, z0] = Self::cell(lo - pad);
            let [x1, z1] = Self::cell(hi + pad);
            for x in x0..=x1 {
                for z in z0..=z1 {
                    cells.entry([x, z]).or_default().push(i);
                }
            }
        }
        Self { triangles, cells, min, max }
    }

    #[cfg(test)]
    fn from_model(model: &d2r_assets::model::Model, visible: u32, world: [[f64; 4]; 4], star: [f32; 3]) -> Result<Self, String> {
        let mut triangles = Vec::new();
        for mesh in model.meshes.iter().filter(|m| m.render_layer & visible != 0) {
            for tri in mesh.indices.chunks_exact(3) {
                let vertices: [[f32; 3]; 3] = std::array::from_fn(|i| {
                    let p = mesh.vertices[tri[i] as usize].position;
                    std::array::from_fn(|j| (world[3][j] + (0..3).map(|k| f64::from(p[k]) * world[k][j]).sum::<f64>()) as f32)
                });
                let [a, b, c] = vertices.map(Vec3::from_array);
                let normal = (b - a).cross(c - a).normalize_or_zero();
                // The original star's top paving. Exclude walls, decorative
                // slopes and lower rock (and every separate LavaMaterial mesh).
                if normal.y.abs() >= 0.95 && vertices.iter().all(|p| (p[1] - star[1]).abs() <= 0.5) {
                    triangles.push(vertices);
                }
            }
        }
        let floor = Self::new(triangles);
        floor.height([star[0], star[2]]).ok_or("source pentagram has no walkable top")?;
        Ok(floor)
    }

    pub(crate) fn height(&self, [x, z]: [f32; 2]) -> Option<f32> {
        let p = Vec2::new(x, z);
        self.cells.get(&Self::cell(p))?.iter().filter_map(|&index| {
            let tri = &self.triangles[index];
            let [a, b, c] = tri.map(|v| Vec2::new(v[0], v[2]));
            let ab = b - a;
            let ac = c - a;
            let ap = p - a;
            let d = ab.perp_dot(ac);
            if d.abs() < 1e-5 { return None; }
            let (u, v) = (ap.perp_dot(ac) / d, ab.perp_dot(ap) / d);
            (u >= -1e-4 && v >= -1e-4 && u + v <= 1.0001)
                .then(|| tri[0][1] + u * (tri[1][1] - tri[0][1]) + v * (tri[2][1] - tri[0][1]))
        }).max_by(f32::total_cmp)
    }

    pub fn support(&self, center: [f32; 3], footprint: &[[f32; 2]]) -> Option<f32> {
        let center_y = self.height([center[0], center[2]])?;
        footprint.iter().try_fold(center_y, |top, &[x, z]| {
            let y = self.height([center[0] + x, center[2] + z])?;
            ((y - center_y).abs() <= 0.25).then_some(top.max(y))
        })
    }

    /// Try the exact preferred site first, then minimize planar displacement
    /// on a quarter-HD lattice covering the original walkable geometry.
    /// `accept` can require a second actor's support at the same relative pose.
    pub fn nearest_site<T>(
        &self,
        preferred: [f32; 3],
        footprint: &[[f32; 2]],
        mut accept: impl FnMut([f32; 3]) -> Result<Option<T>, String>,
    ) -> Result<Option<([f32; 3], T)>, String> {
        let [x, _, z] = preferred;
        let mut site = |x, z| -> Result<Option<([f32; 3], T)>, String> {
            let Some(y) = self.support([x, 0., z], footprint) else { return Ok(None) };
            let stance = [x, y, z];
            Ok(accept(stance)?.map(|value| (stance, value)))
        };
        if let Some(exact) = site(x, z)? {
            return Ok(Some(exact));
        }
        if self.triangles.is_empty() {
            return Ok(None);
        }
        let (foot_min, foot_max) = footprint.iter().copied().map(Vec2::from_array)
            .fold((Vec2::ZERO, Vec2::ZERO), |(min, max), v| (min.min(v), max.max(v)));
        let preferred_xz = Vec2::new(x, z);
        let step = Self::SITE_STEP_HD;
        let lo = ((self.min - foot_min - preferred_xz) / step).ceil().as_ivec2();
        let hi = ((self.max - foot_max - preferred_xz) / step).floor().as_ivec2();
        if lo.x > hi.x || lo.y > hi.y {
            return Ok(None);
        }
        let limit = lo.abs().max(hi.abs()).max_element();
        let mut best = None;
        let mut best_distance2 = i64::MAX;
        for ring in 1..=limit {
            // The shortest possible Euclidean displacement on this square ring.
            if i64::from(ring).pow(2) >= best_distance2 { break; }
            let sides = (-ring..=ring).flat_map(|i| [[i, -ring], [i, ring]]);
            let ends = (-ring + 1..ring).flat_map(|i| [[-ring, i], [ring, i]]);
            for [dx, dz] in sides.chain(ends) {
                if dx < lo.x || dx > hi.x || dz < lo.y || dz > hi.y { continue; }
                let distance2 = i64::from(dx).pow(2) + i64::from(dz).pow(2);
                if distance2 >= best_distance2 { continue; }
                if let Some(found) = site(x + dx as f32 * step, z + dz as f32 * step)? {
                    best = Some(found);
                    best_distance2 = distance2;
                }
            }
        }
        Ok(best)
    }
}

/// Keep the original count, key direction, receiver selector and material
/// coefficients. These are the direct-light inputs of both native PS paths.
fn scale_key(bank: &mut [u8], settings: PreviewLighting) {
    let brightness = settings.map_brightness_pct as f32 / 100.;
    let reflection = settings.map_reflections_pct as f32 / 100.;
    let at = 15 * 1536 + 2 * 16;
    for (i, gain) in [brightness, brightness * reflection].into_iter().enumerate() {
        let word = &mut bank[at + i * 4..at + i * 4 + 4];
        let value = f32::from_le_bytes(word.try_into().unwrap());
        word.copy_from_slice(&(value * gain).to_le_bytes());
    }
}

struct ShadowResolve {
    extent: [u32; 2],
    key_off: wgpu::TextureView,
    rows: wgpu::Buffer,
    compare: wgpu::Sampler,
    pipeline: wgpu::RenderPipeline,
}

impl ShadowResolve {
    fn new(device: &wgpu::Device, extent: [u32; 2]) -> Self {
        let format = d2r_render::formats::hdr_format();
        let key_off = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Bestiary Chaos Standard without key"),
            size: wgpu::Extent3d { width: extent[0], height: extent[1], depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        }).create_view(&Default::default());
        let rows = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Bestiary Chaos shadow transforms"), size: 160,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let compare = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Bestiary Chaos shadow comparison"),
            mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
            compare: Some(sh::RECEIVER_COMPARE), ..Default::default()
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Bestiary Chaos resolve original key shadow"),
            source: wgpu::ShaderSource::Wgsl(r"
                struct Rows { screen_to_world: mat4x4f, world_to_shadow: mat4x4f, floor: vec4f, view: vec4f };
                @group(0) @binding(0) var scene_depth: texture_depth_2d;
                @group(0) @binding(1) var key_off: texture_2d<f32>;
                @group(0) @binding(2) var caster: texture_depth_2d;
                @group(0) @binding(3) var shadow_compare: sampler_comparison;
                @group(0) @binding(4) var<uniform> rows: Rows;
                @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
                    let p = array(vec2f(-1., -1.), vec2f(3., -1.), vec2f(-1., 3.));
                    return vec4f(p[i], 0., 1.);
                }
                @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
                    let texel = vec2i(p.xy);
                    let depth = textureLoad(scene_depth, texel, 0);
                    if (depth <= 0.) { discard; }
                    let ndc = p.xy * rows.view.xy * vec2f(2., -2.) + vec2f(-1., 1.);
                    let h = rows.screen_to_world * vec4f(ndc, depth, 1.);
                    let hit = h.xyz / h.w;
                    let d = hit.xz - rows.floor.xz;
                    if (dot(d, d) >= rows.floor.w || abs(hit.y - rows.floor.y) > 0.5) { discard; }
                    let shadow = rows.world_to_shadow * vec4f(hit + vec3f(0., rows.view.z, 0.), 1.);
                    let uvz = shadow.xyz / shadow.w;
                    if (any(uvz <= vec3f(0.)) || any(uvz >= vec3f(1.))) { discard; }
                    let visibility = textureSampleCompareLevel(caster, shadow_compare, uvz.xy, uvz.z);
                    return vec4f(textureLoad(key_off, texel, 0).rgb, 1. - visibility);
                }
            ".into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Bestiary Chaos live key shadow"), layout: None,
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[
                Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::COLOR }),
            ] }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
        });
        Self { extent, key_off, rows, compare, pipeline }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder,
        hdr: &wgpu::TextureView, depth: &wgpu::TextureView, key_depth: &wgpu::TextureView,
        screen_to_world: sh::M4, world_to_shadow: sh::M4, floor: [f32; 4],
    ) {
        let rows: Vec<_> = screen_to_world.into_iter().chain(world_to_shadow).chain(floor)
            .chain([1. / self.extent[0] as f32, 1. / self.extent[1] as f32, sh::RECEIVER_NORMAL_OFFSET, 0.]).collect();
        queue.write_buffer(&self.rows, 0, bytemuck::cast_slice(&rows));
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Bestiary Chaos key shadow inputs"), layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.key_off) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(key_depth) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.compare) },
                wgpu::BindGroupEntry { binding: 4, resource: self.rows.as_entire_binding() },
            ],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Bestiary Chaos apply key shadow"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: hdr, depth_slice: None, resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub(super) struct LinearDepth {
    pub(super) depth: wgpu::TextureView,
    pub(super) view: wgpu::TextureView,
    projection: wgpu::Buffer,
    inputs: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

impl LinearDepth {
    pub(super) fn new(device: &wgpu::Device, depth: &wgpu::TextureView, extent: [u32; 2]) -> Self {
        let linear = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Bestiary Chaos t38"), size: wgpu::Extent3d { width: extent[0], height: extent[1], depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let view = linear.create_view(&Default::default());
        let projection = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Bestiary Chaos t38 projection"), size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        // Same normalized linear-depth conversion used by ps_linearize_depth:
        // positive view-space Z = near / reverse-Z; t38 stores (Z - min)/(max - min).
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Bestiary Chaos linear depth"),
            source: wgpu::ShaderSource::Wgsl(r"
                @group(0) @binding(0) var z: texture_depth_2d;
                @group(0) @binding(1) var<uniform> range: vec4f;
                @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
                    let p = array(vec2f(-1., -1.), vec2f(3., -1.), vec2f(-1., 3.));
                    return vec4f(p[i], 0., 1.);
                }
                @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) f32 {
                    let d = textureLoad(z, vec2i(p.xy), 0);
                    return (range.x / max(d, 1e-14) - range.y) * range.z;
                }
            ".into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Bestiary Chaos linear depth"), layout: None,
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[
                Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::R32Float, blend: None, write_mask: wgpu::ColorWrites::ALL }),
            ] }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let inputs = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Bestiary Chaos linear depth inputs"), layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) },
                wgpu::BindGroupEntry { binding: 1, resource: projection.as_entire_binding() },
            ],
        });
        Self { depth: depth.clone(), view, projection, inputs, pipeline }
    }

    fn encode(&self, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, near: f32) {
        self.encode_range(queue, enc, near, DEPTH_RANGE);
    }

    pub(super) fn encode_range(&self, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, near: f32, (lo, hi): (f32, f32)) {
        queue.write_buffer(&self.projection, 0, bytemuck::cast_slice(&[near, lo, 1. / (hi - lo), 0.]));
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Bestiary Chaos linear depth"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view, depth_slice: None, resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_map_light_preserves_the_original_single_key_binding() {
        let mut bank = vec![0u8; terrain::BANK_BYTES];
        let start = 15 * 1536;
        bank[start..start + 4].copy_from_slice(&1_u32.to_le_bytes());
        for (index, value) in [0.5_f32, 3., 4., 0., -1., 0., 0., 0.].into_iter().enumerate() {
            let word = start + 32 + 4 * index;
            bank[word..word + 4].copy_from_slice(&value.to_le_bytes());
        }
        let original = bank.clone();
        let settings = PreviewLighting { map_brightness_pct: 50, map_reflections_pct: 200, ..Default::default() };
        scale_key(&mut bank, settings);
        let read = |data: &[u8], i: usize| f32::from_le_bytes(data[start + 32 + i * 4..start + 36 + i * 4].try_into().unwrap());
        assert_eq!((read(&bank, 0), read(&bank, 1)), (0.25, 3.));
        assert_eq!(bank[..start + 32], original[..start + 32]);
        assert_eq!(bank[start + 40..], original[start + 40..]);
        scale_key(&mut bank, PreviewLighting { map_brightness_pct: 0, ..settings });
        assert_eq!((read(&bank, 0), read(&bank, 1)), (0., 0.));
    }

    #[test]
    fn abandoned_loader_cannot_publish_into_the_reopened_stage() {
        let (old_sender, receive) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let old = ChaosStage::Loading(Load { receive, cancel: cancel.clone(), started: Instant::now() });
        drop(old);
        assert!(check_load(&cancel).is_err());
        let (next_sender, next) = mpsc::channel::<Result<LiveChaos, String>>();
        assert!(old_sender.send(Err("old scene".into())).is_err());
        assert!(matches!(next.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(next_sender.send(Err("new scene".into())).is_ok());
        assert!(matches!(next.try_recv(), Ok(Err(error)) if error == "new scene"));
    }

    #[test]
    fn platform_requires_support_at_each_foot() {
        let floor = WalkableFloor::new(vec![
            [[-2., 8.95, -2.], [2., 8.95, -2.], [2., 8.95, 2.]],
            [[-2., 8.95, -2.], [2., 8.95, 2.], [-2., 8.95, 2.]],
        ]);
        assert_eq!(floor.support([0., 0., 0.], &[[-1., -1.], [1., 1.]]), Some(8.95));
        assert!(floor.support([0., 0., 0.], &[[-1., -1.], [4., 1.]]).is_none());
    }

    #[test]
    fn platform_search_keeps_center_or_uses_nearest_supported_footings() {
        let rectangle = |x0, x1, z0, z1, y| {
            [ [[x0, y, z0], [x1, y, z0], [x1, y, z1]],
              [[x0, y, z0], [x1, y, z1], [x0, y, z1]] ]
        };
        let floor = WalkableFloor::new([
            rectangle(-1., 1., -1., 1., 9.),
            rectangle(-1., 1., 2., 3., 9.1),
            rectangle(-1., 1., -4., -3., 9.),
        ].concat());
        let preferred = [0.25, 8.5, 0.5];
        let solo = floor.nearest_site(preferred, &[[0.25, 0.25]], |_| Ok(Some(()))).unwrap();
        assert_eq!(solo.unwrap().0, [0.25, 9., 0.5]);
        let over_gap = [0.25, 8.5, 1.75];
        assert_eq!(floor.support(over_gap, &[]), None);
        assert_eq!(floor.support(preferred, &[[0., 1.]]), None);
        let solo = floor.nearest_site(over_gap, &[[0.25, 0.25]], |_| Ok(Some(()))).unwrap();
        assert_eq!(solo.unwrap().0, [0.25, 9.1, 2.]);
        let pair = floor.nearest_site(over_gap, &[[0.25, 0.25]], |site| {
            let target = [site[0], site[1], site[2] - 4.];
            Ok(floor.support(target, &[[0., 0.25]]).map(|y| [target[0], y, target[2]]))
        }).unwrap();
        assert_eq!(pair, Some(([0.25, 9., 0.75], [0.25, 9., -3.25])));
        assert!(floor.nearest_site(preferred, &[[0., 8.]], |_| Ok(Some(()))).unwrap().is_none());
    }
}
