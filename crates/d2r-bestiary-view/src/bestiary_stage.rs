//! Stage for the Bestiary render view.
//!
//! The stage is a prerendered picture of a map spot (colour + depth), made by a child run of this exe
//! (headless, hidden window, idle priority) and cached on the host. The monster is drawn with the stage's own
//! camera (same eye and orientation, an off-centre crop of its projection), its depth seeded from the stage
//! depth, so the platform edge hides it; the composite takes the monster where it is nearer than the stage.
//!
//! - Zoom ladder (condition a): the child renders the spot at STAGE_LEVELS camera distances (half frame
//!   heights starting one step wider than the original gameplay view, spaced by a factor of sqrt 2); the view
//!   crops the closest level that holds the monster's framing, so a crop never spans fewer than 1/sqrt 2 of the
//!   level's height (the pixel scale at the tightest framing is printed: target px per stage px).
//! - Floor (condition b): the Chaos anchor is the centre of the placed pentagram surface. Stage depth
//!   supplies occlusion and records the visible floor height for verification.
//! - Light (condition c): the light packets are derived per frame from the bound windows near the unit
//!   (environment bank + donor window); the child has no format to store them, so the monster is lit at the
//!   player's spot (the camp stand-in: the same spot). Said on the console and in the report.
//! - Flames (condition d): the child run drops flame particle effects (D2R_STAGE_FLAMES=0 in its
//!   environment; selection by effect file name, HYPOTHESIS, every dropped and kept name printed once).
//! - Cache (condition e): `%LOCALAPPDATA%/D2RES/cache/stage/<key>` (`d2r_assets::app_paths`), key = exe build (size + time) +
//!   game data version (.build.info) + stage settings. Host only: nothing of it goes into a package.
//! - Child (condition f): `D2R_STAGE_CHILD=<dir>`, the parent measures its own frame interval while the
//!   child builds, the child its peak VRAM (both printed and kept in the cache's meta).
//! - Off switch (condition g): `D2R_BESTIARY_STAGE=0` (black box). `camp` = the test stand-in (the player's
//!   spot in the current level; never the shipped stage); `chaos` = the Chaos Sanctuary star platform: the child
//!   runs `--start-map chaos-sanctuary` (rof) and takes the stage point from the placed pentagram model.
//!   Chaos is the default.
use crate::source::Any;
use crate::bestiary_orbit::{self as orbit, ChildOrbit, OrbitCamera, OrbitFrame, OrbitMeta, OrbitRequest};
use d2r_ui::bestiary::PREVIEW_TILT_DEG;
use d2r_render::map_particles as mp;
use d2r_render::map_viewer::{self as v, FlyCamera};
use d2r_render::standard_rock_component::AuthoredFrame;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

pub const STAGE_ENV: &str = "D2R_BESTIARY_STAGE";
const CHILD_ENV: &str = "D2R_STAGE_CHILD";
const FLAMES_ENV: &str = "D2R_STAGE_FLAMES";
static REFLECTION_ANCHOR: std::sync::OnceLock<[f32; 3]> = std::sync::OnceLock::new();

pub(crate) fn reflection_anchor() -> Option<[f32; 3]> {
    REFLECTION_ANCHOR.get().copied()
}
/// Version of the cache layout and the child's rules (part of the key).
const STAGE_VERSION: u32 = 3;
pub(crate) const PENTAGRAM_LOD: &str = "data/hd/env/model/act4/diab/act4_diab_cathedral/pentagram01_lod0.model";
const PENTAGRAM_STAR_MATERIAL: &str = "_pentagram01_l_alb.texture";
/// Child render extent (16:9, as the view's target).
pub const STAGE_EXTENT: [u32; 2] = [3840, 2160];
/// Camera pitch of the stage (degrees down; the view's own camera uses the same).
pub const STAGE_PITCH_DEG: f32 = 12.;
const FLOOR_RAY_MARGIN_DEG: f32 = 2.;
const ORBIT_MAX_HALF: f32 = 200.;
/// Ladder levels (host design): half frame heights H0 * 2^((1-k)/2), k = 0..STAGE_LEVELS.
pub const STAGE_LEVELS: usize = 10;
/// Child settle rule per level: wait for the camera and streaming. Reject a level that reaches the cap.
const SETTLE_MIN: u64 = 30;
const SETTLE_CLEAN: u32 = 20;
const SETTLE_MAX: u64 = 600;
const ORBIT_SETTLE_MAX: u64 = 1800;
/// Child frame cap (the child ends by itself even if the parent is gone).
const CHILD_MAX_FRAMES: u64 = 9000;

/// H0: half the original gameplay view's height at its focus distance (mode-1 distance and vertical field).
pub fn stage_h0() -> f32 {
    v::ORIGINAL_MODE1_DISTANCE * (v::ORIGINAL_VFOV_DEG.to_radians() * 0.5).tan()
}

pub fn level_halves() -> Vec<f32> {
    (0..STAGE_LEVELS).map(|k| stage_h0() * 0.5f32.powf((k as f32 - 1.) * 0.5)).collect()
}

/// Aim of a level (host design): the camera looks at the stage point raised by AIM of the level's half
/// height, so a unit standing there that fills the level's frame is centred (the floor point sits low).
pub const AIM: f32 = 0.8;

pub fn level_target(s: [f32; 3], half: f32) -> [f32; 3] {
    [s[0], s[1] + half * AIM, s[2]]
}

/// Forward of the stage camera: along +z, STAGE_PITCH_DEG down (as the view's camera).
pub fn stage_forward() -> [f32; 3] {
    let p = STAGE_PITCH_DEG.to_radians();
    [0., -p.sin(), p.cos()]
}

/// Move and turn the camera about the locked posed focus, without rolling or following the clip.
pub(crate) fn orbit_camera(s: [f32; 3], pose: OrbitCamera, p11: f32) -> FlyCamera {
    let [_, forward_y, forward_z] = stage_forward();
    let distance = pose.half * p11;
    let dx = -pose.focus[0];
    let dy = pose.half * AIM - forward_y * distance - pose.focus[1];
    let dz = -forward_z * distance - pose.focus[2];
    let (tilt_s, tilt_c) = pose.tilt_deg.to_radians().sin_cos();
    let orbit_z = dy * tilt_s + dz * tilt_c;
    let (yaw_s, yaw_c) = pose.yaw.sin_cos();
    FlyCamera {
        eye: [s[0] + pose.focus[0] + dx * yaw_c - orbit_z * yaw_s,
              s[1] + pose.focus[1] + dy * tilt_c - dz * tilt_s,
              s[2] + pose.focus[2] + dx * yaw_s + orbit_z * yaw_c],
        yaw_deg: -pose.yaw.to_degrees(),
        pitch_deg: -(STAGE_PITCH_DEG + pose.tilt_deg),
    }
}

// ---------------------------------------------------------------------------------------------- small maths

/// Row-vector 4x4 product (row-major: translation in 12..14), `a` applied first.
pub fn mul4(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    std::array::from_fn(|i| {
        let (r, c) = (i / 4, i % 4);
        (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum()
    })
}

fn xform(p: [f32; 3], m: &[f32; 16]) -> [f32; 4] {
    std::array::from_fn(|c| p[0] * m[c] + p[1] * m[4 + c] + p[2] * m[8 + c] + m[12 + c])
}

pub(crate) fn project_point(p: [f32; 3], view: &[f32; 16], proj: &[f32; 16]) -> Option<[f32; 2]> {
    let q = xform(p, &mul4(view, proj));
    (q[3] > proj[14]).then(|| [q[0] / q[3], q[1] / q[3]])
}

/// Centre and limiting fill of the projected silhouette in the visible strip.
pub fn projected_fill(pts: &[[f32; 3]], origin: [f32; 3], view: &[f32; 16], proj: &[f32; 16], strip: f32) -> Option<(f32, f32, f32, bool)> {
    let (lo, hi) = projected_bounds(pts, origin, view, proj)?;
    let hx = (hi[0] - lo[0]) * 0.5 / strip.max(0.05);
    let hy = (hi[1] - lo[1]) * 0.5;
    Some(((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, hx.max(hy), hx > hy))
}

fn projected_bounds(pts: &[[f32; 3]], origin: [f32; 3], view: &[f32; 16], proj: &[f32; 16]) -> Option<([f32; 2], [f32; 2])> {
    let (first, rest) = pts.split_first()?;
    let m = mul4(&translation(origin), &mul4(view, proj));
    let project = |p| {
        let q = xform(p, &m);
        (q[3] > proj[14]).then(|| [q[0] / q[3], q[1] / q[3]])
    };
    let mut lo = project(*first)?;
    let mut hi = lo;
    for p in rest {
        let q = project(*p)?;
        for i in 0..2 {
            lo[i] = lo[i].min(q[i]);
            hi[i] = hi[i].max(q[i]);
        }
    }
    Some((lo, hi))
}

/// Inverse of a rigid row-vector view (rotation + translation): p_world = (p_view - t) R^T.
fn rigid_inverse_point(view: &[f32; 16], pv: [f32; 3]) -> [f32; 3] {
    let d = [pv[0] - view[12], pv[1] - view[13], pv[2] - view[14]];
    std::array::from_fn(|r| d[0] * view[r * 4] + d[1] * view[r * 4 + 1] + d[2] * view[r * 4 + 2])
}

pub fn translation(o: [f32; 3]) -> [f32; 16] {
    [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., o[0], o[1], o[2], 1.]
}

pub(crate) fn pentagram_centre(model: &d2r_assets::model::Model, visible: u32) -> Option<([f32; 3], f32)> {
    // This material covers the stone pieces that trace the star and its complete circular rim.
    // The midpoint of opposite limits of that rim gives the centre in both horizontal axes.
    let meshes = model.meshes.iter().filter(|m| m.render_layer & visible != 0);
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for m in meshes.clone() {
        for g in m.groups.iter().filter(|g| g.texture_maps.get("AlbedoTexture").is_some_and(|s| s.ends_with(PENTAGRAM_STAR_MATERIAL))) {
            for &i in &m.indices[g.first_index as usize..(g.first_index + g.index_count) as usize] {
                let [x, _, z] = m.vertices[i as usize].position;
                for (j, p) in [x, z].into_iter().enumerate() {
                    lo[j] = lo[j].min(p);
                    hi[j] = hi[j].max(p);
                }
            }
        }
    }
    let [x, z] = std::array::from_fn(|j| (lo[j] + hi[j]) * 0.5);
    if !x.is_finite() || !z.is_finite() {
        return None;
    }
    // Use the topmost original triangle at that point, including the central paving.
    let y = meshes.flat_map(|m| m.indices.chunks_exact(3).filter_map(move |t| {
        let [a, b, c] = std::array::from_fn(|i| m.vertices[t[i] as usize].position);
        let cross = |u: [f32; 2], v: [f32; 2]| u[0] * v[1] - u[1] * v[0];
        let ab = [b[0] - a[0], b[2] - a[2]];
        let ac = [c[0] - a[0], c[2] - a[2]];
        let ap = [x - a[0], z - a[2]];
        let d = cross(ab, ac);
        if d.abs() <= f32::EPSILON {
            return None;
        }
        let u = cross(ap, ac) / d;
        let v = cross(ab, ap) / d;
        (u >= 0. && v >= 0. && u + v <= 1.).then(|| a[1] + u * (b[1] - a[1]) + v * (c[1] - a[1]))
    })).max_by(f32::total_cmp)?;
    let radius = (hi[0] - lo[0]).min(hi[1] - lo[1]) * 0.5;
    Some(([x, y, z], radius))
}

/// f32 -> IEEE half bits (round to nearest; depth values are positive and small).
pub fn f16_bits(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let m = b & 0x7f_ffff;
    if x.is_nan() {
        return 0x7e00;
    }
    if e >= 31 {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = m | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = (m >> shift) + ((m >> (shift - 1)) & 1);
        return sign | half as u16;
    }
    let mut out = ((e as u32) << 10) | (m >> 13);
    if (m >> 12) & 1 == 1 {
        out += 1;
    }
    sign | out as u16
}

pub fn f16_value(h: u16) -> f32 {
    let e = ((h >> 10) & 0x1f) as i32;
    let m = (h & 0x3ff) as f32;
    let s = if h & 0x8000 != 0 { -1. } else { 1. };
    match e {
        0 => s * m * 2f32.powi(-24),
        31 => s * f32::INFINITY,
        _ => s * (1. + m / 1024.) * 2f32.powi(e - 15),
    }
}

// ---------------------------------------------------------------------------------------------- cache

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Request {
    pub key: String,
    /// Resolve the stage point from the placed pentagram in the Chaos preset.
    pub chaos: bool,
    /// Stage point (the star centre; the camp stand-in: the player's spot), floor height of the parent.
    pub s: [f32; 3],
    pub halves: Vec<f32>,
    pub pitch_deg: f32,
    pub extent: [u32; 2],
    pub level: String,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct LevelMeta {
    pub half: f32,
    pub view: [f32; 16],
    pub projection: [f32; 16],
    pub width: u32,
    pub height: u32,
    pub colour: String,
    pub depth: String,
    pub key: Option<StageKey>,
    pub frames_waited: u64,
    pub settled: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct StageKey {
    pub direction: [f32; 3],
    pub occluded_colour: String,
    pub receiver_radius: f32,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Meta {
    pub request: Request,
    pub levels: Vec<LevelMeta>,
    /// Floor height at the stage point from the stage depth (the closest level).
    pub s_floor: Option<f32>,
    pub peak_vram_bytes: u64,
    pub build_s: f64,
}

pub fn cache_root() -> PathBuf {
    d2r_assets::app_paths::stage_cache_dir()
}

fn exe_build() -> String {
    let Ok(exe) = std::env::current_exe() else { return "exe unknown".into() };
    match std::fs::metadata(&exe) {
        Ok(m) => format!("{}:{}", m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())),
        Err(_) => "exe unknown".into(),
    }
}

fn game_build() -> String {
    let game = std::env::var_os("D2R_GAME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(d2r_assets::casc::DEFAULT_GAME));
    std::fs::read_to_string(game.join(".build.info")).unwrap_or_else(|_| "game build unknown".into())
}

/// Cache key: exe build + game data version + stage settings (the request without its key).
pub fn stage_key(exe: &str, game: &str, level: &str, s: [f32; 3], halves: &[f32], pitch: f32, extent: [u32; 2]) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let q = |x: f32| if x.is_finite() { (x * 2.).round() as i64 } else { i64::MIN }; // half-HD steps; NaN = the plan start
    h.update(format!("v{STAGE_VERSION}|{exe}|{game}|{level}|{},{},{}|{:?}|{pitch}|{}x{}|flames off", q(s[0]), q(s[1]), q(s[2]), halves.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), extent[0], extent[1]));
    h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------- child side

/// The child run: places the fly camera per ladder level, waits until the windows on screen are drawn, reads
/// the display colour and the scene depth back and writes them to the cache directory.
pub struct Child {
    dir: PathBuf,
    req: Request,
    level: usize,
    moved_at: u64,
    clean: u32,
    p11: Option<f32>,
    levels: Vec<LevelMeta>,
    s_floor: Option<f32>,
    peak_vram: u64,
    t0: Instant,
    depth: Option<DepthRead>,
    receiver_radius: Option<f32>,
    key_capture_pending: bool,
    orbit: Option<OrbitScene>,
}

impl Child {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os(CHILD_ENV)?);
        let req: Request = match std::fs::read(dir.join("request.json")).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
            Ok(r) => r,
            Err(e) => {
                println!("906 bestiary stage child: no request in {} ({e}); not a stage run", dir.display());
                return None;
            }
        };
        println!("906 bestiary stage child: {} levels at {:?} into {}", req.halves.len(), req.s, dir.display());
        let t0 = crate::PROCESS_T0.get().copied().unwrap_or_else(Instant::now);
        let orbit = match ChildOrbit::connect() {
            Ok(wire) => wire.map(OrbitScene::new),
            Err(e) => { eprintln!("906 Bestiary orbit connection: {e}"); return None; }
        };
        Some(Child { dir, req, level: 0, moved_at: 0, clean: 0, p11: None, levels: Vec::new(), s_floor: None, peak_vram: 0, t0, depth: None, receiver_radius: None, key_capture_pending: false, orbit })
    }

    /// Aim the initial load at the placed star before the floor windows are resident.
    pub fn prime_plan_camera(&mut self, root: &Path, cam: &mut FlyCamera, prev_eye: &mut [f32; 3], p11: f32) -> Result<(), Any> {
        if self.req.chaos {
            let (entity, visible, world) = crate::generated::plan_model_place(PENTAGRAM_LOD)?;
            let bytes = d2r_assets::gamefiles::read_under(&root.join(".local/extracted"), PENTAGRAM_LOD)?;
            let model = d2r_assets::model::read_model(&mut d2r_assets::gr2::Reader::new(&bytes)?)?;
            let (local, radius) = pentagram_centre(&model, visible).ok_or("stage child: pentagram centre or surface missing")?;
            self.req.s = std::array::from_fn(|i| (world[3][i] + (0..3).map(|j| f64::from(local[j]) * world[j][i]).sum::<f64>()) as f32);
            let _ = REFLECTION_ANCHOR.set(self.req.s);
            let horizontal_scale = (world[0][0].hypot(world[0][2])).min(world[2][0].hypot(world[2][2])) as f32;
            self.receiver_radius = Some(radius * horizontal_scale);
            println!("906 bestiary stage child: pentagram {entity} local {local:?} world {:?} placement {world:?}", self.req.s);
            *cam = self.camera(self.req.s, self.req.halves[0], p11);
            *prev_eye = cam.eye;
        }
        Ok(())
    }

    pub fn needs_lava(&self) -> bool {
        self.req.chaos && (self.p11.is_none() || self.orbit.is_some())
    }

    pub fn needs_key_off(&self) -> bool {
        self.key_capture_pending
    }

    pub fn orbiting(&self) -> bool { self.orbit.is_some() }

    pub fn orbit_disconnected(&self) -> bool { self.orbit.as_ref().is_some_and(|o| o.disconnected) }

    /// Apply the requested camera before the child computes its streaming demand.
    pub fn before_orbit_frame(&mut self, scene: &crate::scene::Scene, cam: &mut FlyCamera, prev_eye: &mut [f32; 3], p11: f32, n: u64) -> Result<bool, Any> {
        let Some(orbit) = self.orbit.as_mut() else { return Ok(true) };
        if let Some(copies) = orbit.copies.as_mut()
            && let Some((meta, read)) = copies.poll(&scene.dev.device, self.req.s)?
        {
            match read {
                OrbitPixels::Platform(pixels) => {
                    println!("906 Bestiary orbit scene generation {} yaw {:.1}° ready in {:.1} ms (tilt {:.2}°, platform retries {})", meta.request.generation, meta.request.camera.yaw.to_degrees(), orbit.started.elapsed().as_secs_f64() * 1000., meta.request.camera.tilt_deg, orbit.platform_retries);
                    orbit.wire.frames.try_send(OrbitFrame { meta, pixels }).map_err(|e| e.to_string())?;
                    orbit.request = None;
                }
                OrbitPixels::PlatformMissing(height) => {
                    if orbit.platform_retries == 0 {
                        println!("906 Bestiary orbit scene generation {} waiting for star platform: depth height {height:?}, expected {:.3} HD", meta.request.generation, self.req.s[1]);
                    }
                    orbit.platform_retries += 1;
                    self.clean = 0;
                }
            }
        }
        if orbit.request.is_none() {
            match orbit.wire.requests.try_recv() {
                Ok(r) if (0.5..=ORBIT_MAX_HALF).contains(&r.camera.half) && r.camera.yaw.is_finite()
                    && r.camera.focus.iter().all(|v| v.is_finite())
                    && (PREVIEW_TILT_DEG[0]..=PREVIEW_TILT_DEG[1]).contains(&r.camera.tilt_deg) => {
                    orbit.request = Some(r);
                    orbit.started = Instant::now();
                    orbit.platform_retries = 0;
                    self.moved_at = n;
                    self.clean = 0;
                    let camera = orbit_camera(self.req.s, r.camera, p11);
                    *cam = camera;
                    *prev_eye = cam.eye;
                }
                Ok(_) => return Err("invalid orbit camera request".into()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    orbit.disconnected = true;
                    return Ok(false);
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
            }
        }
        Ok(!self.orbit.as_ref().and_then(|o| o.copies.as_ref()).is_some_and(|c| c.pending.is_some()))
    }

    fn camera(&self, s: [f32; 3], half: f32, p11: f32) -> FlyCamera {
        let distance = half * p11;
        let forward = stage_forward();
        let target = level_target(s, half);
        let eye = std::array::from_fn(|i| target[i] - forward[i] * distance);
        FlyCamera { eye, yaw_deg: 0., pitch_deg: -self.req.pitch_deg }
    }

    fn place(&mut self, cam: &mut FlyCamera, prev_eye: &mut [f32; 3], n: u64) {
        let p11 = self.p11.unwrap_or(1.);
        *cam = self.camera(self.req.s, self.req.halves[self.level], p11);
        *prev_eye = cam.eye;
        self.moved_at = n;
        self.clean = 0;
    }

    /// After the scene frame of script frame `n` (rendered with `f`). True = every level written (stop the run).
    #[allow(clippy::too_many_arguments)]
    pub fn after_frame(&mut self, scene: &crate::scene::Scene, cam: &mut FlyCamera, prev_eye: &mut [f32; 3], f: &AuthoredFrame, n: u64, ready: bool, read_colour: &mut dyn FnMut() -> Result<Vec<u8>, Any>) -> Result<bool, Any> {
        if self.orbit.is_some() {
            self.capture_orbit(scene, f, n, ready)?;
            return Ok(false);
        }
        if let Some((used, _)) = scene.vram_usage() {
            self.peak_vram = self.peak_vram.max(used);
        }
        if self.key_capture_pending {
            let l = self.levels.last().ok_or("stage child: no lit endpoint")?;
            let key = l.key.as_ref().ok_or("stage child: no key endpoint name")?;
            let rgba = read_colour()?;
            write_png(&self.dir.join(&key.occluded_colour), &rgba, l.width, l.height)?;
            self.key_capture_pending = false;
            return self.advance(cam, prev_eye, n);
        }
        if self.p11.is_none() {
            if self.req.chaos && !ready {
                return Ok(false);
            }
            self.p11 = Some(f.projection[5]);
            self.place(cam, prev_eye, n);
            return Ok(false);
        }
        if n <= self.moved_at {
            return Ok(false);
        }
        self.clean = if ready { self.clean + 1 } else { 0 };
        let waited = n - self.moved_at;
        let settled = self.clean >= SETTLE_CLEAN && waited >= SETTLE_MIN;
        if !settled {
            if waited >= SETTLE_MAX {
                return Err(format!("stage child: level {} did not settle in {waited} frames", self.level).into());
            }
            return Ok(false);
        }
        let [w, h] = crate::ext(); // the display output's (and the depth's) size
        let rgba = read_colour()?;
        let (dev, queue) = (&scene.dev.device, &scene.dev.queue);
        let dr = self.depth.get_or_insert_with(|| DepthRead::new(dev));
        let depth = dr.read(dev, queue, scene.depth_view(), w, h)?;
        let k = self.level;
        let colour = format!("colour{k}.png");
        let depth_name = format!("depth{k}.r16");
        write_png(&self.dir.join(&colour), &rgba, w, h)?;
        let bytes: Vec<u8> = depth.iter().flat_map(|d| f16_bits(*d).to_le_bytes()).collect();
        std::fs::write(self.dir.join(&depth_name), bytes)?;
        if k + 1 == self.req.halves.len() {
            self.s_floor = floor_at(self.req.s, &f.view, &f.projection, w, h, |x, y| depth[(y * w + x) as usize]);
            if self.s_floor.is_none() {
                return Err("stage child: no floor depth at the stage point".into());
            }
        }
        println!("906 bestiary stage child: level {k} (half height {:.1} HD) written after {waited} frames ({:.1} s)", self.req.halves[k], self.t0.elapsed().as_secs_f64());
        let key = if let Some(receiver_radius) = self.receiver_radius {
            let direction = scene.bestiary_key()?;
            println!("906 bestiary stage child: level {k} key {direction:?}, platform receiver radius {receiver_radius:.3} HD");
            Some(StageKey { direction, occluded_colour: format!("key-off{k}.png"), receiver_radius })
        } else {
            None
        };
        self.key_capture_pending = key.is_some();
        self.levels.push(LevelMeta { half: self.req.halves[k], view: f.view, projection: f.projection, width: w, height: h, colour, depth: depth_name, key, frames_waited: waited, settled });
        if self.key_capture_pending {
            return Ok(false);
        }
        self.advance(cam, prev_eye, n)
    }

    fn capture_orbit(&mut self, scene: &crate::scene::Scene, f: &AuthoredFrame, n: u64, ready: bool) -> Result<(), Any> {
        let orbit = self.orbit.as_mut().ok_or("orbit scene")?;
        let request = orbit.request.ok_or("orbit request")?;
        let (device, queue) = (&scene.dev.device, &scene.dev.queue);
        if self.key_capture_pending {
            orbit.copies.as_mut().ok_or("orbit readback")?.capture_dark(device, queue, scene.bestiary_display())?;
            self.key_capture_pending = false;
            return Ok(());
        }
        if n - self.moved_at > ORBIT_SETTLE_MAX { return Err("orbit scene did not settle at the star platform".into()); }
        self.clean = if ready { self.clean + 1 } else { 0 };
        if self.clean < 2 { return Ok(()); }
        let [w, h] = crate::ext();
        let key = StageKey { direction: scene.bestiary_key()?, occluded_colour: String::new(), receiver_radius: self.receiver_radius.ok_or("platform receiver")? };
        let level = LevelMeta { half: request.camera.half, view: f.view, projection: f.projection, width: w, height: h, colour: String::new(), depth: String::new(), key: Some(key), frames_waited: n - self.moved_at, settled: true };
        let copies = orbit.copies.get_or_insert_with(|| OrbitRead::new(device, w, h));
        copies.capture_light(device, queue, scene.bestiary_display(), scene.depth_view(), OrbitMeta { request, level });
        self.key_capture_pending = true;
        Ok(())
    }

    /// Publish only complete lit/depth/key-off triples. Remaining cameras participate in framing so
    /// a smaller actor still selects its exact source level while that level is being prepared.
    fn publish_prefix(&self) -> Result<(), Any> {
        let mut levels = self.levels.clone();
        let first = &self.levels[0];
        for &half in &self.req.halves[self.level..] {
            let view = self.camera(self.req.s, half, first.projection[5]).view();
            levels.push(LevelMeta {
                half, view, projection: first.projection, width: first.width, height: first.height,
                colour: String::new(), depth: String::new(), key: None, frames_waited: 0, settled: false,
            });
        }
        let meta = Meta { request: self.req.clone(), levels, s_floor: self.s_floor,
            peak_vram_bytes: self.peak_vram, build_s: self.t0.elapsed().as_secs_f64() };
        let pending = self.dir.join("publishing.json");
        std::fs::write(&pending, serde_json::to_vec(&meta)?)?;
        std::fs::rename(pending, self.dir.join(format!("ready-{}.json", self.level)))?;
        Ok(())
    }

    fn advance(&mut self, cam: &mut FlyCamera, prev_eye: &mut [f32; 3], n: u64) -> Result<bool, Any> {
        self.level += 1;
        if self.req.chaos && self.level < self.req.halves.len() {
            self.publish_prefix()?;
        }
        if self.level == self.req.halves.len() {
            let meta = Meta { request: self.req.clone(), levels: std::mem::take(&mut self.levels), s_floor: self.s_floor, peak_vram_bytes: self.peak_vram, build_s: self.t0.elapsed().as_secs_f64() };
            std::fs::write(self.dir.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
            println!("906 bestiary stage child: done, floor at the stage point {:?}, peak VRAM {:.2} GB, {:.1} s", meta.s_floor, meta.peak_vram_bytes as f64 / 1e9, meta.build_s);
            return Ok(true);
        }
        self.place(cam, prev_eye, n);
        Ok(false)
    }
}

/// Floor height at `s`: the depth at its pixel, unprojected (reversed infinite: view depth = near / d).
pub fn floor_at(s: [f32; 3], view: &[f32; 16], proj: &[f32; 16], w: u32, h: u32, depth: impl Fn(u32, u32) -> f32) -> Option<f32> {
    let c = xform(s, &mul4(view, proj));
    if c[3] <= proj[14] {
        return None;
    }
    let (nx, ny) = (c[0] / c[3], c[1] / c[3]);
    let (px, py) = (((nx + 1.) * 0.5 * w as f32).floor(), ((1. - ny) * 0.5 * h as f32).floor());
    if px < 0. || py < 0. || px >= w as f32 || py >= h as f32 {
        return None;
    }
    let d = depth(px as u32, py as u32);
    if d <= 0. {
        return None;
    }
    let z = proj[14] / d;
    // pixel centre back to NDC
    let (cx, cy) = ((px + 0.5) / w as f32 * 2. - 1., 1. - (py + 0.5) / h as f32 * 2.);
    let pv = [cx * z / proj[0], cy * z / proj[5], z];
    Some(rigid_inverse_point(view, pv)[1])
}

fn orbit_platform(star: [f32; 3], level: &LevelMeta, depth: impl Fn(u32, u32) -> f32) -> Result<(), Option<f32>> {
    let height = floor_at(star, &level.view, &level.projection, level.width, level.height, depth);
    // Allow for the raster pixel centre and the depth of the layered star surface.
    if height.is_some_and(|y| (y - star[1]).abs() < 0.25) {
        Ok(())
    } else {
        Err(height)
    }
}

fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<(), Any> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header()?;
    // the display output's alpha is not coverage: written opaque
    let opaque: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    wr.write_image_data(&opaque)?;
    Ok(())
}

/// Scene depth (Depth32Float or Depth24Plus) to f32 through a load pass into R32Float, read back.
struct DepthRead {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

const DEPTH_READ_WGSL: &str = r#"
@group(0) @binding(0) var d: texture_depth_2d;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(q.x * 2.0 - 1.0, 1.0 - q.y * 2.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(d, vec2<i32>(p.xy), 0), 0.0, 0.0, 1.0);
}
"#;

impl DepthRead {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("bestiary stage depth read"), source: wgpu::ShaderSource::Wgsl(DEPTH_READ_WGSL.into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bestiary stage depth read"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("bestiary stage depth read"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bestiary stage depth read"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::R32Float, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        DepthRead { layout, pipeline }
    }

    fn record(&self, device: &wgpu::Device, e: &mut wgpu::CommandEncoder, depth: &wgpu::TextureView, target: &wgpu::TextureView) {
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("bestiary stage depth read"), layout: &self.layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) }] });
        {
            let mut pass = e.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bestiary stage depth read"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    fn read(&self, device: &wgpu::Device, queue: &wgpu::Queue, depth: &wgpu::TextureView, w: u32, h: u32) -> Result<Vec<f32>, Any> {
        let tex = depth_copy_target(device, w, h);
        let size = tex.size();
        let row = (w * 4).div_ceil(256) * 256;
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("bestiary stage depth readback"), size: row as u64 * h as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut e = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bestiary stage depth read") });
        self.record(device, &mut e, depth, &tex.create_view(&Default::default()));
        e.copy_texture_to_buffer(tex.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } }, size);
        queue.submit([e.finish()]);
        let (tx, rx) = mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        let t0 = Instant::now();
        loop {
            let _ = device.poll(wgpu::PollType::Poll);
            match rx.try_recv() {
                Ok(true) => break,
                Ok(false) => return Err("stage depth map failed".into()),
                Err(_) if t0.elapsed().as_secs() > 10 => return Err("stage depth readback timeout".into()),
                Err(_) => std::thread::yield_now(),
            }
        }
        let m = buf.slice(..).get_mapped_range()?;
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h as usize {
            let r = &m[y * row as usize..y * row as usize + w as usize * 4];
            out.extend(r.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        }
        Ok(out)
    }
}

fn depth_copy_target(device: &wgpu::Device, w: u32, h: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Bestiary stage depth copy"), size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, texture_binding_view_dimension: None, view_formats: &[],
    })
}

struct OrbitScene {
    wire: ChildOrbit,
    request: Option<OrbitRequest>,
    copies: Option<OrbitRead>,
    started: Instant,
    platform_retries: u32,
    disconnected: bool,
}

impl OrbitScene {
    fn new(wire: ChildOrbit) -> Self { Self { wire, request: None, copies: None, started: Instant::now(), platform_retries: 0, disconnected: false } }
}

enum OrbitPixels {
    Platform(LevelPixels),
    PlatformMissing(Option<f32>),
}

struct OrbitRead {
    depth: DepthRead,
    depth_copy: wgpu::Texture,
    depth_target: wgpu::TextureView,
    // All planes share one bounded reusable readback, mapped only after both scene frames were copied.
    buffer: wgpu::Buffer,
    plane_bytes: u64,
    lit: Option<OrbitMeta>,
    pending: Option<(OrbitMeta, mpsc::Receiver<bool>)>,
}

impl OrbitRead {
    fn new(device: &wgpu::Device, w: u32, h: u32) -> Self {
        assert_eq!(w * 4 % 256, 0);
        let plane_bytes = u64::from(w) * u64::from(h) * 4;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("Bestiary orbit planes"), size: 3 * plane_bytes, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let depth_copy = depth_copy_target(device, w, h);
        let depth_target = depth_copy.create_view(&Default::default());
        Self { depth: DepthRead::new(device), depth_copy, depth_target, buffer, plane_bytes, lit: None, pending: None }
    }

    fn copy(&self, e: &mut wgpu::CommandEncoder, tex: &wgpu::Texture, plane: u64) {
        e.copy_texture_to_buffer(tex.as_image_copy(), wgpu::TexelCopyBufferInfo {
            buffer: &self.buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: plane * self.plane_bytes, bytes_per_row: Some(tex.width() * 4), rows_per_image: Some(tex.height()) },
        }, tex.size());
    }

    fn capture_light(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, colour: &wgpu::Texture, depth: &wgpu::TextureView, meta: OrbitMeta) {
        let mut e = device.create_command_encoder(&Default::default());
        self.copy(&mut e, colour, 0);
        self.depth.record(device, &mut e, depth, &self.depth_target);
        self.copy(&mut e, &self.depth_copy, 1);
        queue.submit([e.finish()]);
        self.lit = Some(meta);
    }

    fn capture_dark(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, colour: &wgpu::Texture) -> Result<(), Any> {
        let lit = self.lit.take().ok_or("orbit key frame without lit frame")?;
        let mut e = device.create_command_encoder(&Default::default());
        self.copy(&mut e, colour, 2);
        queue.submit([e.finish()]);
        let (tx, rx) = mpsc::channel();
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r.is_ok()); });
        self.pending = Some((lit, rx));
        Ok(())
    }

    fn poll(&mut self, device: &wgpu::Device, star: [f32; 3]) -> Result<Option<(OrbitMeta, OrbitPixels)>, Any> {
        let Some((_, rx)) = &self.pending else { return Ok(None) };
        let _ = device.poll(wgpu::PollType::Poll)?;
        match rx.try_recv() {
            Ok(true) => {}
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            _ => return Err("orbit frame readback failed".into()),
        }
        let (meta, _) = self.pending.take().ok_or("orbit frame completion missing")?;
        let stride = self.plane_bytes as usize;
        let pixels = {
            let bytes = self.buffer.slice(..).get_mapped_range()?;
            let input_depth = &bytes[stride..2 * stride];
            let l = &meta.level;
            let platform = orbit_platform(star, l, |x, y| {
                let at = (y * l.width + x) as usize * 4;
                f32::from_le_bytes(input_depth[at..at + 4].try_into().unwrap())
            });
            // Check the geometry actually submitted. Lava can already be drawn while the platform is still binding.
            if let Err(height) = platform {
                OrbitPixels::PlatformMissing(height)
            } else {
                let depth = input_depth.chunks_exact(4).flat_map(|b| f16_bits(f32::from_le_bytes(b.try_into().unwrap())).to_le_bytes()).collect();
                OrbitPixels::Platform(LevelPixels { colour: bytes[..stride].to_vec(), depth, key_off: Some(bytes[2 * stride..].to_vec()), extent: (l.width, l.height) })
            }
        };
        self.buffer.unmap();
        Ok(Some((meta, pixels)))
    }
}

/// scene.rs hook (particle select): in the stage child, flame effects are not drawn (lava stays).
pub fn flames_off(s: &mp::ParticleStreamer, draws: &mut Vec<mp::ParticleDraw>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var(FLAMES_ENV).is_ok_and(|v| v.trim() == "0")) {
        return;
    }
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    draws.retain(|d| {
        let Some(i) = s.instances.get(&d.instance) else { return true };
        let drop = flame_effect(&i.key);
        if let Ok(mut seen) = SEEN.lock() {
            if !seen.iter().any(|k| k == &i.key) {
                seen.push(i.key.clone());
                println!("906 bestiary stage child: effect {} {}", i.key, if drop { "DROPPED (flame)" } else { "kept" });
            }
        }
        !drop
    });
}

/// HYPOTHESIS (host rule, no table names flames): an effect is a flame when its file name says fire, flame,
/// torch, brazier or candle, and not lava.
pub fn flame_effect(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let name = k.rsplit('/').next().unwrap_or(&k);
    !name.contains("lava") && ["fire", "flame", "torch", "brazier", "candle"].iter().any(|w| name.contains(w))
}

// ---------------------------------------------------------------------------------------------- parent side

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StageKind {
    Off,
    Camp,
    Chaos,
    Stone,
}

pub fn stage_override() -> Option<StageKind> {
    match std::env::var(STAGE_ENV).map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "0" || v == "off" => Some(StageKind::Off),
        Ok(v) if v == "camp" => Some(StageKind::Camp),
        Ok(v) if v == "chaos" => Some(StageKind::Chaos),
        Ok(v) if v == "stone" => Some(StageKind::Stone),
        _ => None,
    }
}

/// The crop of one ladder level for one framing.
#[derive(Clone, Copy, Debug)]
pub struct Crop {
    pub level: usize,
    /// Crop centre and half size in the level's NDC (equal aspect: stage and target are both 16:9).
    pub c: [f32; 2],
    pub half: f32,
    /// Target px per stage px (above 1 = the stage is sampled up).
    pub scale: f32,
}

impl Crop {
    /// The level's projection followed by the crop (row-vector).
    pub fn projection(&self, p: &[f32; 16]) -> [f32; 16] {
        let k = 1. / self.half;
        mul4(p, &[k, 0., 0., 0., 0., k, 0., 0., 0., 0., 1., 0., -self.c[0] * k, -self.c[1] * k, 0., 1.])
    }
    /// Stage texture range (u0, v0, u1, v1).
    pub fn uv(&self) -> [f32; 4] {
        [(self.c[0] - self.half + 1.) * 0.5, (1. - (self.c[1] + self.half)) * 0.5, (self.c[0] + self.half + 1.) * 0.5, (1. - (self.c[1] - self.half)) * 0.5]
    }
}

/// Frame horizontally on the full clip, including the equipped weapon. Centre vertically on its
/// reference pose, with extra room wherever the full clip would otherwise cross the border.
pub fn choose_crop(levels: &[LevelMeta], (envelope, reference): (&[[f32; 3]], &[[f32; 3]]), origin: [f32; 3], horizontal_anchor: Option<[f32; 3]>, min_world_half: f32, strip: f32, fill: f32, target_h: u32) -> Option<Crop> {
    for (k, l) in levels.iter().enumerate().rev() {
        let Some((lo, hi)) = projected_bounds(envelope, origin, &l.view, &l.projection) else {
            continue;
        };
        let Some((ref_lo, ref_hi)) = projected_bounds(reference, origin, &l.view, &l.projection) else {
            continue;
        };
        let cx = horizontal_anchor.map_or((lo[0] + hi[0]) * 0.5, |anchor| {
            let q = xform(anchor, &mul4(&l.view, &l.projection));
            q[0] / q[3]
        });
        let c = [cx, (ref_lo[1] + ref_hi[1]) * 0.5];
        let hx = (hi[0] - cx).max(cx - lo[0]) / strip.max(0.05);
        let hy = (ref_hi[1] - ref_lo[1]) * 0.5;
        let clip_y = (hi[1] - c[1]).max(c[1] - lo[1]);
        let half = (hx.max(hy).max(1e-3) / fill.max(0.05))
            .max(clip_y / 0.97).max(min_world_half / l.half);
        let crop = Crop { level: k, c, half, scale: target_h as f32 / (half * l.height as f32) };
        if c[0].abs() + half <= 1. && c[1].abs() + half <= 1. {
            return Some(crop);
        }
    }
    None
}

pub struct OrbitFit<'a> {
    pub envelope: &'a [[f32; 3]],
    pub origin: [f32; 3],
    pub stance: [f32; 3],
    pub focus: [f32; 3],
    pub strip: f32,
    pub fill: f32,
    pub target_h: u32,
    pub floor_only: bool,
}

#[derive(Clone, Copy)]
pub enum FocusCrop<'a> {
    #[cfg(test)]
    Head,
    Body(&'a [[f32; 3]]),
    /// The two-head midpoint is the orbit and lens anchor at every zoom.
    Pair,
}

impl OrbitFit<'_> {
    fn widths(&self, level: &LevelMeta, composition: FocusCrop<'_>, tilt_deg: f32, zoom: f32) -> Option<([f32; 2], f32, f32)> {
        let pose = OrbitCamera { half: level.half, focus: self.focus, ..Default::default() };
        let baseline = orbit_camera(self.stance, pose, level.projection[5]);
        let anchor = std::array::from_fn(|i| self.stance[i] + self.focus[i]);
        let centre_for = |view| {
            let pivot = project_point(anchor, view, &level.projection)?;
            match composition {
                #[cfg(test)]
                FocusCrop::Head => Some((pivot, pivot)),
                FocusCrop::Body(reference) => {
                    let body = projected_bounds(reference, self.origin, view, &level.projection)
                        .map_or(pivot, |(lo, hi)| [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5]);
                    Some((body, pivot))
                }
                FocusCrop::Pair => Some((pivot, pivot)),
            }
        };
        let half_for = |view, c: [f32; 2]| {
            let (lo, hi) = projected_bounds(self.envelope, self.origin, view, &level.projection)?;
            let horizontal = (hi[0] - c[0]).max(c[0] - lo[0]) / self.strip.max(0.05);
            let vertical = (hi[1] - c[1]).max(c[1] - lo[1]);
            Some((horizontal.max(vertical) / self.fill).max(0.01))
        };
        let (body, head) = centre_for(&level.view)?;
        let base_view = baseline.view();
        let (base_body, _) = centre_for(&base_view)?;
        let baseline_half = half_for(&base_view, base_body)?;
        let default_half = match composition {
            #[cfg(test)]
            FocusCrop::Head => baseline_half,
            _ => baseline_half.max(half_for(&level.view, body)?),
        };
        // Solo views move smoothly from the silhouette at 1x to the head
        // from 2x on. A stationary pair keeps one midpoint at every zoom.
        let t = zoom.log2().clamp(0., 1.);
        let t = t * t * (3. - 2. * t);
        let centre = std::array::from_fn(|i| body[i] + (head[i] - body[i]) * t);
        // Leave one source texel around the crop; at the top, all visible rays must point down.
        let mut cap = (1. - centre[0].abs() - 2. / level.width as f32)
            .min(1. - centre[1].abs() - 2. / level.height as f32);
        if self.floor_only {
            let down = (STAGE_PITCH_DEG + tilt_deg - FLOOR_RAY_MARGIN_DEG).to_radians().tan();
            cap = cap.min(level.projection[5] * down - centre[1] - 0.01);
        }
        (cap > 0.01).then_some((centre, default_half, cap))
    }

    pub fn crop(&self, level: &LevelMeta, composition: FocusCrop<'_>, tilt_deg: f32, zoom: f32) -> Option<Crop> {
        let (c, fitted, cap) = self.widths(level, composition, tilt_deg, zoom)?;
        let half = (fitted / zoom).min(cap);
        Some(Crop { level: 0, c, half, scale: self.target_h as f32 / (half * level.height as f32) })
    }

    pub(super) fn fits_crop(&self, level: &LevelMeta, composition: FocusCrop<'_>, tilt_deg: f32, zoom: f32) -> bool {
        self.widths(level, composition, tilt_deg, zoom)
            .is_some_and(|(_, fitted, cap)| fitted / zoom <= cap)
    }

    pub fn source_level(&self, levels: &[LevelMeta], composition: FocusCrop<'_>, min_zoom: f32) -> usize {
        levels.iter().rposition(|level| self.fits_crop(level, composition, PREVIEW_TILT_DEG[0], min_zoom)).unwrap_or(0)
    }

    /// The cached ladder stops at its widest image. A live capture can move
    /// farther back to fit the widest lens at the shallowest supported angle.
    /// Select that distance once for the envelope, independently of drag and zoom.
    pub fn orbit_half(&self, source: &LevelMeta, composition: FocusCrop<'_>, min_zoom: f32) -> f32 {
        let mut level = source.clone();
        loop {
            let pose = OrbitCamera { half: level.half, tilt_deg: PREVIEW_TILT_DEG[0],
                focus: self.focus, ..Default::default() };
            let wider = (level.half * std::f32::consts::SQRT_2).min(ORBIT_MAX_HALF);
            let fits = if matches!(composition, FocusCrop::Pair) {
                (0..8).all(|step| self.fits_pose(&mut level, composition, OrbitCamera {
                    yaw: step as f32 * std::f32::consts::TAU / 8., ..pose
                }, min_zoom))
            } else {
                self.fits_pose(&mut level, composition, pose, min_zoom)
            };
            if fits || !matches!(wider.partial_cmp(&level.half), Some(std::cmp::Ordering::Greater)) {
                return level.half;
            }
            level.half = wider;
        }
    }

    fn fits_pose(&self, level: &mut LevelMeta, composition: FocusCrop<'_>, pose: OrbitCamera, zoom: f32) -> bool {
        level.half = pose.half;
        let camera = orbit_camera(self.stance, pose, level.projection[5]);
        level.view = camera.view();
        camera.eye[1] > self.stance[1] && self.fits_crop(level, composition, pose.tilt_deg, zoom)
    }

    /// Approach the requested tilt only as far as the actor and real stage fit. The original camera remains valid.
    pub fn limit_tilt(&self, source: &LevelMeta, composition: FocusCrop<'_>, mut pose: OrbitCamera, zoom: f32) -> f32 {
        if pose.tilt_deg == 0. { return 0.; }
        let mut level = source.clone();
        let mut fits = |pose| self.fits_pose(&mut level, composition, pose, zoom);
        if fits(pose) { return pose.tilt_deg; }
        let direction = pose.tilt_deg.signum();
        let (mut safe, mut unsafe_tilt) = (0., pose.tilt_deg.abs());
        for _ in 0..6 {
            let sample = (safe + unsafe_tilt) * 0.5;
            pose.tilt_deg = direction * sample;
            if fits(pose) {
                safe = sample;
            } else {
                unsafe_tilt = sample;
            }
        }
        safe * direction
    }
}

enum State {
    Idle,
    Building { child: std::process::Child, t0: Instant, dir: PathBuf, tmp: PathBuf, last: Instant, intervals: Vec<f32>, prefix: Option<Arc<Meta>>, next: usize, last_check: Instant },
    Ready(Arc<Meta>, PathBuf),
    Failed(String),
}

/// What the view does this frame.
pub enum Status {
    Off,
    /// The page line while the backdrop is prepared.
    Wait(String),
    Failed,
    Ready(Arc<Meta>),
}

pub struct LevelGpu {
    pub level: usize,
    _colour: wgpu::Texture,
    pub colour_v: wgpu::TextureView,
    _depth: wgpu::Texture,
    pub depth_v: wgpu::TextureView,
    pub key_off_v: Option<wgpu::TextureView>,
}

pub(crate) struct LevelPixels {
    pub(crate) colour: Vec<u8>,
    pub(crate) depth: Vec<u8>,
    pub(crate) key_off: Option<Vec<u8>>,
    pub(crate) extent: (u32, u32),
}

pub struct Stage {
    kind: StageKind,
    state: State,
    key: Option<String>,
    gpu: Option<LevelGpu>,
    pending: Option<(usize, mpsc::Receiver<Result<LevelPixels, String>>)>,
    camp_s: Option<[f32; 3]>,
    said: Vec<String>,
}

impl Default for Stage {
    fn default() -> Self {
        Stage { kind: stage_override().unwrap_or(StageKind::Chaos), state: State::Idle, key: None, gpu: None, pending: None, camp_s: None, said: Vec::new() }
    }
}

impl Stage {
    fn say(&mut self, k: &str, line: String) {
        if !self.said.iter().any(|x| x == k) {
            self.said.push(k.to_string());
            println!("906 bestiary stage {line}");
        }
    }

    /// The level on the GPU (the last one loaded).
    pub fn gpu(&self) -> Option<&LevelGpu> {
        self.gpu.as_ref()
    }

    /// End the menu's backdrop session. A completed on-disk cache can be reused
    /// by the next session; an unfinished child may only write to its own directory.
    pub fn release(&mut self) {
        self.stop_child();
        self.gpu = None;
        self.pending = None;
        self.key = None;
        self.camp_s = None;
        self.said.clear();
    }

    fn stop_child(&mut self) {
        if let State::Building { mut child, tmp, .. } = std::mem::replace(&mut self.state, State::Idle) {
            let _ = std::fs::write(tmp.join("stop"), b"stop\n");
            std::thread::spawn(move || {
                if child.wait().is_ok()
                    && let (Ok(path), Some(parent)) = (tmp.canonicalize(), tmp.parent())
                    && let Ok(parent) = parent.canonicalize()
                    && path.parent() == Some(&parent)
                    && path.file_name() == tmp.file_name()
                {
                    let _ = std::fs::remove_dir_all(path);
                }
            });
        }
    }

    pub fn orbit_slot_available(&self) -> bool {
        !matches!(self.state, State::Building { .. })
    }

    /// Sample every parent frame, including frames that are loading a newly selected monster.
    pub fn tick(&mut self) {
        if let State::Building { last, intervals, .. } = &mut self.state {
            let now = Instant::now();
            intervals.push((now - *last).as_secs_f32() * 1e3);
            *last = now;
        }
    }

    /// Each frame while the view shows a monster. `focus` = the player's feet.
    pub fn step(&mut self, focus: [f32; 3], root: &Path) -> Status {
        let (level, s) = match self.kind {
            StageKind::Off | StageKind::Stone => {
                self.say("off", format!("off (black box; {STAGE_ENV}=camp: the camp test stand-in, =chaos: the Chaos Sanctuary star platform)"));
                return Status::Off;
            }
            // the star centre comes from the child's plan start: NaN here (not in the key)
            StageKind::Chaos => ("chaos-sanctuary".to_string(), [f32::NAN; 3]),
            StageKind::Camp => (arg("--level").unwrap_or_default(), *self.camp_s.get_or_insert(focus)),
        };
        let halves = level_halves();
        let key = self.key.get_or_insert_with(|| stage_key(&exe_build(), &game_build(), &level, s, &halves, STAGE_PITCH_DEG, STAGE_EXTENT)).clone();
        let dir = cache_root().join(&key);
        loop {
            match &mut self.state {
                State::Idle => {
                    if let Some(m) = read_meta(&dir) {
                        println!("906 bestiary stage: cache {} ({} levels, floor {:?}, built in {:.1} s, child peak VRAM {:.2} GB)", dir.display(), m.levels.len(), m.s_floor, m.build_s, m.peak_vram_bytes as f64 / 1e9);
                        self.state = State::Ready(Arc::new(m), dir.clone());
                        continue;
                    }
                    match spawn_child(&dir, &key, s, &halves, &level, root, None) {
                        Ok((child, tmp)) => {
                            println!("906 bestiary stage: building {} (child pid {}, idle priority, no window; {} levels at {:?}, {}x{})", dir.display(), child.id(), halves.len(), s, STAGE_EXTENT[0], STAGE_EXTENT[1]);
                            let now = Instant::now();
                            self.state = State::Building { child, t0: now, dir: dir.clone(), tmp, last: now, intervals: Vec::new(), prefix: None, next: 1, last_check: now };
                        }
                        Err(e) => self.state = State::Failed(format!("the stage build did not start ({e})")),
                    }
                }
                State::Building { child, t0, dir, tmp, intervals, prefix, next, last_check, .. } => {
                    match child.try_wait() {
                        Ok(None) => {
                            if self.kind == StageKind::Chaos && last_check.elapsed() >= std::time::Duration::from_millis(100) {
                                *last_check = Instant::now();
                                while let Ok(bytes) = std::fs::read(tmp.join(format!("ready-{next}.json"))) {
                                    let Ok(m) = serde_json::from_slice::<Meta>(&bytes) else { break };
                                    if m.request.key != key || m.levels.len() != halves.len() { break; }
                                    *prefix = Some(Arc::new(m));
                                    *next += 1;
                                }
                            }
                            if let Some(m) = prefix { return Status::Ready(m.clone()); }
                            return Status::Wait(format!("Preparing backdrop ({:.0} s)...", t0.elapsed().as_secs_f64()));
                        }
                        Ok(Some(code)) => {
                            let mut iv = std::mem::take(intervals);
                            iv.sort_by(|a, b| a.total_cmp(b));
                            let mean = iv.iter().sum::<f32>() / iv.len().max(1) as f32;
                            let p95 = iv.get(iv.len() * 95 / 100).copied().unwrap_or(0.);
                            let max = iv.last().copied().unwrap_or(0.);
                            println!("906 bestiary stage: child ended ({code}) after {:.1} s; parent frame interval while building: mean {mean:.1} ms, p95 {p95:.1} ms, max {max:.1} ms over {} frames", t0.elapsed().as_secs_f64(), iv.len());
                            let (dir, tmp) = (dir.clone(), tmp.clone());
                            if code.success() && read_meta(&tmp).is_some() {
                                if let Err(e) = publish_cache(&tmp, &dir) {
                                    self.state = State::Failed(format!("the stage cache was not stored ({e})"));
                                    continue;
                                }
                                self.state = State::Idle;
                            } else {
                                self.state = State::Failed(format!("the stage build failed ({code}; log {})", tmp.join("child.log").display()));
                            }
                        }
                        Err(e) => self.state = State::Failed(format!("the stage build is lost ({e})")),
                    }
                }
                State::Ready(m, _) => return Status::Ready(m.clone()),
                State::Failed(e) => {
                    let e = e.clone();
                    self.say("failed", e);
                    return Status::Failed;
                }
            }
        }
    }

    /// The level's textures (loaded off-thread on first use; None while loading).
    pub fn level_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, level: usize) -> Result<Option<&LevelGpu>, String> {
        let (m, dir, published) = match &self.state {
            State::Ready(m, dir) => (m, dir, None),
            State::Building { prefix: Some(m), tmp, dir, .. } => (m, tmp, Some(dir.clone())),
            _ => return Err("no stage".into()),
        };
        let entry = m.levels.get(level).ok_or("no such stage level")?;
        if !entry.settled { return Ok(None); }
        if self.gpu.as_ref().is_some_and(|g| g.level == level) {
            return Ok(self.gpu.as_ref());
        }
        if self.pending.as_ref().is_none_or(|p| p.0 != level) {
            let l = entry.clone();
            let dir = dir.clone();
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("bestiary stage level".into())
                .spawn(move || {
                    let result = read_level(&dir, &l).or_else(|err| match published {
                        Some(path) if path.is_dir() => read_level(&path, &l),
                        _ => Err(err),
                    });
                    let _ = tx.send(result);
                })
                .map_err(|e| e.to_string())?;
            self.pending = Some((level, rx));
        }
        let Some((_, rx)) = &self.pending else { return Ok(None) };
        match rx.try_recv() {
            Ok(Ok(pixels)) => {
                let t = Instant::now();
                let (w, h) = pixels.extent;
                self.gpu = Some(upload_level(device, queue, level, &pixels));
                self.pending = None;
                println!("906 bestiary stage: level {level} on the GPU ({w}x{h} colour + depth, upload {:.1} ms on the frame thread)", t.elapsed().as_secs_f64() * 1e3);
                Ok(self.gpu.as_ref())
            }
            Ok(Err(e)) => {
                self.pending = None;
                Err(e)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                Err("the stage level load stopped".into())
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.stop_child();
    }
}

/// All level data and final metadata are complete in `tmp`. A racing publisher wins intact.
/// Move an interrupted cache aside before retrying so readers never see a half-written level.
fn publish_cache(tmp: &Path, dir: &Path) -> std::io::Result<()> {
    match std::fs::rename(tmp, dir) {
        Ok(()) => return Ok(()),
        Err(error) if !dir.is_dir() => return Err(error),
        Err(_) => {}
    }
    if read_meta(dir).is_some() {
        let _ = std::fs::remove_dir_all(tmp);
        return Ok(());
    }

    let invalid = tmp.with_extension(format!("incomplete-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    if let Err(error) = std::fs::rename(dir, &invalid) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error);
        }
    }
    // If another builder filled the destination between our read and rename, prefer its complete cache.
    if read_meta(&invalid).is_some() {
        if let Err(error) = std::fs::rename(&invalid, dir) {
            if read_meta(dir).is_none() { return Err(error); }
        }
    }
    if let Err(error) = std::fs::rename(tmp, dir) {
        if read_meta(dir).is_none() {
            let _ = std::fs::rename(&invalid, dir);
            return Err(error);
        }
        let _ = std::fs::remove_dir_all(tmp);
    }
    let _ = std::fs::remove_dir_all(invalid);
    Ok(())
}

fn read_meta(dir: &Path) -> Option<Meta> {
    serde_json::from_slice(&std::fs::read(dir.join("meta.json")).ok()?).ok()
}

fn read_level(dir: &Path, l: &LevelMeta) -> Result<LevelPixels, String> {
    let read_colour = |name: &str| -> Result<Vec<u8>, String> {
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(dir.join(name)).map_err(|e| e.to_string())?));
        let mut r = dec.read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![0; r.output_buffer_size().ok_or("png size")?];
        let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
        buf.truncate(info.buffer_size());
        if info.width != l.width || info.height != l.height || info.color_type != png::ColorType::Rgba {
            return Err(format!("stage colour {name}: {}x{} {:?}, expected {}x{} RGBA", info.width, info.height, info.color_type, l.width, l.height));
        }
        Ok(buf)
    };
    let depth = std::fs::read(dir.join(&l.depth)).map_err(|e| e.to_string())?;
    if depth.len() != (l.width * l.height * 2) as usize {
        return Err(format!("stage depth {}: {} bytes", l.depth, depth.len()));
    }
    Ok(LevelPixels { colour: read_colour(&l.colour)?, depth, key_off: l.key.as_ref().map(|key| read_colour(&key.occluded_colour)).transpose()?, extent: (l.width, l.height) })
}

pub(crate) fn upload_level(device: &wgpu::Device, queue: &wgpu::Queue, level: usize, pixels: &LevelPixels) -> LevelGpu {
    let (w, h) = pixels.extent;
    let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    let tex = |label: &'static str, format: wgpu::TextureFormat| device.create_texture(&wgpu::TextureDescriptor { label: Some(label), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, texture_binding_view_dimension: None, view_formats: &[] });
    // the display output bytes are display encoded: an sRGB texture samples them linear, as the monster's
    // tone-mapped colour before the target's encoding
    let c = tex("bestiary stage colour", wgpu::TextureFormat::Rgba8UnormSrgb);
    let upload_colour = |t: &wgpu::Texture, rows: &[u8]| queue.write_texture(t.as_image_copy(), rows, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) }, size);
    upload_colour(&c, &pixels.colour);
    let d = tex("bestiary stage depth", wgpu::TextureFormat::R16Float);
    queue.write_texture(d.as_image_copy(), &pixels.depth, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 2), rows_per_image: Some(h) }, size);
    let key_off_v = pixels.key_off.as_ref().map(|rows| {
        let t = tex("bestiary stage key off", wgpu::TextureFormat::Rgba8UnormSrgb);
        upload_colour(&t, rows);
        t.create_view(&Default::default())
    });
    LevelGpu { level, colour_v: c.create_view(&Default::default()), _colour: c, depth_v: d.create_view(&Default::default()), _depth: d, key_off_v }
}

/// A flag's value from this process's command line.
fn arg(flag: &str) -> Option<String> {
    let v: Vec<String> = std::env::args().collect();
    v.iter().position(|a| a == flag).and_then(|i| v.get(i + 1).cloned())
        .or_else(|| HOST.lock().ok()?.args.iter().find(|(f, _)| f == flag).map(|(_, x)| x.clone()))
}

/// A host program that runs the stage child itself (d2r-client's Bestiary page).
struct Host {
    /// The host's stage child verb, the child's first argument (before the viewer's arguments).
    verb: Option<&'static str>,
    /// The host's `--seed` / `--level` of its open world (the camp stage), when its own arguments carry none.
    args: Vec<(String, String)>,
}

static HOST: std::sync::Mutex<Host> = std::sync::Mutex::new(Host { verb: None, args: Vec::new() });

/// The child runs `current_exe() <verb> <the viewer's child arguments>`.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn host_verb(verb: &'static str) {
    if let Ok(mut h) = HOST.lock() {
        h.verb = Some(verb);
    }
}

/// The open world's `--seed` / `--level` (camp stage); the process arguments win.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn host_world(seed: u32, level: &str) {
    if let Ok(mut h) = HOST.lock() {
        h.args = vec![("--seed".into(), seed.to_string()), ("--level".into(), level.to_string())];
    }
}

fn child_directory(dir: &Path) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    loop {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.with_extension(format!("building{}-{serial}", std::process::id()));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn spawn_child(dir: &Path, key: &str, s: [f32; 3], halves: &[f32], level: &str, root: &Path, orbit: Option<std::net::SocketAddr>) -> Result<(std::process::Child, PathBuf), Any> {
    let tmp = child_directory(dir)?;
    let chaos = level == "chaos-sanctuary";
    // A Chaos request carries a finite placeholder until the child resolves the pentagram placement.
    let s = if chaos { [0.; 3] } else { s };
    let extent = if orbit.is_some() { orbit::EXTENT } else { STAGE_EXTENT };
    let max_frames = if orbit.is_some() { 360_000 } else { CHILD_MAX_FRAMES };
    let req = Request { key: key.to_string(), chaos, s, halves: halves.to_vec(), pitch_deg: STAGE_PITCH_DEG, extent, level: level.to_string() };
    std::fs::write(tmp.join("request.json"), serde_json::to_vec_pretty(&req)?)?;
    // a still script (the child moves its camera itself); the start pose is the widest level's
    let f = stage_forward();
    let d = halves[0] / (15f32.to_radians().tan());
    let t = level_target(s, halves[0]);
    let eye = [t[0] - f[0] * d, t[1] - f[1] * d, t[2] - f[2] * d];
    let script = serde_json::json!({"name": "bestiary-stage", "fps": 60, "start": {"eye": eye, "yaw_deg": 0.0, "pitch_deg": -STAGE_PITCH_DEG}, "segments": [{"frames": max_frames, "keys": "", "label": "Bestiary stage child"}]});
    std::fs::write(tmp.join("script.json"), serde_json::to_vec_pretty(&script)?)?;
    let log = std::fs::File::create(tmp.join("child.log"))?;
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    if let Some(verb) = HOST.lock().ok().and_then(|h| h.verb) {
        cmd.arg(verb);
    }
    cmd.arg("--output").arg(tmp.join("run")).arg("--root").arg(root);
    cmd.args(["--no-capture", "--mode", "headless", "--window", "hidden", "--dump-every", "0", "--nr", "off", "--no-vignette"]);
    // The closest stage cameras sit just above the floor, inside the ordinary near plane.
    cmd.args(["--fly-near", "0.1"]);
    cmd.arg("--extent").arg(format!("{}x{}", extent[0], extent[1]));
    cmd.arg("--script").arg(tmp.join("script.json")).arg("--max-frames").arg(max_frames.to_string());
    if chaos {
        // rof: the flag supplies the level and its seed.
        cmd.args(["--start-map", "chaos-sanctuary"]);
    } else {
        for flag in ["--seed", "--level"] {
            if let Some(x) = arg(flag) {
                cmd.arg(flag).arg(x);
            }
        }
    }
    // Each child belongs to one menu session and has its own graceful stop.
    cmd.arg("--stop-file").arg(tmp.join("stop"));
    if let Some(address) = orbit {
        cmd.env(orbit::ORBIT_ENV, address.to_string());
    }
    for k in ["D2R_UI_WIDGET_SCRIPT", "D2R_BESTIARY_SCRIPT", "D2R_AUDIO_CAPTURE", STAGE_ENV] {
        cmd.env_remove(k);
    }
    // The parent already starts the shader-cache warm-up. The child can translate misses on demand.
    cmd.env(CHILD_ENV, &tmp).env(FLAMES_ENV, "0").env("D2R_MONSTERS", "0").env("D2R_PRETRANS_WARM", "0");
    cmd.stdout(log.try_clone()?).stderr(log).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(IDLE_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }
    Ok((cmd.spawn()?, tmp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bestiary_orbit_readback_requires_depth_at_the_star_height() {
        let star = [598.3758, 8.949819, 596.12854];
        let mut source = level(9.4, 35.08);
        for yaw in [0., 84.88_f32.to_radians(), 157.64_f32.to_radians(), 5.2] {
            let camera = OrbitCamera { yaw, half: source.half, tilt_deg: -3., focus: [0.4, 4., 0.2] };
            source.view = orbit_camera(star, camera, source.projection[5]).view();
            let d = source.projection[14] / xform(star, &source.view)[2];
            assert!(orbit_platform(star, &source, |_, _| d).is_ok());
            assert!(orbit_platform(star, &source, |_, _| d * 0.5).is_err());
            assert_eq!(orbit_platform(star, &source, |_, _| 0.), Err(None));
        }
    }

    #[test]
    fn tilt_keeps_the_head_height_anchor_at_the_same_projection_and_depth() {
        let floor = [598.3758, 8.949819, 596.12854];
        let p11 = 1. / 15f32.to_radians().tan();
        for (half, height) in [(2.3, 1.8), (6.6, 4.1), (18.8, 18.)] {
            let focus = [0.24, height, 0.38];
            let head = std::array::from_fn(|i| floor[i] + focus[i]);
            let neutral = orbit_camera(floor, OrbitCamera { half, focus, ..Default::default() }, p11);
            for yaw in [0., 1.2, 3.4, 6.1] {
                let pose = OrbitCamera { yaw, half, tilt_deg: 0., focus };
                for tilt_deg in [-3., 1.5, 3.] {
                    let moved = orbit_camera(floor, OrbitCamera { tilt_deg, ..pose }, p11);
                    let a = xform(head, &neutral.view());
                    let b = xform(head, &moved.view());
                    assert!((0..3).all(|i| (a[i] - b[i]).abs() < 0.0003), "{a:?} -> {b:?}");
                    assert_eq!(moved.right()[1], 0.);
                    assert!(moved.eye[1] > floor[1]);
                }
            }
        }
    }

    #[test]
    fn bestiary_live_capture_can_exceed_the_cached_ladder_for_wide_shallow_orbit() {
        // Match the packaged Chaos child's sixty-degree source lens.
        let p11 = 1. / 30f32.to_radians().tan();
        let levels: Vec<_> = level_halves().into_iter().map(|half| level(half, half * p11)).collect();
        let focus = [0.45, 6.17, -0.80];
        let envelope = [[-13., 0., -13.], [13., 10., 13.], [13., 0., -13.], [-13., 10., 13.]];
        let fit = OrbitFit { envelope: &envelope, origin: [0.; 3], stance: [0.; 3], focus,
            strip: 0.444, fill: 0.82, target_h: 600, floor_only: true };
        let source = &levels[fit.source_level(&levels, FocusCrop::Head, 0.72)];
        let mut pose = OrbitCamera { yaw: 2.473591, half: source.half, tilt_deg: -5., focus };
        assert_ne!(fit.limit_tilt(source, FocusCrop::Head, pose, 0.72), pose.tilt_deg);
        pose.half = fit.orbit_half(source, FocusCrop::Head, 0.72);
        assert!(pose.half > source.half);
        for tilt_deg in [-5., -1.04, 0., 72.] {
            pose.tilt_deg = tilt_deg;
            assert_eq!(fit.limit_tilt(source, FocusCrop::Head, pose, 0.72), pose.tilt_deg);
            let capture = LevelMeta { half: pose.half, view: orbit_camera(fit.stance, pose, p11).view(), ..source.clone() };
            let (centre, fitted, cap) = fit.widths(&capture, FocusCrop::Head, tilt_deg, 0.72).unwrap();
            assert!(fitted / 0.72 <= cap);
            let crop = fit.crop(&capture, FocusCrop::Head, tilt_deg, 0.72).unwrap();
            assert_eq!(crop.half, fitted / 0.72);
            assert!((centre[1] + crop.half) / p11
                < (STAGE_PITCH_DEG + tilt_deg - FLOOR_RAY_MARGIN_DEG).to_radians().tan());
        }
    }

    #[test]
    fn bestiary_focus_stays_centred_at_zoom_and_tilt_limits() {
        let p11 = 1. / 15f32.to_radians().tan();
        let levels: Vec<_> = level_halves().into_iter().map(|half| level(half, half * p11)).collect();
        for (height, strip) in [(2., 0.25), (4., 0.45), (14., 0.8)] {
            let focus = [0.25, height * 0.8, 0.6];
            let envelope = [[-1., 0., -1.], [1., height, 1.], [1., 0., 1.], [-1., height, -1.]];
            let fit = OrbitFit { envelope: &envelope, origin: [0.; 3], stance: [0.; 3], focus,
                strip, fill: 0.82, target_h: 800, floor_only: true };
            let source = &levels[fit.source_level(&levels, FocusCrop::Head, 0.72)];
            for (yaw, tilt_deg) in [(0., -3.), (1.8, 3.), (4.8, -3.)] {
                for zoom in [0.72, 1., 1.75, 16.] {
                    let mut pose = OrbitCamera { yaw, half: source.half, focus, tilt_deg };
                    pose.tilt_deg = fit.limit_tilt(source, FocusCrop::Head, pose, zoom);
                    let oriented = LevelMeta { view: orbit_camera([0.; 3], pose, p11).view(), ..source.clone() };
                    let crop = fit.crop(&oriented, FocusCrop::Head, pose.tilt_deg, zoom).unwrap();
                    let [x, y] = project_point(focus, &oriented.view, &crop.projection(&oriented.projection)).unwrap();
                    assert!(x.abs().max(y.abs()) < 1e-5, "{x}, {y}");
                    assert!(crop.uv().iter().all(|x| (0. ..=1.).contains(x)));
                    assert!((crop.c[1] + crop.half) / p11
                        < (STAGE_PITCH_DEG + pose.tilt_deg - FLOOR_RAY_MARGIN_DEG).to_radians().tan());
                }
            }
        }
    }

    fn level(half: f32, eye_d: f32) -> LevelMeta {
        let f = stage_forward();
        let t = level_target([0., 0., 0.], half);
        let eye = [t[0] - f[0] * eye_d, t[1] - f[1] * eye_d, t[2] - f[2] * eye_d];
        let view = d2r_render::map_viewer::look_to_original(eye, f);
        let p11 = eye_d / half;
        let projection = [p11 / (16. / 9.), 0., 0., 0., 0., p11, 0., 0., 0., 0., 0., 1., 0., 0., 0.1, 0.];
        LevelMeta { half, view, projection, width: 3840, height: 2160, colour: String::new(), depth: String::new(), key: None, frames_waited: 0, settled: true }
    }

    #[test]
    fn publish_replaces_an_incomplete_cache_and_keeps_a_complete_peer() {
        let root = std::env::temp_dir().join(format!("stage-publish-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("stage");
        let tmp = root.join("private");
        let meta = Meta {
            request: Request { key: "test".into(), chaos: false, s: [0.; 3], halves: vec![1.],
                pitch_deg: STAGE_PITCH_DEG, extent: STAGE_EXTENT, level: "test".into() },
            levels: vec![level(1., 10.)], s_floor: Some(0.), build_s: 1., peak_vram_bytes: 0,
        };
        for name in ["winner", "other"] {
            std::fs::create_dir(&tmp).unwrap();
            std::fs::write(tmp.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
            std::fs::write(tmp.join("owner"), name).unwrap();
            if name == "winner" {
                std::fs::create_dir(&destination).unwrap();
                std::fs::write(destination.join("meta.json"), "interrupted").unwrap();
            }
            publish_cache(&tmp, &destination).unwrap();
            assert_eq!(std::fs::read_to_string(destination.join("owner")).unwrap(), "winner");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn half_floats_round_trip() {
        for x in [0.001f32, 0.0123, 0.25, 1.0, 3.5e-5] {
            let y = f16_value(f16_bits(x));
            assert!((y - x).abs() <= x * 1e-3, "{x} -> {y}");
        }
        assert_eq!(f16_bits(0.), 0);
    }

    #[test]
    fn the_ladder_has_one_wider_level_before_the_original_view() {
        let h = level_halves();
        assert_eq!(h.len(), STAGE_LEVELS);
        assert!((h[0] - stage_h0() * 2f32.sqrt()).abs() < 1e-4);
        assert!((h[1] - stage_h0()).abs() < 1e-4);
        assert!((h[3] - h[1] * 0.5).abs() < 1e-3);
        // the original view: 885 HD away, 3.44 degrees: about 26.5 HD half height
        assert!(h[1] > 20. && h[1] < 30., "{}", h[1]);
    }

    #[test]
    fn the_closest_level_that_holds_the_bounds_wins() {
        let levels: Vec<_> = level_halves().iter().map(|&hf| level(hf, 100.)).collect();
        // a unit 6 HD tall at the stage point
        let pts = [[-1.5, 0., -1.5], [1.5, 0., -1.5], [0., 6., 1.5]];
        let c = choose_crop(&levels, (&pts, &pts), [0.; 3], None, 0., 0.45, 0.82, 1200).unwrap();
        assert!(c.half <= 1. && c.c[1].abs() + c.half <= 1.);
        assert!(c.half > 0.5, "{c:?}");
        assert!(c.scale < 1., "{c:?}");
        // the cropped projection maps the bounds' centre near the crop centre
        let l = &levels[c.level];
        let proj = c.projection(&l.projection);
        let m = mul4(&l.view, &proj);
        let q = xform([0., 3., 0.], &m);
        assert!((q[1] / q[3]).abs() < 0.3, "{:?}", q);
        let (cx, cy, fill, _) = projected_fill(&pts, [0.; 3], &l.view, &proj, 0.45).unwrap();
        assert!(cx.abs() < 1e-5 && cy.abs() < 1e-5 && (fill - 0.82).abs() < 1e-5);
        let uv = c.uv();
        assert!(uv[0] < uv[2] && uv[1] < uv[3]);
        assert!(choose_crop(&levels, (&pts, &pts), [200., 0., 0.], None, 0., 0.45, 0.82, 1200).is_none());
    }

    #[test]
    fn the_floor_comes_back_from_the_depth() {
        let l = level(10., 50.);
        let (w, h) = (l.width, l.height);
        // a flat floor at y = 0: per pixel depth = near / view z of the ray's hit
        let inv = |px: u32, py: u32| -> f32 {
            let (cx, cy) = ((px as f32 + 0.5) / w as f32 * 2. - 1., 1. - (py as f32 + 0.5) / h as f32 * 2.);
            // ray in view space through the pixel at z = 1, hit y_world = 0
            let p1 = rigid_inverse_point(&l.view, [cx / l.projection[0], cy / l.projection[5], 1.]);
            let p0 = rigid_inverse_point(&l.view, [0., 0., 0.]);
            let t = -p0[1] / (p1[1] - p0[1]);
            l.projection[14] / t
        };
        let y = floor_at([0., 0., 0.], &l.view, &l.projection, w, h, inv).unwrap();
        assert!(y.abs() < 1e-2, "{y}");
    }

    #[test]
    fn orbit_crops_keep_the_fixed_contact_and_share_scale() {
        let levels = [level(20., 50.)];
        let weapon_sweep = [[-3., 1., 0.], [1., 4., 0.], [0., 0., 0.]];
        let stance = [0.; 3];
        let fixed = choose_crop(&levels, (&weapon_sweep, &weapon_sweep), stance,
            Some(stance), 0., 0.45, 0.82, 600).unwrap();
        let rotating = choose_crop(&levels, (&weapon_sweep, &weapon_sweep), stance,
            None, fixed.half * levels[0].half, 0.45, 0.82, 600).unwrap();
        let vp = |crop: Crop| mul4(&levels[0].view, &crop.projection(&levels[0].projection));
        let contact = xform(stance, &vp(fixed));
        assert!((contact[0] / contact[3]).abs() < 1e-5);
        assert!((fixed.half - rotating.half).abs() < 1e-6);
        let left = xform(weapon_sweep[0], &vp(rotating));
        let right = xform(weapon_sweep[1], &vp(rotating));
        assert!((left[0] / left[3] + right[0] / right[3]).abs() < 1e-5);
    }

    #[test]
    fn flames_by_name() {
        assert!(flame_effect("data/hd/vfx/particles/objects/x/fx_torch_01.particles"));
        assert!(!flame_effect("data/hd/vfx/particles/env/act4/fx_lava_fire.particles"));
        assert!(!flame_effect("data/hd/vfx/particles/env/act1/outdoors/fx_fogbase.particles"));
    }

    #[test]
    fn the_key_changes_with_its_inputs() {
        let h = level_halves();
        let a = stage_key("1:2", "b", "l", [0., 0., 0.], &h, 12., [3840, 2160]);
        assert_eq!(a, stage_key("1:2", "b", "l", [0.1, 0., 0.], &h, 12., [3840, 2160]));
        assert_ne!(a, stage_key("1:3", "b", "l", [0., 0., 0.], &h, 12., [3840, 2160]));
        assert_ne!(a, stage_key("1:2", "c", "l", [0., 0., 0.], &h, 12., [3840, 2160]));
        assert_ne!(a, stage_key("1:2", "b", "l", [5., 0., 0.], &h, 12., [3840, 2160]));
    }
}
