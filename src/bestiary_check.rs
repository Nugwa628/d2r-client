//! cinema: headless GPU check of the client's Bestiary render view (`presentation/window/world_host/bestiary`).
//!
//! `d2r-client bestiary3d --check DIR [--monsters ID,ID,...]` opens the offline world (Rogue Encampment, fixed seed,
//! Normal, 1920 x 1080), opens the Bestiary page (its catalogue loads during the world open) and selects each monster (MonStats IDs,
//! default `zombie1,fallen1,quillrat1,andariel`) in turn. For each one it writes the frame once the view has drawn the
//! monster for a while: the world frame, the UI list, the render view's frame and its composite under the page's
//! lists, in the window's order. The page opens on Stone. Both `--stage` and `--stages` click the fullscreen
//! Preview Stage drop-down for each entry. `--chaos` is shorthand for `--stage chaos` (Chaos Sanctuary).
//! After the first monster's frame it drags the preview through the window's input path
//! (`presentation::bestiary_input`: press inside, drag, quick release and coast, then two wheel notches) and
//! writes a second frame with the camera the gesture left.
//! The Bestiary's sound mixes into a device-free client mixer hosted as the window hosts its device mixer: the check
//! writes the mix up to that frame and 1.5 s of the monster's A1 attack as WAV and logs their level and voices.
//!
//! `--skill SLOT [--skill-seconds S] [--skill-every N]`: after the first monster's frame, picks its skill in MonStats
//! slot SLOT as the page's skill list does and reads back every Nth frame (default 3) for S seconds of wall time
//! (default 3), in memory so that the PNG encoding does not slow the preview clock; then writes them
//! (`bestiary3d-1-<id>-skill<SLOT>-<k>.png`) with their time since playback began, and logs the page's view status
//! (`view_error`) whenever it changes.
//!
//! `--anim [ID=]CODE[:FRAMES:EVERY]`: after a monster's frame, picks its animation CODE (e.g. `DT`) and reads back
//! every EVERY-th of the next FRAMES drawn frames (default 72 and 6), in memory (at most 64) so that the PNG encoding
//! does not slow the preview clock; then writes them, named with the frame number after the pick, and logs their
//! time since playback began. Repeatable; `ID=` limits a series to that monster (a series without it serves the others).
//! For both series the first drawn pose after loading is the first sample. Loading redraws consume neither
//! the requested frame count nor the playback duration.
//!
//! `--fixed-fps N`: the preview clock advances exactly 1/N s per drawn frame instead of following the wall clock
//! (`BestiaryView::set_capture_now`), so the written frames are evenly spaced whatever the readback and PNG
//! cost; `--anim` then writes each kept frame at once, without the in-memory limit, named and logged with its preview
//! time. For true-speed videos: `--fixed-fps 60 --anim ID=CODE:FRAMES:1`, then encode the PNGs at 60 fps. Each
//! series logs the page's view status whenever it changes and at its end (a skill preview's loading or failure).
//! CODE `SK<n>` picks the skill activity of monstats slot n; several `--anim` series for one ID run in order.
//!
//! `--fit-default-helm` uses the installed default helm for camera bounds even when
//! `D2R_BESTIARY_DEFAULT_HELM=0` removes it from the draw. Explicit part choices still win.
//!
//! `--stage-only`: no world and no page; the viewer's stage ladder alone (`Stage`, `D2R_BESTIARY_STAGE` picks
//! chaos or camp, default chaos; its child is this executable's `bestiary-stage` verb) until its cache is written.
//! `D2R_CLIENT_WORLD_ROOT` names the installed game (default the current directory), as for the window.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use d2r_bestiary_view::bestiary_view::BestiaryView;
use d2r_render::world_frame::{WorldFrameHost, WorldOpenOptions};
use d2r_render::world_host::client::WorldScene;
use d2r_ui::assets::GameReader;
use d2r_ui::overlay::{Overlay, Screen};
use d2r_ui::ui::Input;

mod stage_picker;
#[cfg(test)]
mod paired_controls;
#[cfg(test)]
mod readiness_tests;
#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod helm_fit_tests;

const USAGE: &str = "Usage: d2r-client bestiary3d --check DIR [--monsters ID,ID,...] [--chaos | --stage stone|chaos|act1..act5 | --stages s1,s2,...] [--light-isolation] [--no-gesture] [--no-sound] [--skill SLOT [--skill-seconds S] [--skill-every N]] [--anim [ID=]CODE[:FRAMES:EVERY] ...] [--fixed-fps N] [--fit-default-helm] [--stage-only]";
/// `--fixed-fps` (module note); unset: the wall clock.
static FIXED_FPS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
/// The most frames `--skill` holds in memory before it writes them.
const SKILL_FRAMES_MAX: usize = 64;
/// The world the check opens (and the camp stage's plan).
const SEED: u32 = 0x1300_0001;
const LEVEL: &str = "1";
/// Wall time of the stage-only build.
const STAGE_TIME: Duration = Duration::from_secs(52);
const W: u32 = 1920;
const H: u32 = 1080;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Frames the view draws a monster before its frame is written (its load and the first animation frames).
const DRAWN_FRAMES: u32 = 24;
/// Bound selection and a stalled view independently of any asynchronous load.
const MONSTER_TIME: Duration = Duration::from_secs(7);
/// Same cold draw allowance as the live Bestiary driver. The Stone floor and
/// actor pipelines can both be pending for longer than MONSTER_TIME.
const LOAD_TIME: Duration = Duration::from_secs(30);
/// Additional time for the first complete frame of the live Chaos stage with `--chaos`.
const CHAOS_FIRST: Duration = Duration::from_secs(13);
/// A teardown phase longer than this ends the check (exit 4).
const TEARDOWN_TIME: Duration = Duration::from_secs(6);

/// Deadlines are relative to the start of this selection or activity. Only
/// the first observed load and first ready draw can extend them. A repeated
/// notice, changing progress text or flickering actor cannot keep a run alive.
struct Warmup {
    deadline: Duration,
    saw_load: bool,
    saw_draw: bool,
    drawn: u32,
    status: Option<String>,
    readiness: Option<(bool, bool)>,
}

impl Warmup {
    fn new(extra: Duration) -> Self {
        Self { deadline: MONSTER_TIME + extra, saw_load: false, saw_draw: false, drawn: 0, status: None, readiness: None }
    }

    /// A live Act can still be preparing scenery, and a same-model load
    /// can draw the previous material with clear page status.
    fn observe_frame(&mut self, fr: &Frame<'_>, elapsed: Duration, note: impl FnMut(String)) -> Result<(), String> {
        let view = fr.view.as_ref().ok_or("missing Bestiary render view")?;
        self.observe_redraw(elapsed, &fr.overlay.bestiary, view.capture_scene_ready()?, view.capture_replacement_ready()?, note)
    }

    fn observe_redraw(
        &mut self, elapsed: Duration, page: &d2r_ui::bestiary::Bestiary,
        scene_ready: bool, replacement_ready: bool, mut note: impl FnMut(String),
    ) -> Result<(), String> {
        let readiness = Some((scene_ready, replacement_ready));
        let pending = if page.view_drawn && !replacement_ready { ", actor replacement pending" } else { "" };
        if self.readiness != readiness || self.status != page.view_error {
            self.readiness = readiness;
            self.status = page.view_error.clone();
            note(format!("scene ready {scene_ready}, view status {:?}{pending}", self.status));
        }
        self.observe(elapsed, page.view_attached, page.view_drawn, scene_ready && replacement_ready, page.view_error.as_deref())
            .map_err(|why| format!("{why} after {:.2} s (attached {}, drawn {}, scene ready {scene_ready}, view status {:?}{pending})",
                elapsed.as_secs_f64(), page.view_attached, page.view_drawn, page.view_error))
    }

    fn observe<'a>(&mut self, elapsed: Duration, attached: bool, shown: bool, ready: bool, status: Option<&'a str>) -> Result<(), &'a str> {
        if elapsed > self.deadline {
            return Err("readiness deadline exceeded");
        }
        if !attached {
            self.drawn = 0;
            return Ok(());
        }
        // The page exposes pending work and terminal failures through the
        // same status field. Stone can already show the actor over a blank floor.
        if let Some(line) = status && !line.starts_with("Loading ") && !line.starts_with("Preparing ") {
            return Err(line);
        }
        if status.is_some() || !ready {
            if !self.saw_load {
                self.saw_load = true;
                self.deadline += LOAD_TIME - MONSTER_TIME;
            }
            self.drawn = 0;
        } else if shown {
            if !self.saw_draw {
                self.saw_draw = true;
                self.deadline = self.deadline.max(elapsed + MONSTER_TIME);
            }
            self.drawn += 1;
        } else {
            self.drawn = 0;
        }
        Ok(())
    }
}

#[test]
fn retained_actor_never_starts_a_capture_or_activity() {
    let mut page = d2r_ui::bestiary::Bestiary::default();
    page.view_attached = true;
    page.view_drawn = true;
    let mut wait = Warmup::new(Duration::ZERO);
    for _ in 0..=DRAWN_FRAMES {
        wait.observe_redraw(Duration::ZERO, &page, true, false, |_| {}).unwrap();
        assert_eq!(wait.drawn, 0);
        assert!(!wait.saw_draw);
        assert_eq!(wait.deadline, LOAD_TIME);
    }
    for frame in 1..=DRAWN_FRAMES {
        wait.observe_redraw(MONSTER_TIME, &page, true, true, |_| {}).unwrap();
        assert_eq!(wait.drawn, frame);
    }
}

#[test]
fn replacement_resets_a_streak_without_masking_failures() {
    let mut page = d2r_ui::bestiary::Bestiary::default();
    page.view_attached = true;
    page.view_drawn = true;
    let mut wait = Warmup::new(Duration::ZERO);
    wait.observe_redraw(Duration::ZERO, &page, true, true, |_| {}).unwrap();
    assert_eq!(wait.drawn, 1);
    wait.observe_redraw(Duration::ZERO, &page, true, false, |_| {}).unwrap();
    assert_eq!(wait.drawn, 0);
    page.view_error = Some("Render view: model failed".into());
    let error = wait.observe_redraw(Duration::ZERO, &page, true, false, |_| {}).unwrap_err();
    assert!(error.contains("Render view: model failed"));
}

fn parse_stage_name(v: &str) -> Result<usize, String> {
    stage_picker::STAGES
        .iter()
        .position(|&(name, _)| name == v)
        .ok_or_else(|| format!("unknown stage {v}; {USAGE}"))
}

fn stage_label(idx: usize) -> &'static str {
    stage_picker::STAGES
        .get(idx)
        .map_or("stage", |&(name, _)| name)
}

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut dir = None;
    let mut monsters = vec!["zombie1".to_string(), "fallen1".into(), "quillrat1".into(), "andariel".into()];
    let mut stage_only = false;
    let mut stages: Vec<usize> = Vec::new();
    let mut light_isolation = false;
    let mut fit_default_helm = false;
    let mut gesture = true;
    let mut sound = true;
    let mut skill = None;
    let mut anims: Vec<(Option<String>, AnimSeries)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--stage-only" => stage_only = true,
            "--fixed-fps" => {
                let v = it.next().ok_or("--fixed-fps needs frames per second")?;
                let fps = v.parse::<u32>().ok().filter(|f| (1..=240).contains(f)).ok_or_else(|| format!("--fixed-fps {v}: 1..240"))?;
                let _ = FIXED_FPS.set(fps);
            }
            "--chaos" => stages = vec![1],
            "--light-isolation" => light_isolation = true,
            "--fit-default-helm" => fit_default_helm = true,
            "--no-gesture" => gesture = false,
            "--no-sound" => sound = false,
            "--skill" => {
                let slot = it.next().ok_or("--skill needs a MonStats skill slot")?.parse::<u8>().map_err(|e| format!("--skill: {e}"))?;
                skill = Some(SkillFrames { slot, seconds: 3., every: 3 });
            }
            "--skill-seconds" | "--skill-every" => {
                let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                let frames = skill.as_mut().ok_or_else(|| format!("{a} follows --skill"))?;
                if a == "--skill-seconds" {
                    frames.seconds = v.parse::<f64>().ok().filter(|s| s.is_finite() && *s > 0.).ok_or_else(|| format!("--skill-seconds: invalid {v}"))?;
                } else {
                    frames.every = v.parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| format!("--skill-every: invalid {v}"))?;
                }
            }
            "--anim" => {
                let v = it.next().ok_or("--anim needs a code")?;
                let (id, series) = v.split_once('=').map_or((None, v.as_str()), |(id, s)| (Some(id.to_string()), s));
                anims.push((id, parse_anim(series)?));
            }
            "--stage" => {
                let v = it.next().ok_or("--stage needs a name")?;
                stages = vec![parse_stage_name(v)?];
            }
            "--stages" => {
                let v = it.next().ok_or("--stages needs a comma-separated list")?;
                stages = v
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(parse_stage_name)
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--check" => dir = Some(PathBuf::from(it.next().ok_or("--check needs a directory")?)),
            "--monsters" => monsters = it.next().ok_or("--monsters needs a list")?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other}; {USAGE}").into()),
        }
    }
    let dir = dir.ok_or(USAGE)?;
    d2r_bestiary_view::stage::host(SEED, LEVEL);
    if stage_only {
        return stage_check(&dir).map_err(|e| format!("bestiary3d stage check failed: {e}").into());
    }
    crate::play::open_assets()?;
    let overlay = Overlay::new(Box::new(GameReader::new()?), None)?;
    check(&dir, overlay, &monsters, &stages, light_isolation, gesture, sound, skill, &anims, fit_default_helm).map_err(|e| format!("bestiary3d check failed: {e}").into())
}

/// An animation series: the picker code, the frames drawn after the pick and the write interval.
struct AnimSeries {
    code: String,
    frames: u32,
    every: u32,
}

fn parse_anim(v: &str) -> Result<AnimSeries, String> {
    let mut parts = v.split(':');
    let code = parts.next().filter(|c| !c.is_empty()).ok_or(format!("--anim {v}: empty code"))?.to_string();
    let num = |p: Option<&str>, default: u32| p.map_or(Ok(default), |n| n.parse::<u32>().map_err(|e| format!("--anim {v}: {e}")));
    let (frames, every) = (num(parts.next(), 72)?, num(parts.next(), 6)?);
    if every == 0 || frames == 0 || parts.next().is_some() {
        return Err(format!("--anim {v}: CODE[:FRAMES:EVERY] with FRAMES, EVERY > 0"));
    }
    Ok(AnimSeries { code, frames, every })
}

/// Picks `a.code` for the selected monster and writes every `a.every`-th of the next `a.frames` frames.
fn anim_series(t0: Instant, log: &mut Vec<String>, dir: &Path, fr: &mut Frame<'_>, prefix: &str, a: &AnimSeries) -> Result<(), String> {
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    #[cfg(test)]
    if paired_controls::active() {
        // Align the first ready sample before picking. Loading redraws restore this clock.
        let (_, n) = fr.clock.as_mut().expect("fixed capture clock");
        *n = paired_controls::align_pick(*n);
    }
    let selected = match a.code.strip_prefix("SK").and_then(|n| n.parse::<u8>().ok()) {
        Some(slot) => fr.overlay.bestiary.pick_skill(slot),
        None => fr.overlay.bestiary.pick_anim(&a.code),
    };
    if !selected {
        say(t0, log, format!("{prefix}: animation {} not available", a.code));
        return Ok(());
    }
    let picked = fr.clock.map(|(_, n)| n);
    let mut first = fr.first_activity_frame(t0, log, &format!("{prefix}: {}", a.code), &idle, a.every == 1)?;
    let start = Instant::now();
    let mut held = Vec::new();
    // monster-fx3: the page's view status (skill preview loading, unavailable) per series, as `--skill` logs it.
    let mut status = None;
    for k in 1..=a.frames {
        let write = k % a.every == 0 && (picked.is_some() || held.len() < SKILL_FRAMES_MAX);
        let rgba = if k == 1 { first.take() } else { fr.step(idle.clone(), write)?.1 };
        if fr.overlay.bestiary.view_error != status {
            status = fr.overlay.bestiary.view_error.clone();
            say(t0, log, format!("{prefix}: {} frame {k}: view status {status:?}", a.code));
        }
        let Some(rgba) = rgba.filter(|_| write) else { continue };
        match (picked, fr.clock, FIXED_FPS.get()) {
            (Some(p), Some((_, n)), Some(fps)) => {
                // Fixed clock: write at once (the PNG cost does not move the preview clock).
                let at = (n - p) as f64 / f64::from(*fps);
                #[cfg(test)]
                if paired_controls::active() {
                    assert_eq!(n - p, u64::from(k));
                    assert_eq!((p + 1) % 3, 0);
                    assert!(fr.overlay.bestiary.view_drawn);
                    assert_eq!(rgba.len(), (W * H * 4) as usize);
                    assert_eq!(*fps, 60);
                    let ns = paired_controls::activity_time(p, n).as_nanos();
                    println!("FX_PAIR file={prefix}-{}-{k:03}.png ui_frame={} serial={} activity_ns={ns} extent={W}x{H} format={FORMAT:?}",
                        a.code, fr.view.as_ref().unwrap().ui_frame(), fr.overlay.bestiary.preview_serial());
                }
                let path = dir.join(format!("{prefix}-{}-{k:03}.png", a.code));
                d2r_cinema::save_png(&path, &rgba, W, H)?;
                say(t0, log, format!("{prefix}: {} frame {k} ({at:.3} s preview time after the pick); wrote {}", a.code, path.display()));
            }
            _ => held.push((k, start.elapsed().as_secs_f64(), rgba)),
        }
    }
    say(t0, log, format!("{prefix}: {} final view status {status:?}", a.code));
    for (k, at, rgba) in held {
        let path = dir.join(format!("{prefix}-{}-{k:03}.png", a.code));
        d2r_cinema::save_png(&path, &rgba, W, H)?;
        say(t0, log, format!("{prefix}: {} frame {k} ({at:.3} s since playback began); wrote {}", a.code, path.display()));
    }
    Ok(())
}

fn world_root() -> PathBuf {
    std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
}

impl Target {
    fn new(device: &wgpu::Device) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("bestiary3d check target"),
            size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor { label: Some("bestiary3d check readback"), size: u64::from(W * H * 4), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        Self { texture, view, readback }
    }

    fn read(&self, device: &wgpu::Device) -> Result<Vec<u8>, String> {
        let slice = self.readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let _ = device.poll(wgpu::PollType::Poll);
            match rx.try_recv() {
                Ok(r) => break r.map_err(|e| format!("map: {e}"))?,
                Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => return Err(format!("read-back: {e:?}")),
            }
        }
        let rgba = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?.to_vec();
        self.readback.unmap();
        Ok(rgba)
    }
}

fn say(t0: Instant, log: &mut Vec<String>, line: String) {
    // Redirected stdout can block. Both records must describe the same instant.
    let (console, record) = say_lines(t0.elapsed(), &line);
    println!("{console}");
    log.push(record);
}

fn say_lines(elapsed: Duration, line: &str) -> (String, String) {
    let seconds = elapsed.as_secs_f64();
    (format!("bestiary3d {seconds:6.2} s: {line}"), format!("{seconds:6.2} s {line}"))
}

#[test]
fn say_uses_one_timestamp_for_stdout_and_log() {
    let (console, record) = say_lines(Duration::from_millis(9_996), "camera fit: default helm");
    assert_eq!(console, "bestiary3d  10.00 s: camera fit: default helm");
    assert_eq!(record, " 10.00 s camera fit: default helm");
}

/// What one frame of the check draws with (the window's objects).
struct Frame<'a> {
    host: WorldScene,
    overlay: Overlay,
    view: Option<BestiaryView>,
    fit_default_helm: bool,
    renderer: d2r_ui::gpu::Renderer,
    frame_presenter: d2r_render::display_capture::FramePresenter,
    target: Target,
    device: wgpu::Device,
    queue: wgpu::Queue,
    root: &'a Path,
    pointer: crate::presentation::bestiary_input::PreviewPointer,
    sound: Option<Sound>,
    /// `--fixed-fps`: the preview clock's origin and the frames drawn since.
    clock: Option<(Instant, u64)>,
}

const RATE: u32 = 48_000;

/// The client mixer the Bestiary's sound mixes into, hosted as `item_sounds::open_output` hosts the device's mixer
/// (`audio::host`), with the installed voice caps; device-free here: the check pulls the mix at the wall
/// clock, measures it and writes it as WAV.
struct Sound {
    audio: d2r_bestiary_view::Audio,
    mixer: d2r_audio::mix::Shared,
    pulled: Instant,
    samples: Vec<f32>,
    max_active: usize,
}

impl Sound {
    fn open() -> Result<Self, String> {
        let files = d2r_assets::gamefiles::active().ok_or("no active game files")?;
        let read = move |rel: &str| files.read(rel).map_err(|e| e.0);
        let caps = d2r_audio::items::play::ItemPlayer::voice_caps(&read)?;
        let mixer: d2r_audio::mix::Shared = std::sync::Arc::new(std::sync::Mutex::new(d2r_audio::mix::Mixer::new(RATE, caps)));
        d2r_bestiary_view::audio::host(Some(mixer.clone()));
        Ok(Self { audio: Default::default(), mixer, pulled: Instant::now(), samples: Vec::new(), max_active: 0 })
    }

    /// The mix since the last pull (as a device callback takes it).
    fn pull(&mut self) -> Result<(), String> {
        let frames = (self.pulled.elapsed().as_secs_f64() * f64::from(RATE)) as usize;
        if frames == 0 {
            return Ok(());
        }
        self.pulled += Duration::from_secs_f64(frames as f64 / f64::from(RATE));
        let mut m = self.mixer.lock().map_err(|_| "the mixer lock is poisoned")?;
        self.max_active = self.max_active.max(m.active());
        let out = m.pull(frames)?;
        drop(m);
        self.samples.extend_from_slice(&out);
        Ok(())
    }

    /// Peak, RMS and the most voices of the mix since the last take; writes it to `path` (16-bit stereo WAV).
    fn take(&mut self, path: &Path) -> Result<String, String> {
        let samples = std::mem::take(&mut self.samples);
        let active = std::mem::take(&mut self.max_active);
        let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
        let rms = (samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / samples.len().max(1) as f64).sqrt();
        let data: Vec<u8> = samples.iter().flat_map(|s| ((s.clamp(-1., 1.) * 32767.) as i16).to_le_bytes()).collect();
        let mut wav = Vec::with_capacity(44 + data.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for v in [16u32.to_le_bytes(), [1, 0, 2, 0], RATE.to_le_bytes(), (RATE * 4).to_le_bytes(), [4, 0, 16, 0]] {
            wav.extend_from_slice(&v);
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(format!("{:.2} s of mix, peak {peak:.3}, RMS {rms:.4}, at most {active} voices; wrote {}", samples.len() as f64 / 2. / f64::from(RATE), path.display()))
    }
}

impl Frame<'_> {
    /// Keep the first ready pose itself, including a one-frame event at t=0.
    /// Poll through the real frame path without spending fixed preview ticks
    /// or mapping the readback buffer for a loading screen.
    fn first_activity_frame(&mut self, t0: Instant, log: &mut Vec<String>, label: &str, idle: &Input, dump: bool) -> Result<Option<Vec<u8>>, String> {
        let start = Instant::now();
        let mut wait = Warmup::new(Duration::ZERO);
        let picked = self.clock;
        let mut n = 0;
        loop {
            self.draw(idle.clone(), dump)?;
            wait.observe_frame(self, start.elapsed(), |state| say(t0, log, format!("{label} warm-up frame {n}: {state}")))
                .map_err(|why| format!("{label} warm-up failed: {why}"))?;
            if wait.drawn > 0 {
                say(t0, log, format!("{label} ready after {n} loading frames ({:.2} s)", start.elapsed().as_secs_f64()));
                return dump.then(|| self.target.read(&self.device)).transpose();
            }
            self.clock = picked;
            n += 1;
        }
    }

    fn step(&mut self, input: Input, dump: bool) -> Result<(bool, Option<Vec<u8>>), String> {
        self.draw(input, dump)?;
        let rgba = dump.then(|| self.target.read(&self.device)).transpose()?;
        Ok((self.overlay.bestiary.view_drawn, rgba))
    }

    /// One redraw in the window's order: the world frame, the preview's pointer routing and the UI list, the render
    /// view's frame, the UI encode and the composite. Keep the UI list for the stage picker's hit testing.
    fn draw(&mut self, mut input: Input, dump: bool) -> Result<d2r_ui::draw::DrawList, String> {
        let Frame { host, overlay, view, fit_default_helm, renderer, frame_presenter, target, device, queue, root, pointer, sound, clock } = self;
        {
            let mut present = |d: &wgpu::Device, q: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, tex: &wgpu::Texture| {
                frame_presenter.present(d, q, enc, tex, &target.texture);
            };
            host.frame(&mut present)?;
        }
        pointer.route(overlay, &mut input, [W, H], Instant::now());
        let mut out = overlay.frame(&input, W, H);
        let status = d2r_bestiary_view::ui::PreviewStatus::from_page(overlay);
        let Some((scene, focus)) = host.bestiary_scene() else { return Err("the world host has no Bestiary scene".into()) };
        let bv = view.get_or_insert_with(|| {
            let mut v = BestiaryView::new(FORMAT);
            if *fit_default_helm {
                v = v.with_default_helm_fit();
            }
            v.prepare_ui(&scene.dev.device, &scene.dev.queue);
            v
        });
        if let Some(fps) = FIXED_FPS.get() {
            let (origin, n) = clock.get_or_insert_with(|| (Instant::now(), 0));
            *n += 1;
            bv.set_capture_now(Some(*origin + Duration::from_secs_f64(*n as f64 / f64::from(*fps))));
        }
        if let Some(s) = sound.as_mut() {
            s.audio.before_view(overlay, focus); // the window's order (world_host/bestiary.rs)
        }
        d2r_bestiary_view::frame(overlay, bv, root, scene, focus)?;
        let submitted_status = status.refresh(overlay, &mut out.list)?;
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bestiary3d check UI") });
        renderer.encode(device, queue, &mut enc, &target.view, &out.list, overlay.glyphs(), W, H);
        bv.composite(device, queue, &mut enc, &target.view, &out.list, overlay.glyphs(), W, H);
        if dump {
            enc.copy_texture_to_buffer(
                target.texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo { buffer: &target.readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: Some(H) } },
                wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            );
        }
        queue.submit([enc.finish()]);
        if std::env::var_os("D2R_DECAL_TRACE").is_some() {
            println!("bestiary3d overlay ui_frame={} serial={} copy={dump} status={submitted_status:?}",
                bv.ui_frame(), overlay.bestiary.preview_serial());
        }
        bv.presented();
        if let Some(s) = sound.as_mut() {
            s.pull()?;
        }
        Ok(out.list)
    }

    /// The preview camera (yaw in degrees, tilt in degrees, zoom).
    fn camera(&self) -> Option<(f32, f32, f32)> {
        self.overlay.bestiary.preview_request().map(|r| {
            let v = r.viewport();
            (v.yaw.to_degrees(), v.tilt_deg, v.zoom)
        })
    }
}

#[derive(Clone, Copy)]
struct SkillFrames {
    slot: u8,
    seconds: f64,
    every: u32,
}

#[allow(clippy::too_many_arguments)]
fn check(dir: &Path, mut overlay: Overlay, monsters: &[String], stages: &[usize], light_isolation: bool, do_gesture: bool, do_sound: bool, skill: Option<SkillFrames>, anims: &[(Option<String>, AnimSeries)], fit_default_helm: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t0 = Instant::now();
    let mut log = Vec::new();
    let root = world_root();
    // The page loads its catalogue off the frame thread from its first frame; start it before the long world open.
    overlay.open(Screen::Bestiary);
    let _ = overlay.frame(&Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() }, W, H);
    let open = WorldOpenOptions { root: root.clone(), extent: [W, H], backend: crate::presentation::WORLD_BACKEND.into(), seed: SEED, level: LEVEL.into(), difficulty: "0".into() };
    let host = WorldScene::open(open)?;
    let (device, queue) = {
        let (_, d, q) = WorldFrameHost::device(&host);
        (d.clone(), q.clone())
    };
    say(t0, &mut log, format!("world open: {} ({:?}); stage {:?}", device.adapter_info().name, device.adapter_info().backend, std::env::var("D2R_BESTIARY_STAGE").ok()));
    let target = Target::new(&device);
    let renderer = d2r_ui::gpu::Renderer::new(&device, &queue, FORMAT);
    if fit_default_helm {
        say(t0, &mut log, "camera fit: default helm".to_owned());
    }
    let mut fr = Frame { host, overlay, view: None, fit_default_helm, renderer, frame_presenter: Default::default(), target, device, queue, root: &root, pointer: Default::default(), sound: None, clock: None };
    fr.sound = match Sound::open() {
        Ok(s) => Some(s),
        Err(e) => {
            say(t0, &mut log, format!("sound: not checked ({e})"));
            None
        }
    };
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    let mut results = Vec::new();
    let multi_stage = stages.len() > 1;
    let run_stages: Vec<Option<usize>> = if stages.is_empty() { vec![None] } else { stages.iter().copied().map(Some).collect() };
    let mut did_isolation = false;
    for (si, stage) in run_stages.into_iter().enumerate() {
        if let Some(st) = stage {
            let pick = stage_picker::pick(st, |input| {
                let list = fr.draw(input, false)?;
                stage_picker::Page::read(&fr.overlay, &list)
            })?;
            say(t0, &mut log, pick);
        }
        // The Bestiary page, one monster after another on this stage.
        for (i, id) in monsters.iter().enumerate() {
            let mut selected = false;
            let mut written = None;
            let start = Instant::now();
            let mut wait = Warmup::new(if stage.is_some_and(|s| s > 0) && i == 0 { CHAOS_FIRST } else { Duration::ZERO });
            let target_frames = if stage.is_some_and(|s| s >= 2) { 12 } else { DRAWN_FRAMES };
            for n in 0.. {
                if start.elapsed() > wait.deadline {
                    break;
                }
                if !selected {
                    selected = fr.overlay.bestiary.select_by_name(id);
                    if selected {
                        say(t0, &mut log, format!("{id}: selected at frame {n}"));
                    }
                }
                let (_, rgba) = fr.step(idle.clone(), selected && wait.drawn + 1 >= target_frames)?;
                // Never grant the opening actor's load budget to an unknown ID.
                if !selected { continue; }
                if let Err(reason) = wait.observe_frame(&fr, start.elapsed(), |state| say(t0, &mut log, format!("{id}: warm-up frame {n}: {state}"))) {
                    say(t0, &mut log, format!("{id}: warm-up failed: {reason}"));
                    break;
                }
                let drawn = wait.drawn;
                if let Some(rgba) = rgba.filter(|_| drawn >= target_frames) {
                    let fname = if multi_stage {
                        format!("bestiary3d-{}-{id}.png", stage.map_or("stone", stage_label))
                    } else {
                        format!("bestiary3d-{}-{id}.png", i + 1)
                    };
                    let path = dir.join(fname);
                    d2r_cinema::save_png(&path, &rgba, W, H)?;
                    say(t0, &mut log, format!("{id}: drawn {drawn} frames by frame {n} ({:.1} s, world resident {}); wrote {}", start.elapsed().as_secs_f64(), fr.host.resident(), path.display()));
                    written = Some(path);
                    break;
                }
            }
            if written.is_none() {
                say(t0, &mut log, format!("{id}: NOT drawn in {} s (selected {selected}, view_attached {})", start.elapsed().as_secs(), fr.overlay.bestiary.view_attached));
            }
            if light_isolation && !did_isolation && written.is_some() && stage.is_some_and(|s| s >= 2) {
                did_isolation = true;
                check_light_isolation(t0, &mut log, dir, &mut fr, id, stage.map_or("act", stage_label))?;
            }
            // Every series named for this monster, in order; otherwise the first unnamed one.
            let mut series: Vec<&AnimSeries> = anims.iter().filter(|(only, _)| only.as_deref() == Some(id.as_str())).map(|(_, a)| a).collect();
            if series.is_empty() {
                series.extend(anims.iter().find(|(only, _)| only.is_none()).map(|(_, a)| a));
            }
            if written.is_some() {
                let prefix = format!("bestiary3d-{}-{id}", if multi_stage { stage.map_or("stone", stage_label).to_string() } else { (i + 1).to_string() });
                for (index, a) in series.iter().enumerate() {
                    // Preserve the first capture when replaying a named activity after Neutral.
                    let repeats = series[..index].iter().filter(|previous| previous.code == a.code).count();
                    let name = if repeats == 0 { prefix.clone() } else { format!("{prefix}-repeat{repeats}") };
                    anim_series(t0, &mut log, dir, &mut fr, &name, a)?;
                }
            }
            if si == 0 && i == 0 && written.is_some() {
                if let Some(skill) = skill {
                    skill_frames(t0, &mut log, dir, &mut fr, id, skill)?;
                }
                if do_gesture {
                    gesture(t0, &mut log, dir, &mut fr, id)?;
                }
                if do_sound {
                    sounds(t0, &mut log, dir, &mut fr, id)?;
                }
            }
            results.push((format!("{}:{id}", stage.map_or("default", stage_label)), written.is_some()));
        }
    }
    let ok = results.iter().filter(|(_, w)| *w).count();
    say(t0, &mut log, format!("{ok} of {} monsters drawn", results.len()));
    std::fs::write(dir.join("bestiary3d-check.log"), log.join("\n") + "\n").map_err(|e| e.to_string())?;
    // Time each teardown phase and end the check with exit 4 if a phase exceeds TEARDOWN_TIME.
    // Log live threads before and after the world closes to check for outstanding cast builders.
    println!("bestiary3d teardown: the threads before it (busy = CPU cycles in 1 s):");
    threads::dump();
    let phase = std::sync::Arc::new(std::sync::Mutex::new(("drop the render view", Instant::now())));
    {
        let phase = phase.clone();
        let _ = std::thread::Builder::new().name("bestiary3d check teardown watch".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_millis(100));
            let (name, since) = *phase.lock().unwrap_or_else(|e| e.into_inner());
            if since.elapsed() > TEARDOWN_TIME {
                println!("bestiary3d teardown: \"{name}\" blocked for {} s; the live threads (busy = CPU cycles in 1 s):", TEARDOWN_TIME.as_secs());
                threads::dump();
                println!("bestiary3d teardown: exit 4");
                std::process::exit(4);
            }
        });
    }
    let next = |name: &'static str| {
        let mut p = phase.lock().unwrap_or_else(|e| e.into_inner());
        println!("bestiary3d teardown: \"{}\" took {:.2} s", p.0, p.1.elapsed().as_secs_f64());
        *p = (name, Instant::now());
    };
    let Frame { host, overlay, view, renderer, frame_presenter, target, device, queue, root: _, pointer: _, sound, clock: _, .. } = fr;
    drop(view);
    next("close the world");
    Box::new(host).close_world()?;
    next("list the threads after the world close");
    threads::dump();
    next("drop the page and the sound");
    drop((overlay, sound));
    next("drop the UI renderer, the present op and the target");
    drop((renderer, frame_presenter, target));
    next("drop the last device and queue handles");
    drop((device, queue));
    next("return (process exit)");
    if ok == results.len() { Ok(()) } else { Err(format!("{} monster(s) not drawn", results.len() - ok)) }
}

/// BE12.scene-light verification: compares monster brightness 0% vs 300% at 16 HD on a cinematic act
/// stage, writing both frames and reporting center-monster vs background-scenery luma deltas.
fn check_light_isolation(t0: Instant, log: &mut Vec<String>, dir: &Path, fr: &mut Frame<'_>, id: &str, stage: &str) -> Result<(), String> {
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    let mut capture = |pct: i32| -> Result<Vec<u8>, String> {
        fr.overlay.bestiary.set_monster_lighting(pct, 16);
        for _ in 0..3 {
            fr.step(idle.clone(), false)?;
        }
        let (_, rgba) = fr.step(idle.clone(), true)?;
        let rgba = rgba.ok_or("light isolation readback missing")?;
        let path = dir.join(format!("bestiary3d-{stage}-{id}-mlight{pct}.png"));
        d2r_cinema::save_png(&path, &rgba, W, H)?;
        Ok(rgba)
    };
    let dark = capture(0)?;
    let bright = capture(300)?;
    fr.overlay.bestiary.set_monster_lighting(100, 16);
    let patch_delta = |x0: u32, y0: u32, x1: u32, y1: u32| -> (f64, f64) {
        let mut diffs = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
        let mut sum = 0.0f64;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y * W + x) * 4) as usize;
                let luma = |buf: &[u8]| 0.2126 * f64::from(buf[idx]) + 0.7152 * f64::from(buf[idx + 1]) + 0.0722 * f64::from(buf[idx + 2]);
                let d = luma(&bright) - luma(&dark);
                sum += d;
                diffs.push(d);
            }
        }
        diffs.sort_by(f64::total_cmp);
        let med = diffs.get(diffs.len() / 2).copied().unwrap_or(0.0);
        (med, sum / diffs.len().max(1) as f64)
    };
    // Center monster torso region vs upper-left clear scenery patch (between left rail x=402 and monster).
    let (mon_med, mon_mean) = patch_delta(880, 420, 1040, 720);
    let (bg_med, bg_mean) = patch_delta(560, 180, 740, 360);
    say(
        t0,
        log,
        format!(
            "BE12.scene-light isolation {stage}/{id} (0% vs 300% @16HD): monster_center median={mon_med:+.2} mean={mon_mean:+.2}, scenery_bg median={bg_med:+.2} mean={bg_mean:+.2}"
        ),
    );
    Ok(())
}

/// The preview's mouse orbit and zoom through the window's input path (`bestiary_input`): a press at the
/// preview's centre, a drag of 12 frames (+24 px x, +3 px y per frame), a quick release (the coast runs on), then two
/// wheel notches over the preview. Writes the frame after it and logs the camera before and after each part.
fn gesture(t0: Instant, log: &mut Vec<String>, dir: &Path, fr: &mut Frame<'_>, id: &str) -> Result<(), String> {
    let Some(v) = fr.overlay.bestiary.preview_request().map(|r| r.viewport()) else {
        say(t0, log, "gesture: no preview".into());
        return Ok(());
    };
    let c = [v.visible.x + v.visible.w * 0.5, v.visible.y + v.visible.h * 0.5];
    let at = |dx: f32, dy: f32| [c[0] + dx, c[1] + dy];
    let base = Input { cursor: c, dt: 1. / 60., ..Default::default() };
    let before = fr.camera();
    fr.step(Input { down: true, pressed: true, ..base.clone() }, false)?;
    for k in 1..=12 {
        fr.step(Input { cursor: at(24. * k as f32, 3. * k as f32), down: true, ..base.clone() }, false)?;
    }
    let end = at(24. * 12., 36.);
    fr.step(Input { cursor: end, released: true, ..base.clone() }, false)?;
    let after_drag = fr.camera();
    for _ in 0..14 {
        fr.step(Input { cursor: end, ..base.clone() }, false)?; // the coast (0.18 s)
    }
    let after_coast = fr.camera();
    fr.step(Input { wheel: 2, ..base.clone() }, false)?;
    for _ in 0..8 {
        fr.step(base.clone(), false)?;
    }
    let after_wheel = fr.camera();
    // The viewer's W / S zoom keys through the window's key path (`key_state` for every key event, `take_key` for
    // the press the menu does not see): S held for 10 frames (zoom out), then a W press released before the next
    // frame (one tap).
    const VK_W: u16 = b'W' as u16;
    const VK_S: u16 = b'S' as u16;
    fr.pointer.key_state(VK_S, true);
    let took_s = fr.pointer.take_key(&fr.overlay, VK_S);
    for _ in 0..10 {
        fr.step(base.clone(), false)?;
    }
    fr.pointer.key_state(VK_S, false);
    let after_s = fr.camera();
    fr.pointer.key_state(VK_W, true);
    let took_w = fr.pointer.take_key(&fr.overlay, VK_W);
    fr.pointer.key_state(VK_W, false);
    fr.step(base.clone(), false)?;
    let after_w = fr.camera();
    let (_, rgba) = fr.step(base.clone(), true)?;
    let after = fr.camera();
    let path = dir.join(format!("bestiary3d-1-{id}-orbit.png"));
    if let Some(rgba) = rgba {
        d2r_cinema::save_png(&path, &rgba, W, H)?;
    }
    let f = |c: Option<(f32, f32, f32)>| c.map_or("none".to_string(), |(y, t, z)| format!("yaw {y:.1} deg, tilt {t:.2} deg, zoom {z:.3}"));
    say(t0, log, format!("gesture at {c:?}: before {}; after the drag {}; after the coast {}; after 2 wheel notches {}; after S held 10 frames (taken {took_s}) {}; after one W tap (taken {took_w}) {}; last {}; wrote {}", f(before), f(after_drag), f(after_coast), f(after_wheel), f(after_s), f(after_w), f(after), path.display()));
    Ok(())
}

/// The Bestiary's sound on the client mixer: the mix from the page's first frame to here (the selection and its
/// neutral clip and, on an Act stage, its cinematic ambience), then the monster's A1 attack for 1.5 s (its animation
/// sounds), then its first skill the page lists for 4 s (its source load and the skill preview cues).
fn sounds(t0: Instant, log: &mut Vec<String>, dir: &Path, fr: &mut Frame<'_>, id: &str) -> Result<(), String> {
    let Some(s) = fr.sound.as_mut() else { return Ok(()) };
    let line = s.take(&dir.join(format!("bestiary3d-1-{id}-NU.wav")))?;
    say(t0, log, format!("sound {id} NU: {line}"));
    let picked = fr.overlay.bestiary.pick_anim("A1");
    let start = Instant::now();
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    while start.elapsed() < Duration::from_millis(1500) {
        fr.step(idle.clone(), false)?;
    }
    let Some(s) = fr.sound.as_mut() else { return Ok(()) };
    let line = s.take(&dir.join(format!("bestiary3d-1-{id}-A1.wav")))?;
    say(t0, log, format!("sound {id} A1 (picked {picked}): {line}"));
    let Some(slot) = (0..8u8).find(|&slot| fr.overlay.bestiary.pick_skill(slot)) else {
        say(t0, log, format!("sound {id}: the page lists no skill"));
        return Ok(());
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(4000) {
        fr.step(idle.clone(), false)?;
    }
    let Some(s) = fr.sound.as_mut() else { return Ok(()) };
    let line = s.take(&dir.join(format!("bestiary3d-1-{id}-skill{slot}.wav")))?;
    say(t0, log, format!("sound {id} skill slot {slot}: {line}"));
    Ok(())
}

/// `--skill`: the monster's skill in MonStats slot `slot`, every `every`-th frame read back for `seconds` of wall time.
fn skill_frames(t0: Instant, log: &mut Vec<String>, dir: &Path, fr: &mut Frame<'_>, id: &str, skill: SkillFrames) -> Result<(), String> {
    let SkillFrames { slot, seconds, every } = skill;
    if !fr.overlay.bestiary.pick_skill(slot) {
        return Err(format!("{id}: the page lists no skill in MonStats slot {slot}"));
    }
    say(t0, log, format!("skill {id} slot {slot}: picked; reading every {every}th frame for {seconds} s"));
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    let mut first = fr.first_activity_frame(t0, log, &format!("skill {id} slot {slot}"), &idle, true)?;
    let start = Instant::now();
    let mut frames = Vec::new();
    let mut status = None;
    let mut n = 0u32;
    while n == 0 || start.elapsed().as_secs_f64() < seconds {
        let dump = n % every == 0 && frames.len() < SKILL_FRAMES_MAX;
        let rgba = if n == 0 { first.take() } else { fr.step(idle.clone(), dump)?.1 };
        let t = start.elapsed().as_secs_f64();
        if let Some(rgba) = rgba {
            frames.push((n, t, rgba));
        }
        if fr.overlay.bestiary.view_error != status {
            status = fr.overlay.bestiary.view_error.clone();
            say(t0, log, format!("skill {id} slot {slot} frame {n} at {t:.3} s: view status {status:?}"));
        }
        n += 1;
    }
    say(t0, log, format!("skill {id} slot {slot}: {n} frames drawn in {:.3} s, {} read back; final view status {status:?}", start.elapsed().as_secs_f64(), frames.len()));
    for (k, (n, t, rgba)) in frames.iter().enumerate() {
        let path = dir.join(format!("bestiary3d-1-{id}-skill{slot}-{k:03}.png"));
        d2r_cinema::save_png(&path, rgba, W, H)?;
        say(t0, log, format!("skill {id} slot {slot}: frame {n} at {t:.3} s; wrote {}", path.display()));
    }
    Ok(())
}

/// `--stage-only`: the page's backdrop stage alone until its cache is written (its child is this executable's
/// `bestiary-stage` verb), so that a later check with the same executable finds it ready.
fn stage_check(dir: &Path) -> Result<(), String> {
    use d2r_bestiary_view::bestiary_stage::{cache_root, Stage, Status};
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t0 = Instant::now();
    let mut log = Vec::new();
    let root = world_root();
    let mut stage = Stage::default();
    let mut said = String::new();
    let mut result = Err(format!("the stage was not built in {} s", STAGE_TIME.as_secs()));
    while t0.elapsed() < STAGE_TIME {
        match stage.step([0.; 3], &root) {
            Status::Off => {
                result = Err("the stage is off (D2R_BESTIARY_STAGE)".into());
                break;
            }
            Status::Failed => {
                result = Err("the stage build failed (see child.log in the stage cache)".into());
                break;
            }
            Status::Wait(line) => {
                if line.split('(').next() != said.split('(').next() {
                    say(t0, &mut log, line.clone());
                }
                said = line;
            }
            Status::Ready(m) => {
                let cache = cache_root().join(&m.request.key);
                if cache.join("meta.json").exists() {
                    let levels: Vec<String> = m.levels.iter().map(|l| format!("{} (half {:.1}, {} frames waited, settled {})", l.colour, l.half, l.frames_waited, l.settled)).collect();
                    say(t0, &mut log, format!("stage ready: {} levels {levels:?}, floor {:?}, build {:.1} s, cache {}", m.levels.len(), m.s_floor, m.build_s, cache.display()));
                    for l in &m.levels {
                        let _ = std::fs::copy(cache.join(&l.colour), dir.join(format!("stage-{}", l.colour)));
                    }
                    result = Ok(());
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if let Err(e) = &result {
        say(t0, &mut log, e.clone());
    }
    std::fs::write(dir.join("bestiary3d-stage.log"), log.join("\n") + "\n").map_err(|e| e.to_string())?;
    result
}

/// The teardown watchdog logs thread names and CPU cycles over one second using Toolhelp32,
/// `GetThreadDescription` and `QueryThreadCycleTime`.
#[cfg(windows)]
mod threads {
    use std::ffi::c_void;
    #[repr(C)]
    struct ThreadEntry32 {
        size: u32,
        usage: u32,
        thread: u32,
        owner: u32,
        base_pri: i32,
        delta_pri: i32,
        flags: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Thread32First(snap: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn Thread32Next(snap: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> *mut c_void;
        fn GetThreadDescription(thread: *mut c_void, name: *mut *mut u16) -> i32;
        fn QueryThreadCycleTime(thread: *mut c_void, cycles: *mut u64) -> i32;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn GetCurrentProcessId() -> u32;
    }
    const SNAPTHREAD: u32 = 0x4;
    const QUERY_LIMITED: u32 = 0x0800;

    fn ids() -> Vec<u32> {
        let mut out = Vec::new();
        // SAFETY: documented Toolhelp32 calls; the entry carries its size; the snapshot is closed.
        unsafe {
            let pid = GetCurrentProcessId();
            let snap = CreateToolhelp32Snapshot(SNAPTHREAD, 0);
            if snap.is_null() || snap as isize == -1 {
                return out;
            }
            let mut e = ThreadEntry32 { size: std::mem::size_of::<ThreadEntry32>() as u32, usage: 0, thread: 0, owner: 0, base_pri: 0, delta_pri: 0, flags: 0 };
            let mut more = Thread32First(snap, &mut e) != 0;
            while more {
                if e.owner == pid {
                    out.push(e.thread);
                }
                more = Thread32Next(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    fn sample(tid: u32) -> (String, Option<u64>) {
        // SAFETY: a limited-information handle of a thread of this process, closed here; the description buffer is
        // freed with LocalFree as documented.
        unsafe {
            let h = OpenThread(QUERY_LIMITED, 0, tid);
            if h.is_null() {
                return (String::new(), None);
            }
            let mut name = String::new();
            let mut p: *mut u16 = std::ptr::null_mut();
            if GetThreadDescription(h, &mut p) >= 0 && !p.is_null() {
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                name = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                LocalFree(p.cast());
            }
            let mut c = 0u64;
            let cycles = (QueryThreadCycleTime(h, &mut c) != 0).then_some(c);
            CloseHandle(h);
            (name, cycles)
        }
    }

    pub(super) fn dump() {
        let first: Vec<(u32, String, Option<u64>)> = ids().into_iter().map(|t| { let (n, c) = sample(t); (t, n, c) }).collect();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let mut rows: Vec<(u64, u32, String)> = first
            .into_iter()
            .map(|(t, n, c)| (sample(t).1.zip(c).map_or(0, |(b, a)| b.saturating_sub(a)), t, n))
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        for (busy, tid, name) in &rows {
            println!("bestiary3d thread {tid:>6} busy {:>8.1} Mcycles  {}", *busy as f64 / 1e6, if name.is_empty() { "(unnamed)" } else { name });
        }
        println!("bestiary3d {} threads", rows.len());
    }
}
#[cfg(not(windows))]
mod threads {
    pub(super) fn dump() {}
}

#[cfg(test)]
mod stage_decals_tests {
    /// decal-receiver 1211 regression for `d2r-bestiary-view` (its lib has no test target, so the check lives here)
    /// (SOURCE, installed game files): the character-select ground is authored Standard
    /// models, and every ground model placement of the shared frontend preset carries lightMask bit 16, the decal
    /// receiver bit. A ground decal on the act stages must therefore reach the stage Standard window (the decal
    /// receiver pair, `scene_shadows`). The terrain receiver alone leaves the decal invisible.
    #[test]
    fn frontend_ground_models_receive_decals() {
        let game = d2r_assets::gamefiles::require();
        let rel = "data/hd/env/preset/ui/frontendact2.json";
        let preset: serde_json::Value = serde_json::from_slice(&game.read(rel).unwrap()).unwrap();
        let mut ground = Vec::new();
        for entity in preset["entities"].as_array().unwrap() {
            for c in entity["components"].as_array().into_iter().flatten() {
                if c["type"] != "ModelDefinitionComponent" { continue; }
                let file = c["filename"].as_str().unwrap_or_default();
                let stem = file.rsplit('/').next().unwrap_or_default();
                // `ui_groundplane/terrain_act1..5`, `act2_groundplane`, the Act II / V vignette terrains, frontendAct2.
                if file.contains("/ui_groundplane/") || stem == "terrain.model" || stem.ends_with("_terrain.model") {
                    ground.push((file.to_owned(), c["lightMask"].as_u64().unwrap()));
                }
            }
        }
        println!("frontend ground model placements: {ground:?}");
        assert!(ground.len() >= 5, "one authored ground model per act at least: {ground:?}");
        assert!(ground.iter().all(|(_, mask)| mask & 16 != 0), "ground placements without the decal receiver bit: {ground:?}");
    }
}
