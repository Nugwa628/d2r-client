//! Headless frame-thread timing of the world frame (`d2r-client frame-bench`, a test driver).
//!
//! Opens `WorldScene` as the window does (no realm join; the client generates the same seed), steps it with a
//! fixed 1/30 s and runs two scripted phases after a warm-up:
//! - `walk`: the hero runs from the plan start toward the centre of the Blood Moor rectangle, the camera follows;
//! - `cast`: a monster group stands ahead of the hero and the hero casts a skill rotation into it.
//!
//! Per frame it records the wall time of the world frame and the frame thread's CPU time (thread cycles), and the
//! process CPU time per phase. Every `--dump-every` frames of a phase it saves the presented frame as a lossless PNG
//! (the frame after a dump is flagged, it pays the read-back). Two builds run with the same arguments give the same
//! script, so their dumps compare frame by frame. `D2R_FRAME_TRACE=<csv>` adds the engine's per-phase splits and
//! GPU timestamps. For capture verification only, `D2R_BENCH_UNIT_CLOCK=1` also clocks units from the
//! fixed-step world. Leave it unset for cold performance runs.
//!
//!     d2r-client frame-bench --out <dir> [--seed 518106277] [--level 1] [--extent 1920x1080] [--warm 90]
//!         [--walk 360] [--cast 450] [--dump-every 30] [--speed 8] [--cast-every 12] [--rotation 47,38,47,39,44]
//!         [--group fallen1*8,fallenshaman1*2,zombie1*4,quillrat1*2]
//!         [--class 1] [--town 0] [--cast-seconds 0] [--corpses 0] [--mem-every 90] [--kinds-at-arrival]
//!
//! cast-stability 1212 additions:
//! - `--class N` (classic class 0 Amazon .. 6 Assassin): the local hero's class. Every class but the Sorceress is drawn
//!   by the other player path with an empty worn list (`set_local_worn`), as the window does for a confirmed hero.
//! - `--rotation heavy`: the class's heavy skills ([`heavy_rotation`]).
//! - `--town N`: N frames casting the rotation at the town start before the walk (phase `town`, no monsters).
//! - `--cast-seconds S`: the cast phase runs for S wall seconds instead of `--cast` frames (the memory soak).
//! - `--corpses N`: N dead units (mode DD) in front of the group (Corpse Explosion targets).
//! - Per frame: the host frame number (joins `D2R_FRAME_TRACE`), the skill cast that frame and whether it was the
//!   skill's first cast in the run. Per phase: p99.9 and the frames over 16.7 / 33.3 ms, the whole host's CPU load
//!   beside this process's (other processes' load, `GetSystemTimes`).
//! - Every `--mem-every` frames (between frames, untimed): working set, private bytes, the process's local video
//!   memory (`vram_tracking`, DXGI) and the wgpu allocator totals, in `<out>/memory.csv`.
//!
//! mem-footprint 1212: `--census ready,town,walk,settle,end` writes a memory census (`memcensus`) at each named
//! point, between frames: `ready` (camp, the loading screen would end), `town` (after the town casts), `walk` (Blood
//! Moor, before the group), `settle` (the group drawn), `end` (after the cast phase). With `D2R_HEAPCENSUS=1` the
//! census adds the live heap by call stack.
//!
//! Monster kinds follow the connected client's world open (`presentation/window/world_host.rs` `open_host`): the
//! renderer is installed without kinds and every monster kind of the plan levels (`world_feed::supply_plan_kinds`, from the
//! installed levels.txt) is queued on the kind loader, which warms each kind (textures, key-4 meshes, fur) on its own
//! thread before the frame adopts it, with the client's bank ring units (`DRAW_UNITS_MAX`).
//! `D2R_CLIENT_KIND_PRELOAD=0` turns the preload off, as in the client. The
//! bench waits until no queued kind is still loading before the warm phase, so every run starts the warm phase with
//! the same kinds adopted (the client's loading screen does not wait for them). A group kind outside the plan loads on
//! demand when its units arrive, as in the client. `--kinds-at-arrival`: the former bench order instead, the group's
//! kinds installed at the cast phase, one frame before the first cast (no client path does this).
//!
//! Output: `<out>/frames.csv`, `<out>/memory.csv`, `<out>/summary.json`, `<out>/<phase>-<frame>.png`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use d2r_render::locomotion::{HeroMotion, Locomotion as L};
use d2r_render::map_cows::KindState;
use d2r_render::world_frame::{LocalHero, PlayerCast, WorldFrameHost, WorldKind, WorldOpenOptions, WorldUnit, WorldUnitCommand};
use d2r_render::world_host::client::WorldScene;

const DT: f32 = 1. / 30.;
/// The units per frame the monster renderer's bank ring is sized for with `--kinds-at-arrival` (times the most banks
/// per unit of the installed kinds). The client path uses the client's `DRAW_UNITS_MAX`.
const MONSTER_RING: u32 = 64;
const HD_PER_SUBTILE: f32 = 2.0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn GetCurrentProcess() -> *mut c_void;
    fn QueryThreadCycleTime(thread: *mut c_void, cycles: *mut u64) -> i32;
    fn GetProcessTimes(process: *mut c_void, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut MemoryCounters, cb: u32) -> i32;
}

/// `PROCESS_MEMORY_COUNTERS_EX`.
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_non_paged: usize,
    quota_non_paged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

/// (working set, peak working set, private bytes) of this process.
fn process_memory() -> (u64, u64, u64) {
    let mut c = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    // SAFETY: the pseudo handle of this process and a counters struct of the size passed.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } == 0 {
        return (0, 0, 0);
    }
    (c.working_set as u64, c.peak_working_set as u64, c.private as u64)
}

/// (busy, total) time of the whole host in 100 ns units, summed over the logical processors.
fn system_cpu() -> (u64, u64) {
    let (mut i, mut k, mut u) = (0u64, 0u64, 0u64);
    // SAFETY: three valid out pointers (FILETIME read as u64).
    unsafe { GetSystemTimes(&mut i, &mut k, &mut u) };
    // The kernel time includes the idle time.
    (k + u - i, k + u)
}

fn thread_cycles() -> u64 {
    let mut c = 0u64;
    // SAFETY: the pseudo handle of the calling thread and a valid out pointer.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

/// User + kernel time of the whole process, in 100 ns units.
fn process_cpu() -> u64 {
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the pseudo handle of this process; FILETIME is two little-endian u32 words, read as one u64.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    k + u
}

/// Thread cycles per microsecond, from a short busy loop on this thread.
fn cycles_per_us() -> f64 {
    let (t0, c0) = (Instant::now(), thread_cycles());
    let mut x = 0u64;
    while t0.elapsed() < Duration::from_millis(200) {
        x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
    }
    let (c1, us) = (thread_cycles(), t0.elapsed().as_secs_f64() * 1e6);
    (c1 - c0) as f64 / us
}

struct Args {
    root: PathBuf,
    out: PathBuf,
    seed: u32,
    level: String,
    extent: [u32; 2],
    warm: u32,
    walk: u32,
    cast: u32,
    dump_every: u32,
    speed: f32,
    cast_every: u32,
    rotation: Vec<u32>,
    group: Vec<(String, u32)>,
    profile: Option<PathBuf>,
    load_frames: u32,
    class: u8,
    town: u32,
    cast_seconds: f64,
    corpses: u32,
    mem_every: u32,
    census: Vec<String>,
    /// The group's kinds installed at the cast phase instead of the client's plan-kind preload at the open.
    kinds_at_arrival: bool,
}

/// cast-stability 1212: the heavy skills of each class (skills.txt ids), cast in turn by `--rotation heavy`.
pub fn heavy_rotation(class: u8) -> Vec<u32> {
    match class {
        0 => vec![35, 12],             // Lightning Fury, Multiple Shot
        1 => vec![59, 56, 62, 64, 53], // Blizzard, Meteor, Hydra, Frozen Orb, Chain Lightning
        2 => vec![74, 84],             // Corpse Explosion, Bone Spear
        3 => vec![112, 121],           // Blessed Hammer, Fist of the Heavens
        4 => vec![151, 154],           // Whirlwind, War Cry
        5 => vec![234, 249, 250],      // Fissure, Armageddon, Hurricane
        6 => vec![271, 276, 262, 251], // Lightning Sentry, Death Sentry, Wake of Fire, Fire Blast (traps)
        _ => vec![47, 38, 47, 39, 44],
    }
}

fn args(list: &[String]) -> Result<Args, String> {
    let mut a = Args {
        root: std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from),
        out: PathBuf::new(),
        seed: 518_106_277,
        level: "1".into(),
        extent: [1920, 1080],
        warm: 90,
        walk: 360,
        cast: 450,
        dump_every: 30,
        speed: 8.0,
        cast_every: 12,
        rotation: vec![47, 38, 47, 39, 44],
        group: vec![("fallen1".into(), 8), ("fallenshaman1".into(), 2), ("zombie1".into(), 4), ("quillrat1".into(), 2)],
        profile: None,
        load_frames: 400,
        class: 1,
        town: 0,
        cast_seconds: 0.,
        corpses: 0,
        mem_every: 90,
        census: Vec::new(),
        kinds_at_arrival: false,
    };
    let mut heavy = false;
    let mut it = list.iter();
    while let Some(k) = it.next() {
        if k == "--kinds-at-arrival" {
            a.kinds_at_arrival = true;
            continue;
        }
        let mut v = || it.next().cloned().ok_or(format!("{k} needs a value"));
        let num = |s: String| s.trim().parse::<u32>().map_err(|e| format!("{k}: {e}"));
        match k.as_str() {
            "--root" => a.root = v()?.into(),
            "--out" => a.out = v()?.into(),
            "--profile" => a.profile = Some(v()?.into()),
            "--load-frames" => a.load_frames = num(v()?)?,
            "--seed" => a.seed = num(v()?)?,
            "--level" => a.level = v()?,
            "--extent" => {
                let s = v()?;
                let (w, h) = s.split_once('x').ok_or("--extent WxH")?;
                a.extent = [num(w.into())?, num(h.into())?];
            }
            "--warm" => a.warm = num(v()?)?,
            "--walk" => a.walk = num(v()?)?,
            "--cast" => a.cast = num(v()?)?,
            "--dump-every" => a.dump_every = num(v()?)?,
            "--speed" => a.speed = v()?.trim().parse().map_err(|e| format!("--speed: {e}"))?,
            "--cast-every" => a.cast_every = num(v()?)?.max(1),
            "--class" => a.class = u8::try_from(num(v()?)?).ok().filter(|c| *c <= 6).ok_or("--class 0..6")?,
            "--town" => a.town = num(v()?)?,
            "--cast-seconds" => a.cast_seconds = v()?.trim().parse().map_err(|e| format!("--cast-seconds: {e}"))?,
            "--corpses" => a.corpses = num(v()?)?,
            "--mem-every" => a.mem_every = num(v()?)?,
            "--census" => a.census = v()?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            "--rotation" => {
                let r = v()?;
                if r.trim() == "heavy" {
                    heavy = true;
                } else {
                    a.rotation = r.split(',').filter(|s| !s.trim().is_empty()).map(|s| num(s.into())).collect::<Result<_, _>>()?;
                }
            }
            "--group" => {
                a.group = v()?
                    .split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| {
                        let (id, n) = s.split_once('*').unwrap_or((s, "1"));
                        Ok((id.trim().to_string(), num(n.into())?))
                    })
                    .collect::<Result<_, String>>()?
            }
            _ => return Err(format!("unknown option {k}")),
        }
    }
    if a.out.as_os_str().is_empty() {
        return Err("--out <dir> is required".into());
    }
    if heavy {
        a.rotation = heavy_rotation(a.class);
    }
    Ok(a)
}

#[derive(Default)]
pub(crate) struct Grab {
    pub(crate) want: bool,
    pending: Option<(wgpu::Buffer, u32, u32, u32, wgpu::TextureFormat)>,
    error: Option<String>,
}

pub(crate) fn present_into(grab: Rc<RefCell<Grab>>) -> impl FnMut(&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder, &wgpu::Texture) {
    move |device, _queue, encoder, texture| {
        let mut g = grab.borrow_mut();
        if !g.want {
            return;
        }
        g.want = false;
        if !texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
            g.error = Some(format!("output texture has no COPY_SRC ({:?})", texture.usage()));
            return;
        }
        let (w, h) = (texture.width(), texture.height());
        let row = (w * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame-bench readback"),
            size: u64::from(row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        g.pending = Some((buffer, w, h, row, texture.format()));
    }
}

/// Reads back the last presented frame and writes it as an RGBA PNG (the output texture's bytes, no conversion
/// beyond the channel order, so two builds' dumps compare bit for bit).
pub(crate) fn save(grab: &RefCell<Grab>, device: &wgpu::Device, path: &Path) -> Result<(), String> {
    let mut g = grab.borrow_mut();
    if let Some(e) = g.error.take() {
        return Err(e);
    }
    let (buffer, w, h, row, format) = g.pending.take().ok_or("no frame was presented")?;
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let _ = device.poll(wgpu::PollType::Poll);
        match rx.try_recv() {
            Ok(r) => {
                r.map_err(|e| e.to_string())?;
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => return Err(format!("readback map: {e:?}")),
        }
    }
    let data = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?;
    let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let line = &data[(y * row) as usize..][..(w * 4) as usize];
        if bgra {
            for px in line.chunks_exact(4) {
                rgba.extend([px[2], px[1], px[0], px[3]]);
            }
        } else {
            rgba.extend_from_slice(line);
        }
    }
    drop(data);
    buffer.unmap();
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba)).map_err(|e| e.to_string())
}

struct Row {
    frame: u32,
    host_frame: u64,
    phase: &'static str,
    wall_us: f64,
    cpu_us: f64,
    dump: bool,
    /// The skill cast before this frame (0: none) and whether it was its first cast in the run.
    cast: u32,
    first: bool,
}

fn stats(v: &mut [f64]) -> serde_json::Value {
    if v.is_empty() {
        return serde_json::Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let over = |ms: f64| v.iter().filter(|x| **x > ms).count();
    serde_json::json!({"n": v.len(), "mean": mean, "p50": q(0.5), "p90": q(0.9), "p99": q(0.99), "p999": q(0.999), "max": v[v.len() - 1],
        "over_16_7": over(1000. / 60.), "over_33_3": over(1000. / 30.)})
}

/// `--profile <dir>`: every thread is sampled during the walk and the cast phase (the join-bench sampler,
/// `D2R_CLIENT_PROFILE_HZ`, default 250), one profile per phase. The sampler costs frame time; time a run
/// without it.
fn profile_start(a: &Args) -> Option<crate::joinbench::sampler::Sampler> {
    a.profile.as_ref()?;
    let hz = std::env::var("D2R_CLIENT_PROFILE_HZ").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|h| (10..=1000).contains(h)).unwrap_or(250);
    Some(crate::joinbench::sampler::Sampler::start(hz))
}

fn profile_end(a: &Args, s: Option<crate::joinbench::sampler::Sampler>, phase: &str) {
    let (Some(dir), Some(s)) = (a.profile.as_ref(), s) else { return };
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join(format!("{phase}.prof"));
    match s.finish(&path) {
        Ok(told) => println!("FRAMEBENCH profile {phase}: {told} -> {}", path.display()),
        Err(e) => println!("FRAMEBENCH profile {phase} failed: {e}"),
    }
}

pub fn run(list: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let code = match bench(list) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("frame-bench: {e}");
            1
        }
    };
    d2r_render::batch_exit::finish("FRAMEBENCH", code)
}

/// One memory sample (`memory.csv`).
fn memory_row(device: &wgpu::Device, frame: u32, phase: &str, t0: Instant) -> String {
    let (ws, peak, private) = process_memory();
    let info = device.adapter_info();
    let vram = d2r_render::vram_tracking::query(info.vendor, info.device);
    let alloc = device.generate_allocator_report();
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    format!(
        "{frame},{phase},{:.2},{:.1},{:.1},{:.1},{},{},{},{}\n",
        t0.elapsed().as_secs_f64(),
        mb(ws),
        mb(peak),
        mb(private),
        vram.map_or(String::new(), |v| format!("{:.1}", mb(v.usage))),
        vram.map_or(String::new(), |v| format!("{:.1}", mb(v.budget))),
        alloc.as_ref().map_or(String::new(), |r| format!("{:.1}", mb(r.total_allocated_bytes))),
        alloc.as_ref().map_or(String::new(), |r| format!("{:.1}", mb(r.total_reserved_bytes))),
    )
}

fn bench(list: &[String]) -> Result<(), String> {
    let a = args(list)?;
    std::fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
    // The installed game files, as `play` opens them (the avatar and the monster tables read through them).
    if d2r_assets::gamefiles::init_from_env().map_err(|e| e.to_string())?.is_none() {
        d2r_assets::gamefiles::init(&d2r_assets::app_paths::cache_root()).map_err(|e| e.to_string())?;
    }
    let t0 = Instant::now();
    // As the connected client (ui `spawn_wait`): the hero's class goes to the effect stream before the world
    // opens, so the stream builds that class's effects first.
    d2r_render::map_particles::castspawn::set_hero_class(Some(a.class));
    let grab = Rc::new(RefCell::new(Grab::default()));
    let mut present = present_into(grab.clone());
    let open = WorldOpenOptions { root: a.root.clone(), extent: a.extent, backend: "dx12".into(), seed: a.seed, level: a.level.clone(), difficulty: "0".into() };
    let mut host = WorldScene::open_with_avatar(open.clone(), Some(a.class))?;
    // The client's monster path at the world open (module notes): no kinds installed, the plan's kinds queued.
    let mut preloaded: Vec<String> = Vec::new();
    if !a.kinds_at_arrival {
        // The client's ring size too: the ring is made at the first stage from the first adopted kind
        // (the on-demand loader serializes the first adoption so bank-ring sizing is deterministic).
        let install = host.install_monsters(&[], d2r_render::map_monsters::DRAW_UNITS_MAX as u32)?;
        println!("FRAMEBENCH monsters installed without kinds: {:?}", install.notes);
        if std::env::var("D2R_CLIENT_KIND_PRELOAD").map_or(true, |v| v.trim() != "0") {
            preloaded = crate::world_feed::supply_plan_kinds(&mut host, &open, true).into_iter().map(|(m, _)| m).collect();
            println!("FRAMEBENCH kind preload: plan {} -> {} kinds: {preloaded:?}", open.plan_level(), preloaded.len());
        }
    }
    let plan = d2r_render::world_host::generated::plan_start().ok_or("no plan start")?;
    let start = host.plan_to_act_hd(plan);
    // The Blood Moor rectangle of the plan (tiles, plan-local), its centre in act HD.
    let moor = d2r_render::world_host::generated::plan_levels()
        .iter()
        .find(|(n, _)| n.trim().to_ascii_lowercase().replace(' ', "-") == "blood-moor")
        .map(|(_, r)| r)
        .ok_or("no Blood Moor in the plan")?;
    let moor_hd = host.plan_to_act_hd([
        (moor[0] as f32 + moor[2] as f32 / 2.) * 5. * HD_PER_SUBTILE,
        (moor[1] as f32 + moor[3] as f32 / 2.) * 5. * HD_PER_SUBTILE,
    ]);
    let d = [moor_hd[0] - start[0], moor_hd[1] - start[1]];
    let len = (d[0] * d[0] + d[1] * d[1]).sqrt().max(1e-3);
    let dir = [d[0] / len, d[1] / len];
    println!(
        "FRAMEBENCH open seed {} level {} class {} {:.1} s; start act HD [{:.1}, {:.1}], Blood Moor centre [{:.1}, {:.1}], direction [{:.3}, {:.3}]; rotation {:?}",
        a.seed,
        a.level,
        a.class,
        t0.elapsed().as_secs_f32(),
        start[0],
        start[1],
        moor_hd[0],
        moor_hd[1],
        dir[0],
        dir[1],
        a.rotation
    );
    let class = a.class;
    let place = |host: &mut WorldScene, at: [f32; 2], mode: L| {
        host.set_focus(at);
        host.set_local_hero(Some(LocalHero { player: 1, class, ground_hd: at }));
        host.set_local_motion(Some(HeroMotion { mode, rate: 1. }));
    };
    place(&mut host, start, L::TownNeutral);
    host.player_class(a.class);
    if a.class != 1 {
        // Every class but the Sorceress: the other player path draws the hero once a worn list is known (the window's
        // `set_local_worn` for the confirmed hero); the bench's hero wears nothing.
        host.set_local_worn(Some(Vec::new()));
    }
    // Deterministic start: the world clock stands still while the world loads (frame time 0), and the load is padded
    // to `--load-frames` frames, so every run enters the warm phase at the same frame number and clock.
    host.set_fixed_dt(Some(0.));
    host.configure_frame_bench_clock();
    let mut load_frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(300);
    while !host.resident() {
        host.frame(&mut present)?;
        load_frames += 1;
        if Instant::now() > deadline {
            return Err("the world did not become resident in 300 s".into());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        place(&mut host, start, L::TownNeutral);
        host.frame(&mut present)?;
        load_frames += 1;
        // The connected client's loading screen stays up while `castspawn::wait` names a reason (the hero's
        // own and the shared effects not built yet, the first frames settling); the bench waits the same way.
        let why = d2r_render::map_particles::castspawn::wait();
        if host.player_ready() && why.is_none() {
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("the class {} hero did not get drawn in 90 s (loading screen reason: {why:?})", a.class));
        }
    }
    // The preloaded kinds adopted or withheld before the warm phase (module notes).
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let states = host.kind_states(&preloaded).unwrap_or_default();
        let loading: Vec<&String> = preloaded.iter().zip(&states).filter(|(_, s)| **s == KindState::Loading).map(|(m, _)| m).collect();
        if loading.is_empty() {
            let withheld: Vec<&String> = preloaded.iter().zip(&states).filter(|(_, s)| matches!(s, KindState::Withheld(_))).map(|(m, _)| m).collect();
            if !preloaded.is_empty() {
                println!("FRAMEBENCH kind preload done after {load_frames} frames, {:.1} s: {} adopted, withheld {withheld:?}", t0.elapsed().as_secs_f32(), preloaded.len() - withheld.len());
            }
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("the preloaded kinds {loading:?} did not load in 180 s"));
        }
        place(&mut host, start, L::TownNeutral);
        host.frame(&mut present)?;
        load_frames += 1;
    }
    let ready_frames = load_frames;
    while load_frames < a.load_frames || load_frames % 2 == 1 {
        place(&mut host, start, L::TownNeutral);
        host.frame(&mut present)?;
        load_frames += 1;
    }
    if ready_frames > a.load_frames {
        println!("FRAMEBENCH the load took {ready_frames} frames, more than --load-frames {}: runs compare only at the same count", a.load_frames);
    }
    println!("FRAMEBENCH ready {:.1} s after {ready_frames} frames, warm starts at load frame {load_frames}", t0.elapsed().as_secs_f32());
    let device = host.device().clone();
    let cpu_scale = cycles_per_us();
    host.set_fixed_dt(Some(DT));
    let mut rows: Vec<Row> = Vec::new();
    let mut memory = String::from("frame,phase,seconds,working_set_mb,peak_working_set_mb,private_mb,vram_usage_mb,vram_budget_mb,wgpu_allocated_mb,wgpu_reserved_mb\n");
    memory.push_str(&memory_row(&device, 0, "ready", t0));
    // mem-footprint 1212: the memory census at a named point (between frames, untimed).
    let census = |point: &str, host: &WorldScene| {
        if a.census.iter().any(|p| p == point) {
            match crate::memcensus::write(&a.out, point, &device, &host.mem_status()) {
                Ok(line) => println!("FRAMEBENCH {line}"),
                Err(e) => println!("FRAMEBENCH census {point} failed: {e}"),
            }
        }
    };
    census("ready", &host);
    // (phase, frames, process CPU ms, wall ms, host busy %, this process %) per phase.
    let mut phase_cpu: Vec<(&'static str, u32, f64, f64, f64, f64)> = Vec::new();
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let frame_no = std::cell::Cell::new(0u32);
    let mut after_dump = false;
    // One world frame, timed into `rows` when `rows` is given; `dump` saves it as `<phase>-<i>.png`.
    let mut step = |host: &mut WorldScene, phase: &'static str, i: u32, dump: bool, rows: Option<&mut Vec<Row>>, cast: (u32, bool)| -> Result<(), String> {
        grab.borrow_mut().want = dump;
        let (w0, c0) = (Instant::now(), thread_cycles());
        let f = host.frame(&mut present)?;
        let (c1, wall) = (thread_cycles(), w0.elapsed());
        if let Some(rows) = rows {
            rows.push(Row {
                frame: frame_no.get(),
                host_frame: f.frame,
                phase,
                wall_us: wall.as_secs_f64() * 1e6,
                cpu_us: (c1 - c0) as f64 / cpu_scale,
                dump: dump || after_dump,
                cast: cast.0,
                first: cast.1,
            });
        }
        frame_no.set(frame_no.get() + 1);
        after_dump = dump;
        if dump {
            save(&grab, &device, &a.out.join(format!("{phase}-{i:04}.png")))?;
        }
        Ok(())
    };
    let dump_at = |i: u32| a.dump_every > 0 && i % a.dump_every == a.dump_every - 1;
    let mem_at = |i: u32| a.mem_every > 0 && i % a.mem_every == a.mem_every - 1;
    let mut cast_seen: Vec<u32> = Vec::new();
    let mut refused = 0u32;
    // Casts the rotation's next skill every `--cast-every` frames; returns (skill, first cast in the run).
    let mut cast_at = |host: &mut WorldScene, i: u32, target: [f32; 2]| -> (u32, bool) {
        if a.rotation.is_empty() || i % a.cast_every != 0 {
            return (0, false);
        }
        let skill = a.rotation[(i / a.cast_every) as usize % a.rotation.len()];
        if let Err(e) = host.player_cast(PlayerCast { skill, target_xz: target }) {
            refused += 1;
            if refused <= 6 {
                println!("FRAMEBENCH cast {skill} at frame {i} refused: {e}");
            }
            return (0, false);
        }
        let first = !cast_seen.contains(&skill);
        if first {
            cast_seen.push(skill);
        }
        (skill, first)
    };
    let begin = || (process_cpu(), Instant::now(), system_cpu());
    let end = |phase: &'static str, frames: u32, (p0, w0, s0): (u64, Instant, (u64, u64))| {
        let s1 = system_cpu();
        let p = (process_cpu() - p0) as f64;
        let (busy, total) = ((s1.0 - s0.0) as f64, ((s1.1 - s0.1) as f64).max(1.));
        (phase, frames, p / 1e4, w0.elapsed().as_secs_f64() * 1e3, 100. * busy / total, 100. * p / total)
    };

    // warm: standing at the start.
    let b = begin();
    for i in 0..a.warm {
        place(&mut host, start, L::TownNeutral);
        step(&mut host, "warm", i, false, Some(&mut rows), (0, false))?;
    }
    phase_cpu.push(end("warm", a.warm, b));

    // town: casting the rotation at the town start (no monsters).
    if a.town > 0 {
        let target = [start[0] + dir[0] * 8. * HD_PER_SUBTILE, start[1] + dir[1] * 8. * HD_PER_SUBTILE];
        let b = begin();
        for i in 0..a.town {
            place(&mut host, start, L::TownNeutral);
            let cast = cast_at(&mut host, i, target);
            step(&mut host, "town", i, dump_at(i), Some(&mut rows), cast)?;
            if mem_at(i) {
                memory.push_str(&memory_row(&device, frame_no.get(), "town", t0));
            }
        }
        phase_cpu.push(end("town", a.town, b));
        println!("FRAMEBENCH town end {:.1} s", t0.elapsed().as_secs_f32());
        census("town", &host);
    }

    // walk: running toward the Blood Moor centre.
    let step_hd = a.speed * HD_PER_SUBTILE * DT;
    let mut at = start;
    let sampler = profile_start(&a);
    let b = begin();
    for i in 0..a.walk {
        at = [start[0] + dir[0] * step_hd * (i + 1) as f32, start[1] + dir[1] * step_hd * (i + 1) as f32];
        place(&mut host, at, L::Run);
        step(&mut host, "walk", i, dump_at(i), Some(&mut rows), (0, false))?;
    }
    phase_cpu.push(end("walk", a.walk, b));
    profile_end(&a, sampler, "walk");
    println!("FRAMEBENCH walk end act HD [{:.1}, {:.1}] {:.1} s", at[0], at[1], t0.elapsed().as_secs_f32());
    memory.push_str(&memory_row(&device, frame_no.get(), "walk", t0));
    census("walk", &host);

    // cast: a monster group ahead of the hero, a skill rotation into it.
    let centre = [at[0] + dir[0] * 12. * HD_PER_SUBTILE, at[1] + dir[1] * 12. * HD_PER_SUBTILE];
    let mut corpse_at = centre;
    if a.cast > 0 && !a.group.is_empty() {
        let files = d2r_assets::gamefiles::active().ok_or("no installed game files")?;
        let catalog = d2r_assets::monster_catalog::MonsterCatalog::load(files, d2r_assets::monster_catalog::DEFAULT_LANGUAGE);
        let mut kinds: Vec<WorldKind> = Vec::new();
        let mut commands = vec![WorldUnitCommand::Reset];
        let side = [-dir[1], dir[0]];
        let total: u32 = a.group.iter().map(|g| g.1).sum();
        let cols = (total as f32).sqrt().ceil().max(1.) as u32;
        let mut n = 0u32;
        let facing = (-dir[1]).atan2(-dir[0]);
        for (id, count) in &a.group {
            let entry = catalog.by_id(id).ok_or(format!("{id}: no monstats row"))?;
            let token = entry.hd_token.clone().ok_or(format!("{id}: no HD token"))?;
            let entity_path = catalog.entity(entry.class).map_err(|e| e.to_string())?.path;
            if !kinds.iter().any(|k| k.monstats == *id) {
                kinds.push(WorldKind { monstats: id.clone(), hd_token: token });
            }
            for _ in 0..*count {
                // A grid of 2.5 subtiles across and along the cast line around the group centre.
                let (r, c) = ((n / cols) as f32 - (cols as f32 - 1.) / 2., (n % cols) as f32 - (cols as f32 - 1.) / 2.);
                let off = [side[0] * c * 2.5 + dir[0] * r * 2.5, side[1] * c * 2.5 + dir[1] * r * 2.5];
                let ground = [centre[0] + off[0] * HD_PER_SUBTILE, centre[1] + off[1] * HD_PER_SUBTILE];
                commands.push(WorldUnitCommand::Spawn(WorldUnit {
                    server_id: 200 + n, generation: 1, monstats: id.clone(), entity_path: entity_path.clone(),
                    ground_xz: ground, destination_xz: None, speed_xz: None,
                    facing: Some(facing), monmode: 1, corpse_hidden: false, mode_token: 0, skill: None, life: 1.,
                    hit_class: None, ghostly_mode: None, parts: None, color_shift: None, frozen: false, shattered: false,
                }));
                n += 1;
            }
        }
        // Corpses (mode DD, 12) in a row between the hero and the group, of the group's first kind.
        if a.corpses > 0 {
            let (id, _) = &a.group[0];
            let entry = catalog.by_id(id).ok_or(format!("{id}: no monstats row"))?;
            let entity_path = catalog.entity(entry.class).map_err(|e| e.to_string())?.path;
            let front = -((cols as f32) / 2. + 1.5) * 2.5;
            corpse_at = [centre[0] + dir[0] * front * HD_PER_SUBTILE, centre[1] + dir[1] * front * HD_PER_SUBTILE];
            for k in 0..a.corpses {
                let c = k as f32 - (a.corpses as f32 - 1.) / 2.;
                let ground = [corpse_at[0] + side[0] * c * 2. * HD_PER_SUBTILE, corpse_at[1] + side[1] * c * 2. * HD_PER_SUBTILE];
                commands.push(WorldUnitCommand::Spawn(WorldUnit {
                    server_id: 600 + k, generation: 1, monstats: id.clone(), entity_path: entity_path.clone(),
                    ground_xz: ground, destination_xz: None, speed_xz: None,
                    facing: Some(facing), monmode: 12, corpse_hidden: false, mode_token: 0, skill: None, life: 0.,
                    hit_class: None, ghostly_mode: None, parts: None, color_shift: None, frozen: false, shattered: false,
                }));
            }
        }
        // `--kinds-at-arrival`: the group's kinds installed now (the former order). Otherwise the kinds are the
        // preloaded ones, and a kind outside the plan is requested by its first unit (on demand).
        let names: Vec<String> = kinds.iter().map(|k| k.monstats.clone()).collect();
        let at_open: Vec<&String> = names.iter().filter(|m| preloaded.contains(m)).collect();
        if a.kinds_at_arrival {
            let install = host.install_monsters(&kinds, MONSTER_RING)?;
            println!("FRAMEBENCH group kinds installed at the cast phase: {:?} loaded, {:?} withheld", install.loaded, install.withheld);
        }
        let fed = host.feed_units(commands).spawned;
        let corpse_kind = a.group.first().map(|g| g.0.clone());
        // The units whose kind is (or is becoming) drawable.
        let want = |host: &WorldScene| {
            let states = host.kind_states(&names).unwrap_or_default();
            let drawable = |id: &str| names.iter().zip(&states).any(|(m, s)| m == id && !matches!(s, KindState::Withheld(_)));
            let corpses = if corpse_kind.as_deref().is_some_and(drawable) { a.corpses as usize } else { 0 };
            (a.group.iter().filter(|(id, _)| drawable(id.as_str())).map(|g| g.1 as usize).sum::<usize>() + corpses).min(fed)
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut settle = 0u32;
        let mut last_rendered = 0usize;
        let mut stable = 0u32;
        loop {
            place(&mut host, at, L::Neutral);
            step(&mut host, "settle", settle, false, None, (0, false))?;
            settle += 1;
            let target = want(&host);
            let submitted = host.unit_stage().drawn;
            let (rendered, deferred) = host.monster_stage_counts();
            if a.kinds_at_arrival {
                if submitted >= target || Instant::now() > deadline {
                    break;
                }
            } else {
                if deferred == 0 && rendered == last_rendered {
                    stable += 1;
                } else {
                    last_rendered = rendered;
                    stable = 0;
                }
                if (submitted >= target && deferred == 0 && (rendered >= target || stable >= 3)) || Instant::now() > deadline {
                    break;
                }
            }
        }
        let states = host.kind_states(&names).unwrap_or_default();
        let (rendered, deferred) = host.monster_stage_counts();
        println!(
            "FRAMEBENCH group {n} units + {} corpses (kinds {:?}; preloaded at the open {at_open:?}; states {states:?}), submitted {} rendered {rendered} deferred {deferred} of {} after {settle} frames, {:.1} s",
            a.corpses,
            names,
            host.unit_stage().drawn,
            want(&host),
            t0.elapsed().as_secs_f32()
        );
    }
    memory.push_str(&memory_row(&device, frame_no.get(), "settle", t0));
    census("settle", &host);
    let sampler = profile_start(&a);
    let b = begin();
    let mut cast_frames = 0u32;
    let soak = a.cast_seconds > 0.;
    let w_cast = Instant::now();
    loop {
        let more = if soak { w_cast.elapsed().as_secs_f64() < a.cast_seconds } else { cast_frames < a.cast };
        if !more {
            break;
        }
        let i = cast_frames;
        place(&mut host, at, L::Neutral);
        // Corpse Explosion aims at the corpse row; every other skill at the group centre.
        let skill_next = if a.rotation.is_empty() { 0 } else { a.rotation[(i / a.cast_every) as usize % a.rotation.len()] };
        let cast = cast_at(&mut host, i, if skill_next == 74 && a.corpses > 0 { corpse_at } else { centre });
        step(&mut host, "cast", i, !soak && dump_at(i), Some(&mut rows), cast)?;
        if mem_at(i) {
            memory.push_str(&memory_row(&device, frame_no.get(), "cast", t0));
        }
        cast_frames += 1;
    }
    phase_cpu.push(end("cast", cast_frames, b));
    profile_end(&a, sampler, "cast");
    memory.push_str(&memory_row(&device, frame_no.get(), "end", t0));
    census("end", &host);
    host.set_fixed_dt(None);

    let mut csv = String::from("frame,host_frame,phase,wall_us,cpu_us,dump,cast,first\n");
    for r in &rows {
        csv.push_str(&format!("{},{},{},{:.1},{:.1},{},{},{}\n", r.frame, r.host_frame, r.phase, r.wall_us, r.cpu_us, u8::from(r.dump), r.cast, u8::from(r.first)));
    }
    std::fs::write(a.out.join("frames.csv"), csv).map_err(|e| e.to_string())?;
    std::fs::write(a.out.join("memory.csv"), &memory).map_err(|e| e.to_string())?;
    let mut phases = serde_json::Map::new();
    for (phase, frames, cpu_ms, wall_ms, host_pct, own_pct) in &phase_cpu {
        let pick = |f: fn(&Row) -> f64| rows.iter().filter(|r| r.phase == *phase && !r.dump).map(f).collect::<Vec<_>>();
        let (mut wall, mut cpu) = (pick(|r| r.wall_us / 1e3), pick(|r| r.cpu_us / 1e3));
        phases.insert(
            phase.to_string(),
            serde_json::json!({"frames": frames, "wall_ms": stats(&mut wall), "frame_thread_cpu_ms": stats(&mut cpu),
                "process_cpu_ms_per_frame": cpu_ms / f64::from((*frames).max(1)), "phase_wall_ms": wall_ms,
                "host_cpu_pct": host_pct, "this_process_cpu_pct": own_pct, "other_cpu_pct": host_pct - own_pct}),
        );
    }
    let summary = serde_json::json!({"seed": a.seed, "level": a.level, "extent": a.extent, "dt": DT, "cycles_per_us": cpu_scale,
        "class": a.class, "rotation": a.rotation, "logical_processors": cores,
        "casts_refused": refused, "seconds": t0.elapsed().as_secs_f32(), "phases": phases});
    std::fs::write(a.out.join("summary.json"), serde_json::to_vec_pretty(&summary).unwrap()).map_err(|e| e.to_string())?;
    println!("FRAMEBENCH done {:.1} s: {}", t0.elapsed().as_secs_f32(), serde_json::to_string(&summary["phases"]).unwrap());
    std::mem::forget(host);
    Ok(())
}
