//! Headless timing of the world join path (`d2r-client join-bench`).
//!
//! Runs what the window's open thread runs for a confirmed game join (`presentation::window::world_host::open_host`):
//! `WorldScene::open_with_avatar`, the empty monster install, the local hero, then world frames with the
//! image discarded until the terrain under the hero is resident. No server and no window: the seed, level,
//! difficulty and class come from the command line, the hero stands on the plan start.
//!
//!     d2r-client join-bench --case SEED:LEVEL:DIFFICULTY:CLASS [--case ...] [--settle SECONDS]
//!                           [--out DIR] [--profile] [--hz N] [--limit S] [--deadline S] [--warm] [--dwell S]
//!
//! One clock per case from the open call to the first resident frame, then `--settle` seconds of frames (their
//! longest frames are the hitch tail) and one PNG of the last frame. Cases run in one process in order, so the
//! second case is a repeat join on the kept device. `--profile` samples every thread's stack (`sampler`) and
//! writes `<out>/profile-<n>.txt` per case (open to the end of the close, on the case's clock).
//!
//! `--warm` runs the realm window's order on one shared device: the character select stage opens and shows the
//! fixture Sorceress for `--dwell` seconds (its frames are timed: the stage must stay responsive while the client
//! prepares the join), then the clock starts at the "Play click": stage close, world open on the same device,
//! frames until resident. Without `--warm` every case opens its own device in a cold process state.
//!
//! `--stage --late` runs the MadWars sequence offline: an empty roster, the create screen, then a
//! new Sorceress with class 1, flags 0x61 and all appearance and color bytes 0xFF on character select and in the
//! lobby. It fails on any stage content fault; `<out>/bench-late.json`, `<out>/late-<n>-<step>.png`.
//!
//! Output: `<out>/bench.json`, `<out>/case<n>.png`, stdout lines prefixed `JOINBENCH`.

pub(crate) mod sampler;

/// The longest sampling window of [`profile_session`], seconds (AUTHORED: a profile stays under a minute).
pub const PROFILE_MAX_S: f64 = 55.0;

/// The sampling window `from,to` (seconds after the process start) of `D2R_CLIENT_PROFILE_S`: default 0 to 45,
/// never longer than [`PROFILE_MAX_S`], an unreadable value is the default.
pub fn profile_window(v: Option<&str>) -> (f64, f64) {
    let parsed = v.and_then(|v| {
        let (a, b) = v.split_once(',')?;
        let (a, b) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
        (a.is_finite() && b.is_finite() && a >= 0.0 && b > a).then_some((a, b))
    });
    let (from, to) = parsed.unwrap_or((0.0, 45.0));
    (from, to.min(from + PROFILE_MAX_S))
}

/// `D2R_CLIENT_PROFILE=<file>` samples every thread of a
/// connected session (the sampler of `join-bench --profile`) in the window of `D2R_CLIENT_PROFILE_S=<from>,<to>`
/// and writes the profile when the window ends. `D2R_CLIENT_PROFILE_HZ` (default 250).
pub fn profile_session() {
    let Some(path) = std::env::var_os("D2R_CLIENT_PROFILE").filter(|v| !v.is_empty() && v != "0").map(PathBuf::from) else { return };
    let (from, to) = profile_window(std::env::var("D2R_CLIENT_PROFILE_S").ok().as_deref());
    let hz = std::env::var("D2R_CLIENT_PROFILE_HZ").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|h| (10..=1000).contains(h)).unwrap_or(250);
    let started = Instant::now();
    let job = std::thread::Builder::new().name("loadperf profile".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(from));
        let s = sampler::Sampler::start(hz);
        eprintln!("profile: sampling starts {:.3} s after the process start ({hz} Hz, {:.0} s)", started.elapsed().as_secs_f64(), to - from);
        std::thread::sleep(Duration::from_secs_f64(to - from));
        match s.finish(&path) {
            Ok(told) => eprintln!("profile: {told} -> {}", path.display()),
            Err(e) => eprintln!("profile: failed: {e}"),
        }
    });
    if let Err(e) = job {
        eprintln!("profile: no sampler thread: {e}");
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn the_profile_window_is_bounded() {
        assert_eq!(profile_window(None), (0.0, 45.0));
        assert_eq!(profile_window(Some("5, 30")), (5.0, 30.0));
        assert_eq!(profile_window(Some("5,300")), (5.0, 5.0 + PROFILE_MAX_S), "never a minute of sampling");
        for bad in ["", "7", "9,3", "-1,4", "a,b", "nan,4"] {
            assert_eq!(profile_window(Some(bad)), (0.0, 45.0), "{bad:?}");
        }
    }
}

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use d2r_render::world_frame::{LocalHero, WorldFrameHost, WorldOpenOptions};
use d2r_render::world_host::client::WorldScene;

struct Case {
    seed: u32,
    level: String,
    difficulty: String,
    class: u8,
}

struct Args {
    cases: Vec<Case>,
    settle: Duration,
    out: PathBuf,
    profile: bool,
    hz: u32,
    limit: Duration,
    /// Whole-process bound: the bench exits hard when it passes.
    deadline: Duration,
    /// `--stage`: the character select stage instead of joins.
    stage: bool,
    /// `--roster CLASS:ACT,...` with `--stage`: several characters (MCP class 0..6, act 1..5) and a visit of each.
    roster: Vec<(u8, Option<u8>)>,
    /// `--late` with `--stage`: the MadWars sequence (empty roster, create, then a new 0xFF Sorceress on select and
    /// in the lobby; `lobby_shots::stage_late_bench`).
    late: bool,
    /// `--warm`: character select first, then the join on the same device.
    warm: bool,
    /// `--warm`: seconds of character select frames before the join.
    dwell: Duration,
    /// `--ledger`: per-file read ledgers `<out>/ledger-<n>-before.tsv` (up to the click) and `ledger-<n>.tsv` (the join).
    ledger: bool,
}

fn args(list: &[String]) -> Result<Args, String> {
    let mut a = Args { roster: vec![], cases: vec![], settle: Duration::from_secs(3), out: "join-bench".into(), profile: false, hz: 250, limit: Duration::from_secs(60), deadline: Duration::from_secs(50), ledger: false, stage: false, late: false, warm: false, dwell: Duration::from_secs(2) };
    let mut it = list.iter();
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--case" => {
                let s = v()?;
                let p: Vec<_> = s.split(':').collect();
                let [seed, level, difficulty, class] = p.as_slice() else {
                    return Err("--case SEED:LEVEL:DIFFICULTY:CLASS".into());
                };
                let seed = match seed.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16).map_err(|e| format!("seed: {e}"))?,
                    None => seed.parse().map_err(|e| format!("seed: {e}"))?,
                };
                a.cases.push(Case { seed, level: (*level).into(), difficulty: (*difficulty).into(), class: class.parse().map_err(|e| format!("class: {e}"))? });
            }
            "--settle" => a.settle = Duration::from_secs_f32(v()?.parse().map_err(|e| format!("--settle: {e}"))?),
            "--limit" => a.limit = Duration::from_secs_f32(v()?.parse().map_err(|e| format!("--limit: {e}"))?),
            "--deadline" => a.deadline = Duration::from_secs_f32(v()?.parse().map_err(|e| format!("--deadline: {e}"))?),
            "--out" => a.out = v()?.into(),
            "--profile" => a.profile = true,
            "--stage" => a.stage = true,
            "--roster" => {
                for part in v()?.split(',') {
                    let (class, act) = part.split_once(':').ok_or("--roster CLASS:ACT,...")?;
                    let class: u8 = class.parse().map_err(|e| format!("--roster class: {e}"))?;
                    let act: u8 = act.parse().map_err(|e| format!("--roster act: {e}"))?;
                    if class > 6 || !(1..=5).contains(&act) {
                        return Err(format!("--roster {part}: class 0..6, act 1..5"));
                    }
                    a.roster.push((class, Some(act - 1)));
                }
            }
            "--warm" => a.warm = true,
            "--late" => a.late = true,
            "--ledger" => a.ledger = true,
            "--dwell" => a.dwell = Duration::from_secs_f32(v()?.parse().map_err(|e| format!("--dwell: {e}"))?),
            "--hz" => a.hz = v()?.parse().map_err(|e| format!("--hz: {e}"))?,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.cases.is_empty() && !a.stage {
        return Err("at least one --case SEED:LEVEL:DIFFICULTY:CLASS".into());
    }
    Ok(a)
}

#[derive(Default)]
struct Grab {
    want: bool,
    pending: Option<(wgpu::Buffer, u32, u32, u32, wgpu::TextureFormat)>,
    error: Option<String>,
}

fn present_into(grab: Rc<RefCell<Grab>>) -> impl FnMut(&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder, &wgpu::Texture) {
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
            label: Some("join-bench readback"),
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

fn save(grab: &RefCell<Grab>, device: &wgpu::Device, path: &Path) -> Result<(), String> {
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
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => return Err(format!("readback map: {e:?}")),
        }
    }
    let data = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        let line = &data[(y * row) as usize..][..(w * 4) as usize];
        for px in line.chunks_exact(4) {
            let p = [px[0], px[1], px[2], px[3]];
            match format {
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => rgb.extend([p[0], p[1], p[2]]),
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => rgb.extend([p[2], p[1], p[0]]),
                wgpu::TextureFormat::Rgb10a2Unorm => {
                    let v = u32::from_le_bytes(p);
                    rgb.extend([(v & 1023) >> 2, ((v >> 10) & 1023) >> 2, ((v >> 20) & 1023) >> 2].map(|c| c as u8));
                }
                f => return Err(format!("output format {f:?} not supported by the dump")),
            }
        }
    }
    drop(data);
    buffer.unmap();
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_ops: u64,
    write_ops: u64,
    other_ops: u64,
    read_bytes: u64,
    write_bytes: u64,
    other_bytes: u64,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(p: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetProcessIoCounters(p: isize, c: *mut IoCounters) -> i32;
}

/// Work of this process so far: CPU seconds (kernel + user), file bytes read (MiB) and read calls.
/// Their growth over a join does not depend on how busy the host is, unlike the join's wall time.
fn process_work() -> (f64, f64, u64) {
    let (mut created, mut exited, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
    let mut io = IoCounters::default();
    // SAFETY: documented kernel32 calls on the current process; a FILETIME is two little-endian u32 (one u64 here).
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
        GetProcessIoCounters(GetCurrentProcess(), &mut io);
    }
    ((kernel + user) as f64 / 1e7, io.read_bytes as f64 / 1048576.0, io.read_ops)
}

fn world_root() -> PathBuf {
    std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// The bench ends the process itself: a measurement run must not outlive its GPU hold in a close or a drop that
/// waits for a stuck thread. Called after the result files are written.
/// Raise the priority of D3D and driver threads during exit so heavy host load cannot delay
/// shutdown indefinitely ([`crate::exit::raise_for_exit`]).
fn hard_exit(code: i32) -> ! {
    use std::io::Write;
    crate::exit::raise_for_exit();
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    crate::diag::async_output::finish();
    std::process::exit(code)
}
/// Ends the process `deadline` after the start, or two seconds after a stop request (the bench has no window to
/// close), whatever the bench thread is doing.
fn deadline_watch(deadline: Duration, out: std::path::PathBuf) {
    let started = Instant::now();
    let _ = std::thread::Builder::new().name("join-bench deadline".into()).spawn(move || {
        let mut stop_seen: Option<Instant> = None;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            if d2r_assets::stop::requested() && stop_seen.is_none() {
                stop_seen = Some(Instant::now());
            }
            if started.elapsed() > deadline {
                // Where every thread stands (a blocked close or frame): 0.3 s of samples before the exit.
                let stacks = sampler::Sampler::start(200);
                std::thread::sleep(Duration::from_millis(300));
                let told = stacks.finish(&out.join("profile-deadline.txt")).unwrap_or_else(|e| e);
                println!("JOINBENCH deadline {:.0} s passed: hard exit (profile-deadline.txt: {told})", deadline.as_secs_f32());
                hard_exit(124);
            }
            if stop_seen.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                println!("JOINBENCH stop requested: hard exit");
                hard_exit(125);
            }
        }
    });
}

pub fn run(list: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let a = args(list)?;
    std::fs::create_dir_all(&a.out)?;
    deadline_watch(a.deadline, a.out.clone());
    match run_cases(&a) {
        Ok(()) => hard_exit(0),
        Err(e) => {
            println!("JOINBENCH failed: {e}");
            hard_exit(1)
        }
    }
}

/// Record either outcome before the caller can announce success. A failed close must
/// replace any earlier success index and still reach run() as an error.
fn record_stage_result(
    kind: &str,
    result: Result<serde_json::Value, String>,
    write: impl FnOnce(&[u8]) -> std::io::Result<()>,
) -> Result<serde_json::Value, String> {
    let index = match &result {
        Ok(v) => serde_json::json!({ "extent": [1920, 1080], (kind): v }),
        Err(e) => serde_json::json!({ "extent": [1920, 1080], (format!("{kind}_error")): e }),
    };
    let bytes = serde_json::to_vec_pretty(&index).map_err(|e| e.to_string())?;
    if let Err(e) = write(&bytes) {
        let why = format!("writing bench-{kind}.json: {e}");
        return Err(match result { Ok(_) => why, Err(error) => format!("{error}; {why}") });
    }
    result
}

#[cfg(test)]
mod stage_result_tests {
    use super::record_stage_result;
    use serde_json::{Value, json};

    #[test]
    fn both_indexes_preserve_success_and_propagate_disposal_failure() {
        for (kind, error_key) in [("stage", "stage_error"), ("late", "late_error")] {
            let mut index = Value::Null;
            let payload = json!({ "open_s": 1.5, "steps": ["first"] });
            let error = "a world plan remains open";
            for (result, expected) in [
                (Ok(payload.clone()), json!({ "extent": [1920, 1080], (kind): payload })),
                (Err(error.into()), json!({ "extent": [1920, 1080], (error_key): error })),
            ] {
                let returned = record_stage_result(kind, result.clone(), |bytes| {
                    index = serde_json::from_slice(bytes).unwrap();
                    Ok(())
                });
                assert_eq!(returned, result);
                assert_eq!(index, expected);
            }
        }
    }

    #[test]
    fn a_failed_index_write_cannot_hide_a_close_failure() {
        let failed = record_stage_result("stage", Err("drain failed".into()), |_| Err(std::io::Error::other("disk full")));
        let error = failed.unwrap_err();
        assert!(error.contains("drain failed") && error.contains("disk full"), "{error}");
    }
}

fn run_cases(a: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let process = Instant::now();
    crate::play::open_assets()?;
    println!("JOINBENCH assets open {:.1} ms", process.elapsed().as_secs_f64() * 1e3);
    println!("JOINBENCH allocator: {}", crate::allocator::name());
    if a.ledger {
        match crate::readledger::install() {
            Ok(()) => println!("JOINBENCH read ledger on"),
            Err(e) => println!("JOINBENCH read ledger unavailable: {e}"),
        }
    }
    if a.stage && a.late {
        std::fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
        let late = crate::realm_ui::lobby_shots::stage_late_bench(a.limit, &a.out);
        let late = record_stage_result("late", late, |bytes| std::fs::write(a.out.join("bench-late.json"), bytes))?;
        println!("JOINBENCH late: PASS, the new Sorceress (class 1, flags 0x61, appearance and colors 0xFF) drew on create, select and lobby without a stage fault (open {:.2} s)", late["open_s"].as_f64().unwrap_or(0.0));
        return Ok(());
    }
    if a.stage {
        // The character select stage (act scene and the fixture Sorceress): open request to first presented frame.
        let profile = a.profile.then(|| sampler::Sampler::start(a.hz));
        // No roster: the fixture Sorceress with no confirmed act (the default backdrop), as the earlier runs.
        let roster: Vec<(u8, Option<u8>)> = if a.roster.is_empty() { vec![(1, None)] } else { a.roster.clone() };
        let r = crate::realm_ui::lobby_shots::stage_roster_bench([0xFF; 11], &roster, a.limit, Some(&a.out));
        if let Some(p) = profile {
            let path = a.out.join("profile-stage.txt");
            match p.finish(&path) {
                Ok(s) => println!("JOINBENCH stage: profile {s} -> {}", path.display()),
                Err(e) => println!("JOINBENCH stage: profile failed: {e}"),
            }
        }
        let stage = record_stage_result("stage", r, |bytes| std::fs::write(a.out.join("bench-stage.json"), bytes))?;
        println!("JOINBENCH stage: STAGE first select frame at {:.3} s = open {:.3} s + its frames; closed in {:.2} s", stage["first_frame_s"].as_f64().unwrap_or(0.0), stage["open_s"].as_f64().unwrap_or(0.0), stage["close_s"].as_f64().unwrap_or(0.0));
        return Ok(());
    }
    let grab = Rc::new(RefCell::new(Grab::default()));
    let mut present = present_into(grab.clone());
    let mut rows = vec![];
    // `--warm`: the shared app device of the realm window (stage and world lease it in turn).
    let shared = if a.warm {
        let t = Instant::now();
        let s = d2r_render::world_host::app_device::negotiate_headless()?.ok_or("--warm: no discrete DX12 adapter for the shared device")?;
        println!("JOINBENCH warm: shared device open {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        Some(s)
    } else {
        None
    };
    for (n, case) in a.cases.iter().enumerate() {
        let tag = format!("case{n} seed {:#x} level {} difficulty {} class {}", case.seed, case.level, case.difficulty, case.class);
        // `--warm`: character select before the click (not part of the join clock).
        let mut stage_row = serde_json::Value::Null;
        let mut stage = None;
        if let Some((gpu, retained)) = &shared {
            let (s0, w0) = (Instant::now(), process_work());
            let mut st = crate::realm_ui::lobby_shots::WarmStage::open([0xFF; 11], gpu, retained)?;
            if st.class != case.class {
                println!("JOINBENCH {tag}: warm stage shows class {} (the fixture), the join opens class {}", st.class, case.class);
            }
            let open_s = s0.elapsed().as_secs_f64();
            let (mut first_s, mut wait_frames) = (0.0f64, 0u32);
            while first_s == 0. && s0.elapsed() < a.limit {
                wait_frames += 1;
                if st.frame()? {
                    first_s = s0.elapsed().as_secs_f64();
                }
            }
            let w1 = process_work();
            let d0 = Instant::now();
            let (mut frames, mut slowest, mut over) = (0u32, Duration::ZERO, 0u32);
            while d0.elapsed() < a.dwell {
                let f = Instant::now();
                st.frame()?;
                let d = f.elapsed();
                slowest = slowest.max(d);
                over += u32::from(d > Duration::from_millis(33));
                frames += 1;
            }
            let w2 = process_work();
            println!("JOINBENCH {tag}: warm stage open {open_s:.3} s, first select frame at {first_s:.3} s ({wait_frames} frames, 0: none), {:.1} CPU-seconds, {:.0} MiB read",
                w1.0 - w0.0, w1.1 - w0.1);
            println!("JOINBENCH {tag}: warm stage dwell {frames} frames in {:.1} s, slowest {:.0} ms, {over} over 33 ms, {:.1} CPU-seconds, {:.0} MiB read",
                d0.elapsed().as_secs_f64(), slowest.as_secs_f64() * 1e3, w2.0 - w1.0, w2.1 - w1.1);
            stage_row = serde_json::json!({
                "open_s": open_s, "first_frame_s": first_s, "first_frame_frames": wait_frames, "open_cpu_s": w1.0 - w0.0, "open_read_mib": w1.1 - w0.1,
                "dwell_s": d0.elapsed().as_secs_f64(), "dwell_frames": frames, "dwell_slowest_ms": slowest.as_secs_f64() * 1e3, "dwell_over_33ms": over,
                "dwell_cpu_s": w2.0 - w1.0, "dwell_read_mib": w2.1 - w1.1,
            });
            stage = Some(st);
        }
        if a.ledger {
            let (files, mib) = crate::readledger::write(&a.out.join(format!("ledger-{n}-before.tsv")))?;
            println!("JOINBENCH {tag}: read ledger before the join: {files} files, {mib:.0} MiB");
        }
        let profile = a.profile.then(|| sampler::Sampler::start(a.hz));
        let t = Instant::now();
        let work0 = process_work();
        let mark = |name: &str| {
            let w = process_work();
            println!("JOINBENCH {tag}: {name} at {:.1} ms ({:.1} CPU-seconds, {:.0} MiB read so far)", t.elapsed().as_secs_f64() * 1e3, w.0 - work0.0, w.1 - work0.1);
        };
        mark("open begins");
        let open = WorldOpenOptions {
            root: world_root(),
            extent: [1920, 1080],
            backend: "dx12".into(),
            seed: case.seed,
            level: case.level.clone(),
            difficulty: case.difficulty.clone(),
        };
        open.check()?;
        let mut host = match (&shared, stage.take()) {
            (Some((gpu, retained)), Some(st)) => {
                // The Play click: the stage closes, the world leases the same device.
                st.close(gpu, retained)?;
                mark("stage closed");
                let ticket = gpu.reserve(retained, d2r_render::world_host::app_device::Host::World)?;
                WorldScene::open_leased(open, Some(case.class), ticket, std::sync::Arc::new(Default::default()))?
            }
            _ => WorldScene::open_with_avatar(open, Some(case.class))?,
        };
        let open_s = t.elapsed().as_secs_f64();
        mark("open returned");
        match host.install_monsters(&[], d2r_render::map_monsters::DRAW_UNITS_MAX as u32) {
            Ok(m) => eprintln!("world monsters loaded {:?}, withheld {:?}, without human approval {:?}", m.loaded, m.withheld, m.unapproved),
            Err(e) => eprintln!("world monsters not loaded: {e}"),
        }
        let start = d2r_render::world_host::generated::plan_start().ok_or("no plan start")?;
        let act = host.plan_to_act_hd(start);
        host.set_focus(act);
        host.set_assigned_local_hero(Some(LocalHero { player: 1, class: case.class, ground_hd: act }), Some((1, (1 << 32) | 1)));
        let prime = Instant::now();
        let (mut frames, mut slowest) = (0u32, Duration::ZERO);
        let mut frame_ms = vec![];
        while !host.resident() && prime.elapsed() < a.limit {
            let f = Instant::now();
            host.frame(&mut present)?;
            let d = f.elapsed();
            slowest = slowest.max(d);
            frame_ms.push(d.as_secs_f64() * 1e3);
            frames += 1;
        }
        let resident = host.resident();
        let join_s = t.elapsed().as_secs_f64();
        mark("first resident frame");
        println!("JOINBENCH {tag}: JOIN {join_s:.3} s = open {open_s:.3} s + prime {:.3} s ({frames} frames, slowest {:.0} ms), resident {resident}",
            prime.elapsed().as_secs_f64(), slowest.as_secs_f64() * 1e3);
        let work = process_work();
        let (cpu_s, read_mib, reads) = (work.0 - work0.0, work.1 - work0.1, work.2 - work0.2);
        println!("JOINBENCH {tag}: join work {cpu_s:.1} CPU-seconds, {read_mib:.0} MiB read in {reads} calls ({:.1} cores mean)", cpu_s / join_s);
        if a.ledger {
            let (files, mib) = crate::readledger::write(&a.out.join(format!("ledger-{n}.tsv")))?;
            println!("JOINBENCH {tag}: read ledger of the join: {files} files, {mib:.0} MiB of the {read_mib:.0} MiB");
        }
        // Process private commit now and its peak so far (GiB): the join's transient memory.
        let (commit_gib, peak_commit_gib) = d2r_render::loss::process_commit().unwrap_or((0., 0.));
        println!("JOINBENCH {tag}: commit {commit_gib:.2} GiB, peak {peak_commit_gib:.2} GiB at the first resident frame");
        // The frames after the join: what a player sees while the rest streams in (hitch tail).
        let settle = Instant::now();
        let (mut tail_frames, mut tail_slowest, mut tail_over) = (0u32, Duration::ZERO, 0u32);
        while settle.elapsed() < a.settle {
            let f = Instant::now();
            host.frame(&mut present)?;
            let d = f.elapsed();
            tail_slowest = tail_slowest.max(d);
            tail_over += u32::from(d > Duration::from_millis(33));
            tail_frames += 1;
        }
        println!("JOINBENCH {tag}: settle {tail_frames} frames in {:.1} s, slowest {:.0} ms, {tail_over} over 33 ms",
            settle.elapsed().as_secs_f64(), tail_slowest.as_secs_f64() * 1e3);
        grab.borrow_mut().want = true;
        host.frame(&mut present)?;
        let device = host.device().clone();
        let png = a.out.join(format!("case{n}.png"));
        if let Err(e) = save(&grab, &device, &png) {
            println!("JOINBENCH {tag}: dump failed: {e}");
        }
        drop(device);
        let c = Instant::now();
        host.close()?;
        let close_s = c.elapsed().as_secs_f64();
        println!("JOINBENCH {tag}: closed in {close_s:.2} s (close began at {:.1} ms)", (t.elapsed().as_secs_f64() - close_s) * 1e3);
        if let Some(p) = profile {
            let path = a.out.join(format!("profile-{n}.txt"));
            match p.finish(&path) {
                Ok(s) => println!("JOINBENCH {tag}: profile {s} -> {}", path.display()),
                Err(e) => println!("JOINBENCH {tag}: profile failed: {e}"),
            }
        }
        rows.push(serde_json::json!({
            "case": n, "seed": case.seed, "level": case.level, "difficulty": case.difficulty, "class": case.class,
            "join_s": join_s, "open_s": open_s, "prime_s": join_s - open_s, "prime_frames": frames,
            "prime_slowest_ms": slowest.as_secs_f64() * 1e3, "resident": resident, "prime_frame_ms": frame_ms,
            "settle_frames": tail_frames, "settle_slowest_ms": tail_slowest.as_secs_f64() * 1e3, "settle_over_33ms": tail_over,
            "close_s": close_s, "commit_gib": commit_gib, "peak_commit_gib": peak_commit_gib,
            "join_cpu_s": cpu_s, "join_read_mib": read_mib, "join_reads": reads, "warm_stage": stage_row,
        }));
    }
    let index = serde_json::json!({ "extent": [1920, 1080], "process_s": process.elapsed().as_secs_f64(), "warm": a.warm, "cases": rows });
    std::fs::write(a.out.join("bench.json"), serde_json::to_vec_pretty(&index)?)?;
    println!("JOINBENCH done in {:.1} s", process.elapsed().as_secs_f64());
    Ok(())
}
