//! fx-stage 1311: the offline effect stage. `d2r-client stage SCENE.json --out DIR` plays a scene (monsters, objects,
//! players, the hero, their modes and skills; `d2r_stage_scene::scene`) through the connected client's own path, with
//! no login and no realm, and writes every frame of the recording as a 1920x1080 PNG plus `stage.json`;
//! `tools/stage/stage.py` runs it under the GPU lock and encodes the labelled mp4.
//!
//! How: the stand-in 1.14d game server is a separate dev tool, `d2r-stage-server` (tools/d2r-stage-server, its own
//! Cargo workspace: this exe never links d2-gs's server direction). The verb spawns it on loopback (`link`: a free
//! port, its listening line, a gentle stop), connects its control channel (`d2r_stage_scene::control`) and then the
//! normal game session to it, as to any game server. The tool answers the game logon and writes the scene as the
//! server messages a game would send (act and level entry, 0x59 players, 0xAC monsters, 0x51 objects, 0x69 / 0x0E
//! mode changes, 0x4C / 0x4D skills, 0x82, 0x0A). The client runs unchanged: `play::run` with the normal session,
//! world, window, world host, unit feed and cast presentation. Only three HOOKs exist for the stage, all inert unless
//! this verb runs:
//! - the opened world host takes a fixed frame time of 1/fps (`set_fixed_dt`, the harnesses' capture clock), so
//!   the recording is smooth whatever a frame costs (`fixed_dt`);
//! - once per world frame the window reports whether the world is ready and, while recording, asks for that frame's
//!   PNG (`window_frame`); both go to the stand-in server over the control channel, which sends each timeline step
//!   at its frame;
//! - the play loop takes the hero's steps (`take_hero_step`, queued from the control channel) and runs them as the
//!   window's own actions: a cast is the
//!   window's cast (`casts` guard and local presentation, as a mouse press), a walk the movement lane's request,
//!   a hover the scripted pointer hover on an object (its label, highlight and tooltip).
//!   The client presents the local hero's casts from its own input without a server echo,
//!   so the server confirms the skill list (0x94) and the right hand (0x23) ahead and sends no echo;
//! - the sounds open no output device (`item_sounds::OFFLINE_ENV`): each world frame renders 1/fps of the client's
//!   own mixer, and the recorded frames' audio goes to `sound.wav`, so the sound is on the video's clock.
//!
//! The server sends no stats or items, so the hero is
//! unequipped (weapon skills are refused) and the HUD shows no confirmed values; nothing answers the client's
//! commands (a hero walk is drawn by the movement prediction only); what the client presents for a server message is
//! exactly what it presents in a game, which is the point.

#[cfg(d2r_world_host)]
mod link;
#[cfg(any(test, d2r_world_host))]
mod maze_floor;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

pub use d2r_stage_scene::control::{HeroAim, HeroStep};
use d2r_stage_scene::control::Up;
pub use d2r_stage_scene::scene;
use d2r_stage_scene::tables::{Tables, TABLE_FILES};

pub const VERB: &str = "stage";
const USAGE: &str = "Usage: d2r-client stage SCENE.json --out DIR [--hud] [--seed N] [--port N] [--stage-server EXE]
       d2r-client stage SCENE.json --out DIR --server GAME_ADDR --control CONTROL_ADDR   (a d2r-stage-server already listening)";

/// The stage clock the window and the stand-in server share.
struct Clock {
    fps: u32,
    frames_dir: PathBuf,
    /// Frames after the UI pass (the scene's `ui`).
    ui: bool,
    ready: AtomicBool,
    armed: AtomicBool,
    /// The next recorded frame's number.
    frame: AtomicU32,
    total: AtomicU32,
    /// Hero steps the server queued for the play loop.
    hero: Mutex<VecDeque<HeroStep>>,
    /// The recording's sound (`sound.wav` next to the frames).
    sound: Mutex<Sound>,
    /// The control channel to the stand-in server (set once it is connected).
    up: OnceLock<mpsc::Sender<Up>>,
    /// `ready` was reported to the server.
    ready_sent: AtomicBool,
}

impl Clock {
    /// A report to the stand-in server; dropped before the control channel is connected or after it ended.
    fn report(&self, m: Up) {
        if let Some(tx) = self.up.get() {
            let _ = tx.send(m);
        }
    }
}

/// The frame-locked render of the offline mixer.
struct Sound {
    wav: PathBuf,
    capture: Option<d2r_audio::mix::Capture>,
    /// Sample frames owed to the clock (the fraction of rate / fps carried between frames).
    owed: f64,
    written: u64,
    failed: bool,
}

/// The stage's audio sample rate (`item_sounds::OFFLINE_ENV`).
pub const SOUND_RATE: u32 = 48_000;

impl Clock {
    /// One world frame of sound: rendered always (the voices advance on the video's clock), written while `record`.
    fn sound(&self, record: bool) {
        let Some(mixer) = d2r_client_core::item_sounds::offline_mixer() else { return };
        let Ok(mut sound) = self.sound.lock() else { return };
        let (rate, samples) = {
            let Ok(mut m) = mixer.lock() else { return };
            sound.owed += f64::from(m.rate) / f64::from(self.fps);
            let frames = sound.owed.floor() as usize;
            sound.owed -= frames as f64;
            let mut out = vec![0.0f32; frames * 2];
            // The device callback's own render (the pause hold and the UI cues included).
            m.render_device(&mut out, 2);
            (m.rate, out)
        };
        if !record || sound.failed {
            return;
        }
        if sound.capture.is_none() {
            match d2r_audio::mix::Capture::create(&sound.wav, rate) {
                Ok(c) => sound.capture = Some(c),
                Err(e) => {
                    eprintln!("STAGE sound: {}: {e}", sound.wav.display());
                    sound.failed = true;
                    return;
                }
            }
        }
        let first_frame = sound.written;
        sound.written += (samples.len() / 2) as u64;
        let block = d2r_audio::mix::TapBlock { first_frame, rate, channels: 2, samples };
        if let Some(Err(e)) = sound.capture.as_mut().map(|c| c.write(&block)) {
            eprintln!("STAGE sound: {e}");
            sound.failed = true;
        }
    }
}

static CLOCK: OnceLock<Clock> = OnceLock::new();

/// The fixed frame time of a stage run; None otherwise.
pub fn fixed_dt() -> Option<f32> {
    CLOCK.get().map(|c| 1.0 / c.fps as f32)
}

/// `ready` is the world's
/// resident-with-avatar state. While recording, the PNG path of this frame.
pub fn window_frame(ready: bool) -> Option<PathBuf> {
    let c = CLOCK.get()?;
    c.ready.store(ready, Ordering::Release);
    if ready && !c.ready_sent.swap(true, Ordering::AcqRel) {
        c.report(Up::Ready);
    }
    let n = c.frame.load(Ordering::Acquire);
    let record = c.armed.load(Ordering::Acquire) && n < c.total.load(Ordering::Acquire);
    c.sound(record);
    if !record {
        return None;
    }
    c.frame.store(n + 1, Ordering::Release);
    // The server's clock: it sends each timeline step once its frame is reached.
    c.report(Up::Frame(n + 1));
    Some(c.frames_dir.join(scene::frame_file(n, c.ui)))
}

/// The next queued hero step of a stage run.
pub fn take_hero_step() -> Option<HeroStep> {
    CLOCK.get()?.hero.lock().ok()?.pop_front()
}

/// Before any thread exists (first statement of `main`): the window size of the recording and its native dump size,
/// the text HUD off. Values already set win.
pub fn early_env(args: &[String]) {
    if args.get(1).map(String::as_str) != Some(VERB) {
        return;
    }
    let out = args.windows(2).find(|w| w[0] == "--out").map(|w| w[1].clone()).unwrap_or_else(|| "stage-out".into());
    // The HUD (`--hud`, or the scene's `"hud": true`) and the window size (the scene's `resolution`), read here before
    // any thread; the run checks the scene fully.
    let scene = args.get(2).and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let scene_hud = scene.as_ref().and_then(|v| v.get("hud").and_then(serde_json::Value::as_bool));
    let hud = args.iter().any(|a| a == "--hud") || scene_hud == Some(true);
    let size = scene.as_ref().and_then(|v| scene::resolution_of(v.get("resolution")?).ok()).unwrap_or(scene::DEFAULT_RESOLUTION);
    let defaults = [
        ("D2R_WINDOW_SIZE", format!("{}x{}", size[0], size[1])),
        // A dump folder makes the window borderless at exactly D2R_WINDOW_SIZE (`initial_placement::native_dump_size`).
        ("D2R_CLIENT_FRAME_DUMP_DIR", out),
        (crate::ui::HUD_ENV, if hud { "1" } else { "0" }.to_string()),
        // No output device: the stage renders the mixer on the video's clock (`Clock::sound`).
        (d2r_client_core::item_sounds::OFFLINE_ENV, SOUND_RATE.to_string()),
    ];
    for (k, v) in defaults {
        if std::env::var_os(k).is_none() {
            // SAFETY: the first statement of `main`, before any thread exists.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

/// The installed table names (monstats, objects, skills, levels) of the active game files; a missing table leaves
/// its names unresolved. The stand-in server gets them as the run's names file (`stage-names.json`).
pub fn installed_tables() -> Tables {
    let read = |rel: &str| {
        d2r_assets::gamefiles::active().and_then(|f| f.read(rel).ok()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    };
    Tables::parse(&read(TABLE_FILES[0]), &read(TABLE_FILES[1]), &read(TABLE_FILES[2]), &read(TABLE_FILES[3]))
}

#[cfg(any(test, d2r_world_host))]
fn scene_matches(announced: &(u32, u32, bool, String), fps: u32, frames: u32, ui: bool, name: &str) -> bool {
    (announced.0, announced.1, announced.2, announced.3.as_str()) == (fps, frames, ui, name)
}

#[cfg(any(test, d2r_world_host))]
fn stage_center([x, y, w, h]: [i32; 4]) -> [i32; 2] {
    [(x * 2 + w) * 5 / 2, (y * 2 + h) * 5 / 2]
}

// Bounds and placed instances are absolute act tiles. The server adds the hero's
// subtile offset to the anchor. Preserve an existing placement inside the maze.
#[cfg(any(test, d2r_world_host))]
fn maze_anchor(bounds: [i32; 4], rooms: &[[i32; 4]], hero: [i32; 2]) -> Option<[i32; 2]> {
    let covered = |[x, y]: [i32; 2]| rooms.iter().any(|&[left, top, w, h]| {
        (left * 5..(left + w) * 5).contains(&x) && (top * 5..(top + h) * 5).contains(&y)
    });
    let fits = |&[x, y]: &[i32; 2]| {
        x.checked_add(hero[0]).zip(y.checked_add(hero[1])).is_some_and(|(hx, hy)| covered([hx, hy]))
    };
    let center = stage_center(bounds);
    if covered(center) && fits(&center) {
        return Some(center);
    }
    rooms.iter().copied().map(stage_center).filter(fits).min_by_key(|&[x, y]| {
        let dx = i64::from(x) - i64::from(center[0]);
        let dy = i64::from(y) - i64::from(center[1]);
        (dx * dx + dy * dy, x, y)
    })
}

#[cfg(d2r_world_host)]
fn stage_anchor(scene: &scene::Scene) -> Result<[i32; 2], String> {
    use d2r_map::generation::{seed_pairing::UserSeed, seed_world::SeedGenerator};

    if let Some(anchor) = scene.anchor {
        return Ok(anchor);
    }
    let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
    d2r_assets::gamefiles::init_from_env().map_err(|e| e.to_string())?;
    let mut generator = SeedGenerator::open(&root).map_err(|e| e.to_string())?;
    let tables = generator.tables();
    let id = i32::from(scene.level);
    let seed = UserSeed::CommandLine(scene.seed);
    let difficulty = usize::from(scene.difficulty);
    if tables.levels.get(&id).is_some_and(|row| row.act == 0 && row.drlg == 1) && tables.lvlmaze.contains_key(&id) {
        return maze_floor::place(&root, &mut generator, scene)
            .map_err(|e| format!("level {id} seed {:#x} difficulty {difficulty}: {e}", scene.seed));
    }
    // Same generator call as connected_level_rects, reusing the tables opened above.
    let rects = generator.level_rects(seed, difficulty, &[id]).map_err(|e| e.to_string())?;
    let &(_, rect) = rects.first().ok_or_else(|| format!("level {id} has no rectangle for seed {:#x}", scene.seed))?;
    Ok(stage_center(rect))
}

/// `d2r-client stage SCENE.json --out DIR [--hud] [--seed N] [--port N] [--stage-server EXE]`, or with
/// `--server GAME --control CONTROL` against a `d2r-stage-server` that already listens (the arguments after the verb).
#[cfg(d2r_world_host)]
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut scene_path = None;
    let mut out = None;
    let mut seed = None;
    let mut port = 0u16;
    let mut exe = None;
    let (mut game, mut control) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value; {USAGE}"));
        match a.as_str() {
            "--out" => out = Some(PathBuf::from(value()?)),
            "--hud" => {} // early_env
            "--seed" => {
                let v = value()?;
                let n = v.strip_prefix("0x").map_or_else(|| v.parse().ok(), |h| u32::from_str_radix(h, 16).ok());
                seed = Some(n.ok_or_else(|| format!("--seed {v}: not a 32-bit number"))?);
            }
            "--port" => port = value()?.parse().map_err(|_| "--port: not a port")?,
            "--stage-server" => exe = Some(PathBuf::from(value()?)),
            "--server" => game = Some(value()?.parse::<std::net::SocketAddr>().map_err(|e| format!("--server: {e}"))?),
            "--control" => control = Some(value()?.parse::<std::net::SocketAddr>().map_err(|e| format!("--control: {e}"))?),
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            s if !s.starts_with("--") && scene_path.is_none() => scene_path = Some(PathBuf::from(s)),
            other => return Err(format!("unknown argument {other}; {USAGE}").into()),
        }
    }
    let scene_path = std::path::absolute(scene_path.ok_or(USAGE)?)?;
    // The stand-in server counts the frame files and writes stage.json in this folder: an absolute path.
    let out = std::path::absolute(out.ok_or(USAGE)?)?;
    crate::play::open_assets()?;
    let tables = installed_tables();
    let text = std::fs::read_to_string(&scene_path).map_err(|e| format!("{}: {e}", scene_path.display()))?;
    let mut scene = scene::Scene::parse(&text, &tables).map_err(|e| format!("{}: {e}", scene_path.display()))?;
    if let Some(seed) = seed {
        scene.seed = seed;
    }
    // Only the locally spawned server takes our computed anchor. An external
    // server has already applied its own scene or command-line coordinates.
    let anchor = match (game, control) {
        (Some(_), Some(_)) => None,
        (None, None) => Some(stage_anchor(&scene)?),
        _ => return Err(format!("--server and --control go together; {USAGE}").into()),
    };
    let anchor_text = anchor.map_or_else(|| "external".to_owned(), |at| format!("{at:?}"));
    let frames_dir = out.join("frames");
    if frames_dir.exists() {
        std::fs::remove_dir_all(&frames_dir).map_err(|e| format!("{}: {e}", frames_dir.display()))?;
    }
    std::fs::create_dir_all(&frames_dir)?;
    let _ = std::fs::remove_file(out.join("sound.wav")); // a stale take must not be muxed
    let _ = std::fs::remove_file(out.join("stage.json"));
    println!(
        "STAGE scene {} ({}) level {} act {} seed {:#x}: anchor subtile {anchor_text}, {} frames at {} fps, window {}",
        scene.name,
        scene.title,
        scene.level,
        scene.act,
        scene.seed,
        scene.frames(),
        scene.fps,
        std::env::var("D2R_WINDOW_SIZE").unwrap_or_default()
    );
    CLOCK
        .set(Clock {
            fps: scene.fps,
            frames_dir,
            ui: scene.ui,
            ready: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            frame: AtomicU32::new(0),
            total: AtomicU32::new(scene.frames()),
            hero: Mutex::new(VecDeque::new()),
            sound: Mutex::new(Sound { wav: out.join("sound.wav"), capture: None, owed: 0.0, written: 0, failed: false }),
            up: OnceLock::new(),
            ready_sent: AtomicBool::new(false),
        })
        .map_err(|_| "the stage clock is set twice")?;
    // The stand-in server: spawned here (stopped when `server` drops), or one that already listens.
    let mut server = match (game, control, anchor) {
        (Some(game), Some(control), None) => link::Server::external(game, control),
        (None, None, Some(anchor)) => {
            let names = out.join("stage-names.json");
            std::fs::write(&names, serde_json::to_string(&tables.to_json())?).map_err(|e| format!("{}: {e}", names.display()))?;
            let spawn = link::Spawn { exe: link::server_exe(exe)?, scene: scene_path.clone(), out: out.clone(), names, anchor, seed: scene.seed, port };
            link::Server::spawn(&spawn)?
        }
        _ => return Err(format!("--server and --control go together; {USAGE}").into()),
    };
    let mut control = link::Control::connect(server.control, &out, clock())?;
    let announced = control.scene(std::time::Duration::from_secs(30))?;
    if !scene_matches(&announced, scene.fps, scene.frames(), scene.ui, &scene.name) {
        return Err(format!("the stand-in server plays {announced:?} (fps, frames, ui, name), this client {} at {} fps, {} frames, ui {}", scene.name, scene.fps, scene.frames(), scene.ui).into());
    }
    let hero_name = scene.hero.name.clone();
    let session = d2_gs::d2gs::Session::connect(
        server.game,
        &d2_gs::d2gs::GameLogon { game_hash: 0, game_token: 0, character_class: scene.hero.class, locale: 0, character_name: &hero_name },
        std::time::Duration::from_secs(10),
    )?;
    let mut world = crate::world::ClientWorld::new(&hero_name);
    world.set_difficulty(scene.difficulty);
    world.set_session_mode(crate::world::SessionMode::RealmGame);
    let played = crate::play::run(session, world, false);
    // The server sends its verdict before it asks the window to close; a client that left early waits for the
    // server to notice.
    let verdict = control.verdict(std::time::Duration::from_secs(30));
    control.bye();
    server.stop();
    played?;
    let verdict = verdict?;
    println!("STAGE done: {verdict}");
    Ok(())
}

/// The stage clock of a running stage verb.
#[cfg(d2r_world_host)]
fn clock() -> &'static Clock {
    CLOCK.get().expect("the stage clock is set before the server starts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maze_anchor_preserves_covered_centres_and_fills_gaps_deterministically() {
        let bounds = [1500, 1000, 200, 200];
        let rooms = [[1500, 1024, 24, 24], [1524, 1000, 24, 24], [1500, 1000, 24, 24]];
        assert_eq!(stage_center(bounds), [8000, 5500]);
        assert_eq!(maze_anchor(bounds, &rooms, [0, 4]), Some([7560, 5180]));
        let mut reversed = rooms;
        reversed.reverse();
        assert_eq!(maze_anchor(bounds, &reversed, [0, 4]), Some([7560, 5180]));
        assert_eq!(maze_anchor(bounds, &[], [0, 0]), None);
        let placed = [[10, 10, 8, 8], [18, 10, 8, 8]];
        assert_eq!(maze_anchor([10, 10, 16, 8], &placed, [0, 0]), Some([90, 70]));
        assert_eq!(maze_anchor([10, 10, 16, 8], &placed, [40, 0]), Some([70, 70]));
        assert_eq!(maze_anchor([10, 10, 16, 8], &placed, [i32::MAX, 0]), None);

        // A single tile covers subtiles [50,55) x [100,105). No adjacent room can mask an overrun.
        let tile = [10, 20, 1, 1];
        for offset in [[-2, -2], [2, 2]] {
            assert_eq!(maze_anchor(tile, &[tile], offset), Some([52, 102]));
        }
        for offset in [[-3, 0], [3, 0], [0, -3], [0, 3], [0, i32::MAX]] {
            assert_eq!(maze_anchor(tile, &[tile], offset), None, "{offset:?}");
        }
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn installed_stage_anchors_follow_generated_rooms_and_scene_difficulty() {
        use d2r_map::generation::{maze::generate_maze_level, seed_pairing::UserSeed, seed_world::{ACT1_MAZE, SeedGenerator}};

        let mut s = scene::Scene::parse(
            r#"{"stage":1,"name":"maze","level":8,"act":0,"duration_ms":1000,"hero":{"class":1,"at":[0,4]},"anchor":[101,202]}"#,
            &scene::NoNames,
        ).unwrap();
        assert_eq!(stage_anchor(&s).unwrap(), [101, 202]);
        s.anchor = None;
        s.level = 2;
        assert_eq!(stage_anchor(&s).unwrap(), [4940, 4680]);
        let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
        let mut generator = SeedGenerator::open(&root).unwrap();
        // Vary difficulty without changing seed, and seed without changing difficulty.
        let cases = [0x1311_0001_u32, 3101, 777].into_iter()
            .flat_map(|seed| (0_u8..=2).map(move |difficulty| (seed, difficulty)));
        for (seed, difficulty) in cases {
            s.seed = seed;
            s.difficulty = difficulty;
            let user = UserSeed::CommandLine(seed);
            let diff = usize::from(difficulty);
            for (id, _) in ACT1_MAZE {
                s.level = id as u16;
                let [x, y] = stage_anchor(&s).unwrap();
                let (layout, _) = generator.with_act1(user, diff, |act, src| generate_maze_level(src, act, id)).unwrap().unwrap();
                let covered = |[px, py]: [i32; 2]| {
                    let tile = [px.div_euclid(5), py.div_euclid(5)];
                    layout.rooms.iter().filter_map(|room| room.rect).any(|[a, b, w, h]| {
                        (a..a + w).contains(&tile[0]) && (b..b + h).contains(&tile[1])
                    })
                };
                // Pick a different absolute subtile from the generated room, not a fixed map coordinate.
                // With hero offset [0,4], the hero lands on the final included row of the first tile.
                let explicit = layout.rooms.iter().filter_map(|room| room.rect)
                    .find(|r| r[2] > 0 && r[3] > 0)
                    .map(|[a, b, _, _]| [5 * a + i32::from(x == 5 * a), 5 * b])
                    .expect("generated maze has a nonempty room");
                assert_ne!(explicit, [x, y]);
                s.anchor = Some(explicit);
                let pinned = stage_anchor(&s).unwrap();
                assert_eq!(pinned, explicit, "level {id} seed {seed} difficulty {difficulty}");
                s.anchor = None;
                for [ax, ay] in [[x, y], pinned] {
                    for [dx, dy] in [[0, 0], s.hero.at] {
                        let point = [ax.checked_add(dx).unwrap(), ay.checked_add(dy).unwrap()];
                        assert!(covered(point), "level {id} seed {seed} difficulty {difficulty} misses {point:?}");
                    }
                }
            }
            for (act, level) in [(0, 2), (0, 13), (1, 47)] {
                s.act = act;
                s.level = level;
                let rect = d2r_render::world_host::client::connected_level_rects(&root, seed, diff, &[level]).unwrap()[0].1;
                assert_eq!(stage_anchor(&s).unwrap(), stage_center(rect));
            }
            s.act = 0;
        }
    }

    #[test]
    fn scene_identity_includes_the_recording_name() {
        let announced = (30, 240, false, "hero-bo-move".to_owned());
        assert!(scene_matches(&announced, 30, 240, false, "hero-bo-move"));
        assert!(!scene_matches(&announced, 30, 240, false, "nihlathak-death"));
        assert!(!scene_matches(&announced, 60, 240, false, "hero-bo-move"));
        assert!(!scene_matches(&announced, 30, 241, false, "hero-bo-move"));
        assert!(!scene_matches(&announced, 30, 240, true, "hero-bo-move"));
    }

    #[test]
    fn the_window_hooks_are_inert_without_a_stage() {
        assert!(CLOCK.get().is_none());
        assert_eq!(fixed_dt(), None);
        assert_eq!(window_frame(true), None);
        assert_eq!(take_hero_step(), None);
    }
}
