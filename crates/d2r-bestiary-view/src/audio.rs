//! sound: skill sounds and level ambience in the map viewer (cargo feature `map-audio`).
//!
//! Everything is read at run time from the installed game (GameFiles / CASC, like the rest of the
//! viewer). Nothing game-derived is bundled.
//!
//! - Cast: skills.txt `stsound` starts when the cast is taken; `dosound` (armors, Energy Shield) at
//!   the cast clip's release point (combined.timelines; HYPOTHESIS: the do-function's action frame).
//! - Missiles (one table route for every cast): each missile unit the cast framework starts
//!   (castapi `take_life_events`: the missile itself, Frozen Orb bolts and nova, wall-hit
//!   explosions, skill units) looks up its own missiles.txt row; its `TravelSound` starts with the
//!   unit and stops (the row's `Fade Out`) at the unit's end (Range or wall contact). Units of one
//!   cast that start in the same 25 Hz frame with the same sound share one voice. This grouping
//!   is an assumption. A cast the framework does not play
//!   (DiabFire's flame circle, casts without a plan) uses the skill's missile row at the release
//!   point, ending at its `Range` frames / 25.
//! - Hits: `HitSound` of each wall or unit contact (castapi `take_hit_events`, collide)
//!   at the contact time and point; `ProgSound` at the target of the cast note; `OnDiedSound` is
//!   listed, not played (UNRESOLVED trigger). Monster, impact and state sounds: sound_mon below.
//! - `D2R_AUDIO_MISSILES=0` turns the missile travel and hit sounds off (cast sounds stay).
//! - Ambience: the level under the player (joined plan rects) -> levels.txt `SoundEnv` ->
//!   soundenviron.txt `HD Day Ambience` (streamed loop) and `HD Day Event` with `HD Event Delay`.
//!   Act I starts during the day. Night ambience is unsupported.
//! - `tables` selects the sound, pitch, volume and channel gain. The viewer initializes
//!   the selector to (1141, 0).
//! - Switches: `D2R_AUDIO=0` off. `D2R_AUDIO_CAPTURE=<wav>` or `--audio-capture <wav>`: render the mix
//!   offline in sim time into a WAV (never opens a device; works headless). Otherwise a device opens
//!   only for `--mode window` with a visible window (`--window` not hidden/offscreen); `D2R_AUDIO=1`
//!   does not override that rule for hidden runs. A hidden/headless run with `--record` (and not
//!   `--record-audio 0`) mixes device-free for the recorder: pulled by the frame step when the
//!   recorder runs OFFLINE (`--record-fps`), by the wall clock when it runs LIVE. With
//!   `D2R_AUDIO_CAPTURE` and a LIVE recorder the WAV follows the wall clock too (one puller).
//! - Channel DSP: each voice mixes into its soundchannels.json channel's bus; the `compressor` nodes
//!   up the chain run through mix::Compressor (our feed-forward compressor after Giannoulis,
//!   Massberg and Reiss, JAES 2012, with the node's parameters; compressor).
//!   `D2R_AUDIO_COMPRESSOR=0` turns that stage off (same buses, no compressors).
//! - 3D position (sound_mon, `D2R_AUDIO_3D=0` = every voice centred): a voice asked for with an
//!   emitter (`Emit`) gets its gains from `tables::voice_matrix_hd` (soundsettings.json falloff
//!   class by sounds.txt `Falloff`, rolloff, `Spread`; listener = the player) in `place_new` and is
//!   re-evaluated every tick in `place_update` (`Tracking` rows follow their unit). Positioned:
//!   monster sounds (attack / skill-mode / neutral / steps / death), get-hit and death impacts on
//!   units, missile `HitSound` at the contact point, `ProgSound` at the cast target, state onsound
//!   (freeze, poison), summoned monsters; player get-hit / hurt sounds are placed at the player
//!   (= the listener); missile `TravelSound` at its moving missile (travel3d: the mean of the record's
//!   live units, `D2R_AUDIO_TRAVEL_3D=0` centred). Centred: `Is2D` rows, the player's cast `stsound` /
//!   `dosound`, the player's steps, the playable Diablo avatar's own sounds, the ambience (the event helper position is
//!   computed, not applied), UI sounds; music (music) is a 2D stream.
//! - Steam Audio (steam_mixer, HOST POLICY, new work; the game does not use it): when `phonon.dll` (Steam
//!   Audio 4.8.1, SHA-256 pinned) is beside the exe, positioned voices are rendered through it as one point
//!   per channel of the game's pan law (turned by the row's `Spread`): HRTF on headphones, Steam stereo
//!   panning on speakers (`D2R_AUDIO_STEAM_OUTPUT=headphones|speakers`, default headphones; never guessed
//!   from the device). The game's falloff gain stays; Steam only gives the directions (from the game's own
//!   listener vector). No reverb, occlusion or Steam attenuation. 32 points at once; a voice beyond them,
//!   centred voices and music keep the mixer's path. `D2R_AUDIO_STEAM=0`, a missing DLL or a failed start = the mixer's pan matrix, with one
//!   console line.
//! - Not reproduced: the other channel DSP nodes (lowpass, eq, reverb, ...), FMOD resampler
//!   (linear, AUTHORED), occlusion, the HD voice pool's distance term.
use d2r_audio::mix::{Capture, Clip, CompressorParams, Mixer, OfflineClock, Shared, Source, Steer, Stream, TapBlock, VoiceScope, VoiceSpec, CAPTURE_RATE, COUNTER_HZ};
use d2r_audio::tables::{self as t, AmbientSchedule, AreaAmbience, Bank, Phase, Selector, SkillSounds, Tsv};

#[path = "bestiary_audio_volume.rs"]
mod bestiary_volume;
pub use bestiary_volume::{bestiary_volumes, set_bestiary_volumes};
#[path = "cinematic_audio.rs"]
mod cinematic;
pub use cinematic::cinematic_scene;
use d2r_render::map_avatar::{AvatarId, Avatars, PendingCast};
use d2r_render::map_particles::cast;
use d2r_render::map_units as units;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[path = "footstep.rs"]
mod footstep;
// Level music (selection, cross-fade, options volume / pause) on this Audio.
#[path = "music.rs"]
mod music;
// The Audio page option "Disable Reverb" (state + report; this mixer has no reverb DSP to mute).
#[path = "audio/reverb.rs"]
mod reverb;
#[allow(unused_imports)] // the setter and getters are for ui's glue
pub use reverb::{reverb_disabled, reverb_reproduced, set_reverb_disabled};

const SOUNDSETTINGS_HD: &str = "data/hd/global/excel/soundsettings.json";
/// Sorceress base step, sounds.txt `*Index` 2720 (`light_walk_dirt_1`).
const PLAYER_STEP_BASE: u32 = 0xaa0;
/// Sorceress index in the player sound table (0 Amazon, 1 Sorceress).
const PLAYER_CLASS: usize = 1;
const SELECTOR_SEED: (u32, u32) = (1141, 0);

thread_local! {
    static AUDIO: RefCell<State> = const { RefCell::new(State::Unstarted) };
}

enum State {
    Unstarted,
    Off,
    /// live: off because Sound On was off (`D2R_AUDIO=0` or the options row) when the sound was first
    /// wanted; the next tick after Sound On comes on starts it (a later `shutdown` still ends in `Off`).
    Disabled,
    On(Box<Audio>),
}

/// Live Sound On, 3D Positional Sound and Sound Compressor settings. A value of 0 uses
/// the startup switch, 1 enables the option and 2 disables it. Any thread may set these
/// values. The sound tick applies them.
static LIVE_ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static LIVE_3D: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static LIVE_COMP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn live_get(v: &std::sync::atomic::AtomicU8, start: impl FnOnce() -> bool) -> bool {
    match v.load(std::sync::atomic::Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => start(),
    }
}

fn live_set(v: &std::sync::atomic::AtomicU8, on: bool) {
    v.store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
}

fn env_off(name: &str) -> bool {
    matches!(std::env::var(name).map(|v| v.to_ascii_lowercase()).as_deref(), Ok("0" | "off" | "false" | "no"))
}

/// live: options row Sound On. Off: every voice silent at the next sound tick, the mixer and the voices kept
/// (on again: heard at once). On while the sound never started (`D2R_AUDIO=0` at start): the next sound tick opens
/// the sound (tables and device, the same start as at launch; a hitch of the start's length).
#[allow(dead_code)] // called by ui's options glue
pub fn set_enabled(on: bool) {
    live_set(&LIVE_ON, on);
}

/// live: Sound On now (the options row, else `D2R_AUDIO`, default on).
pub fn enabled() -> bool {
    live_get(&LIVE_ON, || std::env::var("D2R_AUDIO").ok().as_deref() != Some("0"))
}

/// live: options row 3D Positional Sound. From the next sound tick positioned voices are panned and
/// attenuated by the game's falloff (on) or centred at full level (off); playing voices follow.
#[allow(dead_code)] // called by ui's options glue
pub fn set_spatial(on: bool) {
    live_set(&LIVE_3D, on);
}

/// live: 3D Positional Sound now (the options row, else `D2R_AUDIO_3D`, default on).
pub fn spatial() -> bool {
    live_get(&LIVE_3D, || !env_off("D2R_AUDIO_3D"))
}

/// live: options row Sound Compressor. From the next mixer block the channel compressors run (on) or
/// pass the signal unchanged (off).
#[allow(dead_code)] // called by ui's options glue
pub fn set_compressor(on: bool) {
    live_set(&LIVE_COMP, on);
}

/// live: Sound Compressor now (the options row, else `D2R_AUDIO_COMPRESSOR`, default on).
pub fn compressor() -> bool {
    live_get(&LIVE_COMP, compressor_switch)
}

/// Advanced audio sliders and channels shared with the connected client.
#[allow(unused_imports)] // the variants are named by ui's options glue
pub use d2r_audio::advanced::Category;

/// gains: slider values (0..100); 255: not set (the start switch `D2R_AUDIO_VOLUME_<NAME>` decides, else 100).
static LIVE_CAT: [std::sync::atomic::AtomicU8; 8] = [
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
    std::sync::atomic::AtomicU8::new(255),
];

/// gains: set an Advanced audio slider (0..100, larger values count as 100). Any thread; the next sound
/// tick applies it, ramped over one mixer block, live for playing voices.
#[allow(dead_code)] // called by ui's options glue
pub fn set_category_volume(c: Category, value: u8) {
    LIVE_CAT[c.index()].store(value.min(100), std::sync::atomic::Ordering::Relaxed);
}

/// gains: an Advanced audio slider now (the set value, else `D2R_AUDIO_VOLUME_<NAME>` with the name in
/// upper case, e.g. `D2R_AUDIO_VOLUME_MONSTERS=50`, else 100).
pub fn category_volume(c: Category) -> u8 {
    match LIVE_CAT[c.index()].load(std::sync::atomic::Ordering::Relaxed) {
        255 => std::env::var(format!("D2R_AUDIO_VOLUME_{}", c.name().to_ascii_uppercase())).ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(100, |v| v.min(100) as u8),
        v => v.min(100),
    }
}

/// Recorder interface of video (`record::{audio_source, audio_wanted, push_audio}`, agreed
/// 2026-11-19; no-ops without feature map-record). video swapped the local stand-in for it.
use crate::record as rec;

/// Recorder tap capacity in blocks (AUTHORED; a full queue drops blocks, never blocks the mixer).
const REC_TAP_BLOCKS: usize = 256;

enum Sink {
    /// Headless capture: mixed offline in sim time; the WAV is one tap consumer.
    Capture(Capture, std::sync::mpsc::Receiver<Arc<TapBlock>>),
    /// Hidden/headless `--record`: device-free mix for the recorder only. Pulled by the frame step
    /// when the recorder runs OFFLINE (`--record-fps`), by the wall clock when it runs LIVE.
    Pull,
    #[allow(dead_code)]
    Device(d2r_audio::mix::Output),
    /// The host's own mixer and device (`host`); this side opens no device.
    Host,
    /// cost tests: the mix runs on another thread like the device callback (the tick only pumps streams).
    #[cfg(test)]
    Thread,
}

/// How the mix leaves the viewer (decided once from switches; see the module doc).
enum Kind {
    Capture(String),
    Pull,
    Device,
    /// Mix into the host's mixer (`host`).
    Host(Shared),
}

/// (hosted, the host's mixer once it is open).
static HOST: Mutex<(bool, Option<Shared>)> = Mutex::new((false, None));

/// Another program hosts this sound. `None` declares the
/// host before its mixer opens (no device is opened here meanwhile), `Some` gives the host's mixer. A hosted sound
/// mixes its voices into that mixer, opens no device, and leaves the mixer's own settings to the host: the Sound /
/// Music class gains, the pause hold, Sound On, the compressors, the Advanced channel gains, voice stealing, Steam
/// Audio and the level music stay the host's. The Bestiary volumes and the music duck of an open Bestiary are set as
/// in the viewer.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn host(mixer: Option<Shared>) {
    if let Ok(mut h) = HOST.lock() {
        h.0 = true;
        if mixer.is_some() {
            h.1 = mixer;
        }
    }
}

fn hosted() -> bool {
    HOST.lock().is_ok_and(|h| h.0)
}

/// Pre-parsed static sound tables loaded on a background thread during early client
/// startup so `Audio::open` does not stall the main thread (~217 ms warm / ~415 ms cold) on first world tick.
/// Off switch: `D2R_AUDIO_PREWARM=0`.
struct PrewarmedTables {
    bank: Bank,
    skills: Tsv,
    missiles: Tsv,
    levels: Tsv,
    envs: Tsv,
    settings: serde_json::Value,
    timelines: Result<serde_json::Value, String>,
}

static PREWARM_TABLES: Mutex<Option<std::thread::JoinHandle<Result<PrewarmedTables, String>>>> = Mutex::new(None);

fn audio_prewarm_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUDIO_PREWARM").map_or(true, |v| v.trim() != "0"))
}

fn load_tables(read: &(dyn Fn(&str) -> Result<Vec<u8>, String>)) -> Result<PrewarmedTables, String> {
    let bank = Bank::load(read)?;
    let skills = Tsv::parse(&read(t::SKILLS_TXT)?);
    let missiles = Tsv::parse(&read(t::MISSILES_TXT)?);
    let levels = Tsv::parse(&read(t::LEVELS_TXT)?);
    let envs = Tsv::parse(&read(t::SOUNDENVIRON_TXT)?);
    let settings: serde_json::Value = serde_json::from_slice(&read(SOUNDSETTINGS_HD)?)
        .map_err(|e| format!("{SOUNDSETTINGS_HD}: {e}"))?;
    let timelines = read(cast::SORC_TIMELINES)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()));
    Ok(PrewarmedTables { bank, skills, missiles, levels, envs, settings, timelines })
}

/// Begin loading sound static tables off the frame thread before world open finishes.
#[allow(dead_code)] // called by hosts (d2r-client)
pub fn prewarm_tables() {
    if !audio_prewarm_on() || !enabled() {
        return;
    }
    let Ok(mut slot) = PREWARM_TABLES.lock() else { return };
    if slot.is_some() {
        return;
    }
    if let Ok(handle) = std::thread::Builder::new()
        .name("sound-prewarm".into())
        .spawn(|| {
            let read = reader();
            load_tables(&*read)
        })
    {
        *slot = Some(handle);
    }
}

/// Log per-event sound details by default only in hidden or headless runs. Override with
/// `D2R_SOUND_LOG=1` or `0`. Load, refusal, silent, unresolved, warning and fatal
/// messages remain visible.
pub(crate) fn event_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var("D2R_SOUND_LOG").ok().as_deref().map(str::trim) {
            Some("1") => true,
            Some("0") => false,
            _ => {
                let mode = arg_value("--mode").unwrap_or_else(|| "window".into());
                let window = arg_value("--window").unwrap_or_else(|| "auto".into());
                !(mode == "window" && !matches!(window.as_str(), "hidden" | "offscreen"))
            }
        };
        println!("906 sound event lines (start / skip / footstep surface / cast plan) {} (perf; D2R_SOUND_LOG=1 / 0)", if on { "on" } else { "off" });
        on
    })
}

/// The sink the switches ask for, or why sound is off.
fn kind() -> Result<Kind, String> {
    if let Ok(h) = HOST.lock()
        && h.0
    {
        return h.1.clone().map(Kind::Host).ok_or_else(|| "hosted, the host's mixer is not open".to_string());
    }
    if let Some(c) = arg_value("--audio-capture").or_else(|| std::env::var("D2R_AUDIO_CAPTURE").ok()).filter(|s| !s.is_empty()) {
        return Ok(Kind::Capture(c));
    }
    let mode = arg_value("--mode").unwrap_or_else(|| "window".into());
    let window = arg_value("--window").unwrap_or_else(|| "auto".into());
    if mode == "window" && !matches!(window.as_str(), "hidden" | "offscreen") {
        return Ok(Kind::Device);
    }
    // `D2R_AUDIO_DEVICE=1` opens the sound device for hidden-window tests.
    if mode == "window" && std::env::var("D2R_AUDIO_DEVICE").is_ok_and(|v| v.trim() == "1") {
        return Ok(Kind::Device);
    }
    let record = arg_value("--record").is_some() && !matches!(arg_value("--record-audio").as_deref(), Some("0" | "off" | "false" | "no"));
    if record {
        return Ok(Kind::Pull);
    }
    Err(format!("mode {mode}, window {window}: no sound without a visible window; D2R_AUDIO_CAPTURE renders offline, --record mixes device-free"))
}

enum Then {
    /// Start `name`; with `stop_after`, stop it (its `Fade Out`) that many seconds later. `travel`: the
    /// TravelSound record whose units' lifecycle End events also stop it (a unit hit ends a missile early).
    Start { what: String, name: String, stop_after: Option<f64>, travel: Option<u64> },
    /// `travel`: the record this stop releases (compound: other records may hold the same voice).
    Stop { voice: u64, what: String, travel: Option<u64> },
    /// Start `name` at a world position (3D voice gains) with an extra voice gain;
    /// `dedup`: skip when the same sound started within one 25 Hz frame (a contact reported by two
    /// routes: the hit queue and the unit registry).
    Place { what: String, name: String, emit: Option<Emit>, gain: f32, dedup: bool },
    /// impact: a missile's `HitSound` (one client hit): Compound join, else variant and voice admission.
    /// `missile` and `side` serve the report pairing only (never the join key).
    Impact { what: String, name: String, emit: Option<Emit>, missile: String, side: Side },
    /// sound: the player's hurt voice; its voice id is kept (the next hurt voice waits for it).
    Hurt { what: String, name: String, emit: Option<Emit> },
}

/// impact: which route reported a missile contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    /// The unit registry's Hit / Died event naming the missile (`incoming`).
    Registry,
    /// The missile-side contact event (castapi hit queue, companion end).
    Contact,
    /// A wall contact (never paired with a registry report: none exists for it).
    Wall,
    /// impact created route: a unit that a client hit creates (ExplosionMissile / HitSubMissile /
    /// CltHitSubMissile of a row in the cast's chain) reports the creating row's HitSound at its start. It stands
    /// for the same client hit as that hit's registry, contact or wall report and pairs with one of them.
    Created,
}

/// Active voice data used to decide whether to start another impact sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Act {
    voice: u64,
    /// Selected variant row.
    row: usize,
    /// Assume the first HD-redirected row identifies the group (high confidence).
    base: usize,
    /// Start tick including the row's `Delay`.
    start: u32,
    /// Row `Priority` without the local player's bonus.
    priority: i64,
    /// True while the voice fades out after a stop.
    stopping: bool,
}

/// Check the selected variant before starting it. `Err(reason)` refuses the voice.
/// At zero pressure, assume the oldest active voice of this variant blocks a repeat
/// within two ticks if it is still playing and has at least the requested priority.
/// Under pressure, check the whole group. Allow up to 75 points less priority when
/// comparing existing voices. The repeat window is ten ticks for impact, hit, attack
/// and death groups and four ticks otherwise.
fn admit(cand: &Act, group_name: &str, active: &[Act], pressure: u32) -> Result<(), String> {
    if pressure == 0 {
        let old = active.iter().filter(|a| a.row == cand.row).min_by_key(|a| a.start);
        if let Some(o) = old {
            if !o.stopping && cand.start.wrapping_sub(o.start) < 2 && o.priority >= cand.priority {
                return Err(format!("voice {} of the same variant started {} tick(s) earlier with Priority {} >= {} (admission, normal mode)", o.voice, cand.start.wrapping_sub(o.start), o.priority, cand.priority));
            }
        }
        return Ok(());
    }
    let lower = group_name.to_ascii_lowercase();
    let w = if ["impact", "hit", "attack", "death"].iter().any(|k| lower.contains(k)) { 10 } else { 4 };
    let p = cand.priority - cand.priority.min(75);
    match active.iter().find(|a| a.base == cand.base && a.priority >= p && cand.start.wrapping_sub(a.start) <= w) {
        Some(a) => Err(format!("voice {} of the group started {} tick(s) earlier with Priority {} >= {p} (admission, pressure {pressure}, window {w})", a.voice, cand.start.wrapping_sub(a.start), a.priority)),
        None => Ok(()),
    }
}

/// Once per tick, raise pressure by 12 (up to 125) if more than 85% of slots are in use
/// and average priority is at least 100. Otherwise reduce it by one.
fn press_step(pressure: u32, active: &[Act], slots: u32) -> u32 {
    let n = active.len();
    let ratio = if slots == 0 { 0.0 } else { n as f32 / slots as f32 };
    let avg = if n == 0 { 0.0 } else { active.iter().map(|a| a.priority as f64).sum::<f64>() / n as f64 };
    if ratio > 0.85 && avg >= 100.0 {
        (pressure + 12).min(125)
    } else {
        pressure.saturating_sub(1)
    }
}

/// Join a non-stopping voice in the same group. Negative `Compound` allows any age,
/// positive values limit the age in ticks and zero disables joining.
fn joins(compound: i64, counter: u32, start: u32) -> bool {
    compound < 0 || (compound > 0 && counter.wrapping_sub(start) <= compound as u32)
}

/// Maximum delay in seconds between registry and missile reports for one contact.
const PAIR_S: f64 = 0.1;
/// Also pair reports by sound tick. The registry and contact events can be one or two
/// frames apart, so a slow frame can otherwise produce two voices for a single strike.
/// Set `D2R_AUDIO_IMPACT_PAIR_FRAMES=0` to disable tick-based pairing.
const PAIR_TICKS: u64 = 2;

/// One TravelSound voice and the missile units it stands for (units of one row that start in the same
/// 25 Hz frame share a voice). Each lifecycle End releases its tracked missile. An End whose Spawn
/// was not observed can release an untracked unit of that row. The last unit releases the voice.
struct Travel {
    id: u64,
    missile: String,
    units: usize,
    voice: Option<u64>,
    what: String,
    /// Every unit ended before the voice started: the start is skipped.
    cancelled: bool,
    /// A table-route voice (skill, start time) that no unit carried at the cast. The first ticker
    /// unit of its skill and row that starts within `TABLE_ADOPT_S` takes it over (one voice, not two:
    /// DiabLight's first `diablight` unit starts at the release, where the table route also starts); until then
    /// unit End events do not touch it.
    table: Option<(u32, f64)>,
    /// Where the voice starts (the first unit's start anchor; the caster for a table route).
    anchor: [f32; 3],
    /// Live cast-instance ids of this record's units (lifecycle Spawn events, matched by row).
    serials: Vec<u64>,
}

/// Where a voice sounds.
#[derive(Clone, Debug)]
enum Emit {
    /// The local actor's current world position, supplied by the scene on each sound tick.
    Player,
    /// A registry unit (map_units) and its position when the sound was asked for.
    Unit(u64, [f32; 3]),
    /// A fixed world point (HD).
    At([f32; 3]),
    /// A fixed listener-relative point in the audio plane (already projected).
    AudioPlane([f32; 3]),
    /// A travel record's moving missile (record id, last known position).
    Missile(u64, [f32; 3]),
}

/// With a sound device, read and decode uncached files on the loader thread. The voice is
/// reserved at once (its id works for stop / placement) and starts at its first frame at the first sound
/// tick after the file is ready; the start line states the delay. Capture, device-free and OFFLINE
/// recorder runs load on the calling thread as before (sim-time determinism). `D2R_AUDIO_ASYNC_LOAD=0`: off.
/// Missile TravelSound voices follow the moving missile like unit voices
/// (sounds.txt `Tracking`; every installed travel row checked has Tracking 1). `D2R_AUDIO_TRAVEL_3D=0`: centred
/// as before; `D2R_AUDIO_3D=0` centres every voice anyway.
fn travel3d_switch(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// steam_mixer: `D2R_AUDIO_STEAM` (default on when phonon.dll is beside the exe; 0 / off = the mixer only).
fn steam_switch(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// steam_mixer: `D2R_AUDIO_STEAM_OUTPUT` = headphones | speakers (unset: headphones, HOST POLICY default; an
/// unknown value: headphones and a note). Never guessed from the audio device.
fn steam_output_switch(v: Option<&str>) -> (d2r_audio::steam_mixer::Output, Option<String>) {
    use d2r_audio::steam_mixer::Output;
    match v.map(str::trim).filter(|v| !v.is_empty()) {
        None => (Output::Headphones, None),
        Some(v) => match Output::parse(v) {
            Some(o) => (o, None),
            None => (Output::Headphones, Some(format!("D2R_AUDIO_STEAM_OUTPUT={v:?} is not headphones or speakers: headphones"))),
        },
    }
}

/// steam_mixer: open Steam Audio from `phonon.dll` beside the exe and attach it to the mixer. Prints one line
/// either way. True: attached.
fn steam_attach(mixer: &Shared) -> bool {
    if !steam_switch(std::env::var("D2R_AUDIO_STEAM").ok().as_deref()) {
        println!("906 sound Steam Audio OFF (D2R_AUDIO_STEAM=0): positioned voices use the mixer's pan matrix");
        return false;
    }
    let (output, note) = steam_output_switch(std::env::var("D2R_AUDIO_STEAM_OUTPUT").ok().as_deref());
    let Some(dll) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("phonon.dll"))) else {
        println!("906 sound Steam Audio not used (no exe folder): positioned voices use the mixer's pan matrix");
        return false;
    };
    if !dll.is_file() {
        println!("906 sound Steam Audio not used ({} not found): positioned voices use the mixer's pan matrix", dll.display());
        return false;
    }
    let rate = match mixer.lock() {
        Ok(m) => m.rate,
        Err(_) => return false,
    };
    // Opened outside the mixer lock (hash check and effect creation take tens of ms; the device callback
    // keeps rendering meanwhile).
    let t0 = std::time::Instant::now();
    match d2r_audio::steam_mixer::Steam::open(&dll, rate, output) {
        Ok(s) => {
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let Ok(mut m) = mixer.lock() else { return false };
            m.attach_steam(s);
            println!(
                "906 sound Steam Audio on, {} ({}; steam HOST POLICY): positioned voices through Steam Audio 4.8.1, one point per channel turned by the row's Spread ({} points at once, {rate} Hz, {}-frame blocks, started in {ms:.0} ms); the game's falloff stays, no reverb or occlusion; voices beyond the points, centred voices and music on the mixer's path; D2R_AUDIO_STEAM=0 off, D2R_AUDIO_STEAM_OUTPUT=headphones|speakers{}",
                output.name(),
                if output == d2r_audio::steam_mixer::Output::Headphones { "HRTF" } else { "Steam stereo panning" },
                d2r_audio::steam_mixer::SLOTS,
                d2r_audio::steam_mixer::BLOCK,
                note.map(|n| format!("; {n}")).unwrap_or_default()
            );
            true
        }
        Err(e) => {
            println!("906 sound Steam Audio not used ({}: {e}): positioned voices use the mixer's pan matrix", dll.display());
            false
        }
    }
}

fn async_load_switch(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}
enum Loaded {
    Clip(Arc<Clip>),
    Stream(Box<Stream>),
}
struct LoadJob {
    key: String,
    paths: Vec<String>,
    stream: bool,
    looped: bool,
}
struct LoadDone {
    key: String,
    got: Result<(String, Loaded), String>,
    ms: f64,
}
/// A reserved voice waiting for its file.
struct Waiting {
    id: u64,
    event: String,
    c: t::Choice,
    row: t::SoundRow,
    gain: f64,
    emit: Option<Emit>,
    asked: std::time::Instant,
}
struct Loader {
    tx: std::sync::mpsc::Sender<LoadJob>,
    /// preload: the low-priority queue (a play request's file is read before any queued preload).
    pre: std::sync::mpsc::Sender<LoadJob>,
    rx: std::sync::mpsc::Receiver<LoadDone>,
    /// Waiting voices by job key (one read per file: later requests for a loading clip join it).
    waiting: HashMap<String, Vec<Waiting>>,
}
impl Loader {
    /// The loader thread with its own installed-game reader (GameFiles or its own CASC handle).
    fn spawn() -> Result<Self, String> {
        let (tx, jobs) = std::sync::mpsc::channel::<LoadJob>();
        let (pre, pre_jobs) = std::sync::mpsc::channel::<LoadJob>();
        let (done, rx) = std::sync::mpsc::channel::<LoadDone>();
        std::thread::Builder::new()
            .name("906 sound load".into())
            .spawn(move || {
                use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
                let read = reader();
                loop {
                    // Play requests first; a preload only when no play request waits.
                    let j = match jobs.try_recv() {
                        Ok(j) => j,
                        Err(TryRecvError::Disconnected) => break,
                        Err(TryRecvError::Empty) => match pre_jobs.try_recv() {
                            Ok(j) => j,
                            Err(_) => match jobs.recv_timeout(std::time::Duration::from_millis(20)) {
                                Ok(j) => j,
                                Err(RecvTimeoutError::Timeout) => continue,
                                Err(RecvTimeoutError::Disconnected) => break,
                            },
                        },
                    };
                    let t0 = std::time::Instant::now();
                    let mut got = Err(format!("no installed file {:?}", j.paths));
                    for p in &j.paths {
                        if let Ok(b) = read(p) {
                            got = if j.stream {
                                Stream::open(p, b, j.looped).map(|s| (p.clone(), Loaded::Stream(Box::new(s)))).map_err(|e| format!("{p}: {e}"))
                            } else {
                                Clip::decode(p, b).map(|c| (p.clone(), Loaded::Clip(c)))
                            };
                            break;
                        }
                    }
                    if done.send(LoadDone { key: j.key, got, ms: t0.elapsed().as_secs_f64() * 1e3 }).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { tx, pre, rx, waiting: HashMap::new() })
    }
}

/// Preload sounds on the loader thread as soon as the level's needs are known, so the first
/// attack, hit or cast starts without a load delay. The plan includes these sounds from the
/// tables: every monster kind in the unit registry (the level's spawn kinds; monsounds `Attack1/2`,
/// `Weapon1/2`, `HitSound`, `DeathSound`, `Skill1..4`, `Footstep`, `Neutral`, and every `PlaySoundById`
/// of its HD `combined.timelines`); every castable skill (`cast::admitted`: skills.txt
/// `stsound` / `dosound`, its missile chain's `TravelSound` / `HitSound` / `ProgSound`, and the impact
/// sounds of the chain's hit classes, get-hit and death). Every variant of each group is decoded. Stream
/// rows (music, ambience) are excluded. This device-only schedule is a viewer policy.
/// The game's scheduling is unknown. Use `D2R_AUDIO_PRELOAD=0` to turn it off.
#[derive(Default)]
struct Preload {
    on: bool,
    kinds: std::collections::HashSet<String>,
    skills: std::collections::HashSet<u32>,
    /// Job keys sent by the preload (each file once per run).
    sent: std::collections::HashSet<String>,
    /// Job keys sent and not back yet.
    pending: std::collections::HashSet<String>,
    /// First queue time of the running batch.
    since: Option<std::time::Instant>,
    queued: usize,
    files: usize,
    bytes: usize,
    failed: usize,
    loader_ms: f64,
    next_check: u64,
    /// The running planning thread's answer.
    plan_rx: Option<std::sync::mpsc::Receiver<Result<Plan, String>>>,
}
/// Log the first refusal per sound name. Report subsequent counts on its next start
/// and every ten seconds while refusals continue. Retry timing is unchanged.
#[derive(Default)]
struct Refused {
    /// requested sound name -> refusals since its first refused line
    names: HashMap<String, u64>,
    window: u64,
    total: u64,
    /// refusal lines printed (first refusals and summaries)
    lines: u64,
    /// Voices released for higher-priority starts
    stolen: u64,
    next_summary: f64,
}

fn preload_switch(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// preload: one planning batch, made on the "906 sound preload plan" thread.
struct Plan {
    kinds: Vec<String>,
    skills: Vec<u32>,
    names: usize,
    unknown: usize,
    /// (job key, paths, looped) of every non-stream variant row of the names.
    files: Vec<(String, Vec<String>, bool)>,
    ms: f64,
}

/// preload: the sound names and files of `kinds` (monstats id, HD dir) and `skills`, from tables this
/// planning thread reads with its own reader (nothing of it runs on the frame thread).
fn plan(kinds: &[(String, String)], skills: &[u32]) -> Result<Plan, String> {
    let t0 = std::time::Instant::now();
    let read = reader();
    let bank = Bank::load(&*read)?;
    let skills_t = Tsv::parse(&read(t::SKILLS_TXT)?);
    let missiles = Tsv::parse(&read(t::MISSILES_TXT)?);
    let mut names: Vec<String> = Vec::new();
    if !kinds.is_empty() {
        let ms = Tsv::parse(&read(t::MONSTATS_TXT)?);
        let snd = Tsv::parse(&read(t::MONSOUNDS_TXT)?);
        for (m, hd) in kinds {
            if let Ok(r) = t::monster_sounds(&ms, &snd, m) {
                names.extend(r.attack.iter().chain(r.weapon.iter()).chain(r.skill.iter()).chain([&r.hit, &r.death, &r.footstep, &r.neutral]).flatten().cloned());
            }
            if hd.is_empty() {
                continue;
            }
            let path = format!("data/hd/character/enemy/{hd}/animation/combined.timelines");
            let Ok(tl) = read(&path).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).map_err(|e| e.to_string())) else { continue };
            for clip in tl["timelines"].as_object().into_iter().flat_map(|o| o.values()) {
                for e in clip["animationEvents"].as_array().into_iter().flatten() {
                    if e["type"] == "PlaySoundById" {
                        let id = e["eventParams"].as_array().into_iter().flatten().find(|p| p["parameterName"] == "id").and_then(|p| p["value"].as_str());
                        names.extend(id.map(str::to_owned));
                    }
                }
            }
        }
    }
    for &s in skills {
        let Ok(ss) = t::skill_sounds(&skills_t, &missiles, s) else { continue };
        names.extend([&ss.start, &ss.do_sound, &ss.client_start_sound].into_iter().flatten().cloned());
        let mut classes = vec![t::skill_hit_class(&skills_t, &ss.skill_name).unwrap_or(0)];
        if ss.skill == 97 {
            classes.push(i64::from(d2r_render::classfx::paladin_might::SMITE_HIT_CLASS));
        }
        let chain = ss.missile.as_ref().map(|m| t::missile_chain(&missiles, m).0).unwrap_or_default();
        for m in &chain {
            if let Ok(mr) = t::missile_sounds(&missiles, m) {
                names.extend([&mr.travel, &mr.hit, &mr.prog].into_iter().flatten().cloned());
                classes.push(mr.hit_class);
            }
        }
        let e = t::skill_element(&skills_t, &ss.skill_name).map(|e| e.etype);
        for c in classes {
            for c in [c, t::element_hit_class(c, e.as_deref())] {
                for death in [false, true] {
                    for i in t::impact_sounds(c, death).into_iter().flatten() {
                        names.extend(bank.row_indexed(i).map(|r| r.sound.clone()));
                    }
                }
            }
        }
    }
    names.sort();
    names.dedup();
    let (mut unknown, mut files, mut seen) = (0usize, Vec::new(), std::collections::HashSet::new());
    for n in &names {
        let Ok(r) = bank.resolve(n) else {
            unknown += 1;
            continue;
        };
        for v in 0..r.count {
            let row = &bank.rows[r.base + v];
            if row.stream {
                continue;
            }
            let paths = row.paths().to_vec();
            let key = paths.join("|");
            if seen.insert(key.clone()) {
                files.push((key, paths, row.looped));
            }
        }
    }
    Ok(Plan { kinds: kinds.iter().map(|k| k.0.clone()).collect(), skills: skills.to_vec(), names: names.len(), unknown, files, ms: t0.elapsed().as_secs_f64() * 1e3 })
}

/// A voice with 3D gains, re-evaluated every tick (listener moves; `Tracking` rows follow the unit).
struct Placed {
    voice: u64,
    emit: Emit,
    falloff: i64,
    spread: i64,
    channels: usize,
}

/// Per registry unit state.
#[derive(Default)]
struct MonUnit {
    /// Clip and clip time at the last tick (timeline window).
    clip: Option<(String, f32)>,
    /// 25 Hz counter of the last attack / hit (neutral rule) and of the last neutral voice.
    last_action: u32,
    last_neutral: u32,
    neutral_voice: Option<u64>,
    /// Audio time until which the unit is chilled (states.txt `cold`), None: not chilled yet.
    chill_until: Option<f64>,
}

/// Suppress neutral monster voices in the five towns.
const NEUTRAL_EXCLUDED_LEVELS: [i64; 5] = [1, 40, 75, 103, 109];

/// A cast taken this tick, waiting for its missile units (`cast_units`, after cast started them).
struct CastNote {
    skill: u32,
    /// The cast's target point (world).
    target: [f32; 3],
    /// Cast clip release point (s after the cast start).
    release: Option<f64>,
    sounds: SkillSounds,
}

struct Area {
    level: i64,
    override_handle: Option<String>,
    plan: AreaAmbience,
    bed: Option<(String, u64)>,
}

#[derive(Default)]
struct PreviewPlayback {
    time: f64,
    audition_voice: Option<u64>,
    unit: Option<(u64, String, String, String)>,
    delayed: Vec<(f64, String)>,
    animation_voices: Vec<u64>,
    skill: PreviewSkillVoices,
    block_event: Option<u64>,
    block_voices: Vec<u64>,
}

/// Combat block rows selected by the installed client for melee and projectile hit classes.
/// The preview draws once from the union of their individual playable HD members.
pub(super) fn shield_block_pool(bank: &Bank, mut exists: impl FnMut(&str) -> bool) -> Vec<usize> {
    let mut pending = std::collections::VecDeque::from(["block_weapon_1", "block_arrow_1"]);
    let mut groups = std::collections::HashSet::new();
    let mut paths = std::collections::HashSet::new();
    let mut members = Vec::new();
    while let Some(name) = pending.pop_front() {
        let Ok(group) = bank.resolve(name) else { continue };
        if !groups.insert(group.base) {
            continue;
        }
        for member in &bank.rows[group.base..group.base + group.count] {
            if !member.redirect.is_empty() {
                pending.push_back(&member.sound);
            } else if !member.file_name.is_empty() && member.volume_max > 0 && !member.looped && !member.stream
                && bank.channel_gain(&member.channel).is_ok()
                && let Some(path) = member.paths().into_iter().find(|path| exists(path))
                && paths.insert(path)
            {
                members.push(member.row);
            }
        }
    }
    members
}

#[derive(Default)]
struct PreviewSkillVoices {
    revision: u64,
    last_token: Option<u64>,
    nova_stride: Option<u64>,
    travel: HashMap<u64, SkillTravel>,
    voices: HashSet<u64>,
}

struct SkillTravel {
    voice: Option<u64>,
    world: [f32; 3],
    /// Only PrimePoisonNova parents accept high-bit children. Their ticks are ordered per cloud.
    puff_tick: Option<u64>,
}

const POISON_LOOP: &str = "object_poison_loop";
const PUFF_BIT: u64 = 1 << 63;

struct Audio {
    read: Box<dyn Fn(&str) -> Result<Vec<u8>, String>>,
    bank: Bank,
    skills: Tsv,
    missiles: Tsv,
    levels: Tsv,
    envs: Tsv,
    timelines: Option<serde_json::Value>,
    sel: Selector,
    block_selector: Selector,
    block_pool: Option<Vec<usize>>,
    mixer: Shared,
    sink: Sink,
    offline: OfflineClock,
    /// Wall time of the previous tick (LIVE recorder without a device pulls by the wall clock).
    wall: Option<std::time::Instant>,
    rec: Option<std::sync::mpsc::Receiver<Arc<TapBlock>>>,
    clips: HashMap<String, Arc<Clip>>,
    /// load: load uncached files off the frame thread (sound device runs; D2R_AUDIO_ASYNC_LOAD=0 off).
    async_load: bool,
    load: Option<Loader>,
    /// preload: level sounds decoded before first use (device runs; D2R_AUDIO_PRELOAD=0 off).
    pre: Preload,
    /// refused: voice-cap refusals, logged once per sound name (not once per attempt).
    refused: Refused,
    /// oneshot: a unit end stops its TravelSound only when the row loops (D2R_AUDIO_ONESHOT_PLAYOUT=0: every voice).
    oneshot: bool,
    /// compound: a unit's TravelSound joins a live instance of its sound by the row's `Compound` (D2R_AUDIO_COMPOUND=0 off).
    compound: bool,
    /// compound: live TravelSound instances (voice, HD row, start s, units joined), oldest first.
    insts: Vec<(u64, usize, f64, u64)>,
    /// Use the HD row's `Compound` window in counter ticks to join a live `HitSound` group.
    /// Otherwise select a variant and check voice admission. `D2R_AUDIO_IMPACT_COMPOUND=0`
    /// restores de-duplication by name and 25 Hz frame.
    impact: bool,
    /// impact HOST POLICY: the registry report and the missile-side contact report of one contact are paired
    /// (one report per contact, the producer invariant); D2R_AUDIO_IMPACT_PAIR=0 off.
    pair_on: bool,
    /// impact: the started gameplay voices the admission compares against (oldest first).
    act: Vec<Act>,
    /// impact: the pressure level (0..=125) and the counter it was last stepped for.
    press: u32,
    press_tick: Option<u32>,
    /// impact: `2d-voice-count + 3d-voice-count` of soundsettings.json (the pressure ratio's divisor).
    slots: u32,
    /// impact HOST POLICY: recent impact reports (missile, time, side, paired as a unit contact, paired with a
    /// created unit / its hit, sound tick of the report: pairframe).
    pair: std::collections::VecDeque<(String, f64, Side, bool, bool, u64)>,
    /// The unit-contact pairing also accepts reports up to [`PAIR_TICKS`] ticks apart.
    pair_frames: bool,
    /// cost tests: the old per-unit, per-tick clone of the timeline events (A/B).
    #[cfg(test)]
    timeline_clone_test: bool,
    /// cost (PF2, timing only): wall time of each sound tick step on the frame thread.
    cost: cost::Cost,
    /// Tests: the level the listener stands in (no plan rects in a unit test).
    #[cfg(test)]
    test_level: Option<i64>,
    /// bug 3: the connected client's area level (`host_area_tick`): `Some` once the host
    /// drives the level ambience and music from the server's level; then it owns the sound clock.
    host_area: Option<Option<i64>>,
    /// bug 3: an area voice of the host's tick (a connected game has no menu pause).
    area_play: bool,
    skill_rows: HashMap<u32, Option<SkillSounds>>,
    missile_rows: HashMap<String, Option<t::MissileSounds>>,
    casts_now: Vec<CastNote>,
    time: f64,
    ticks: u64,
    pending: Vec<(f64, Then)>,
    scope: VoiceScope,
    world_paused: bool,
    preview: PreviewPlayback,
    cinematic: cinematic::Playback,
    cinematic_sources: Option<Result<[cinematic::Scene; 5], String>>,
    area: Option<Area>,
    /// active Day/Night ambience phase (default Day; switches cleanly with 12-tick bed cross-fade & event swap).
    phase: Phase,
    sched: AmbientSchedule,
    /// Live scheduled ambient event voices (`HD Day Event` / `HD Night Event`),
    /// stopped on any level / act / SoundEnv change so Act II crickets never leak across act switches.
    ambient_events: Vec<u64>,
    logged_seconds: usize,
    no_level_said: bool,
    /// Sounding clips of the active avatar at the last `steps` call and their times (the drawn clip, and the run
    /// layer under a run + cast when the host passes one).
    anim: Vec<(String, f32)>,
    /// The avatar of `anim` and the sound time of the last `steps` call.
    anim_avatar: Option<AvatarId>,
    anim_at: Option<f64>,
    /// The sounding clips and sound time of every other player's actor at its last peer steps call
    /// (by player unit id), as `anim` / `anim_at` for the local hero.
    peer_anim: HashMap<u32, (Vec<(String, f32)>, f64)>,
    /// The clip and its time of each shape-shifted player body (shapeshift key) at the last tick.
    shape_clips: HashMap<u64, (String, f32)>,
    /// The voices started now belong to the local player's own unit: their sounds.txt `Priority`
    /// gets [`d2r_audio::mix::LOCAL_PLAYER_PRIORITY_BONUS`].
    hero: bool,
    /// Squared listener distance (px) of the voice `place_new` placed last (0: centred).
    place_dist2: f32,
    /// One-time UNRESOLVED / WITHHELD lines already printed.
    said: std::collections::HashSet<String>,
    /// Mixer bus per channel id (None: no path, voices mix straight to the output).
    buses: HashMap<String, Option<usize>>,
    /// `D2R_AUDIO_COMPRESSOR` (default on): the channel compressor stage.
    compressor: bool,
    /// Soundsettings.json falloff classes (None: every voice centred).
    falloffs: Option<t::Falloffs>,
    /// Player position (HD) of this tick: the listener.
    listener: [f32; 3],
    /// `D2R_AUDIO_3D` (default on): positioned voices; off = every voice centred.
    spatial: bool,
    /// gains: Advanced audio slider values the mixer has (255: not applied yet).
    categories: [u8; 8],
    /// emitters: map emitter states by key, the generation of the published list they follow, the
    /// deadline draw state, and per audioId the rejection distance in px (None: no usable sounds.txt row).
    emitters: HashMap<String, Emitter>,
    emitters_gen: u64,
    /// Object mode sound routine state per preset object (key `oloop<i>`).
    oloops: HashMap<String, ObjectLoopState>,
    /// Shared voice per resolved `sounds.txt` base row for `Compound < 0` object mode loops
    /// (torches, braziers, campfires, burning houses), tracking the closest active in-range object.
    oloop_compound: HashMap<usize, u64>,
    emitter_rng: u32,
    emitter_reject: HashMap<String, Option<PoolRow>>,
    /// emitters: most emitter voices at once (logged per new peak) and starts held by the budget.
    emitter_peak: usize,
    emitter_full: u64,
    /// pool: slots taken over from a playing emitter (its voice stopped, its emitter rescheduled).
    emitter_swaps: u64,
    placed: Vec<Placed>,
    /// monstats.txt + monsounds.txt (read on the first monster), rows per monstats id.
    mon_tables: Option<Option<(Tsv, Tsv)>>,
    /// states.txt + difficultylevels.txt (read on the first cold hit; the chill onsound).
    state_tables: Option<Option<(Tsv, Tsv)>>,
    mon_rows: HashMap<String, Option<t::MonSounds>>,
    /// Registry unit -> its class (from its events), for the superunique row.
    unit_class: HashMap<u64, units::UnitClass>,
    /// Superuniques.txt (read on the first superunique; None inside: unreadable).
    su_table: Option<Option<Tsv>>,
    /// combined.timelines per HD enemy directory (shared, not cloned per tick).
    mon_timelines: HashMap<String, Option<Arc<serde_json::Value>>>,
    /// monsters.json (monstats -> HD directory), read on the first server unit.
    hd_dirs: Option<HashMap<String, String>>,
    /// combined.timelines per player class entity directory (Amazon, Sorceress, Necromancer, Paladin, Barbarian, Druid, Assassin, Warlock).
    player_timelines: HashMap<String, Option<Arc<serde_json::Value>>>,
    unit_cursor: u64,
    /// Last Flee cry on the shared 25 Hz clock. Leave at least four ticks between cries.
    flee_stamp: u32,
    units: HashMap<u64, MonUnit>,
    /// (frozen, poisoned) of each registry unit at the last tick (state onsound edges).
    unit_states: HashMap<u64, (bool, bool)>,
    unit_pos: HashMap<u64, [f32; 3]>,
    /// This tick's position of each travel record with a live unit (mean of its live units).
    missile_pos: HashMap<u64, [f32; 3]>,
    /// Monster missile TravelSound voices following their flights (path launches).
    mon_travels: Vec<MonTravel>,
    /// `D2R_AUDIO_TRAVEL_3D` (default on): travel voices follow their missile.
    travel3d: bool,
    /// steam_mixer: Steam Audio is attached to the mixer (positioned voices get a Steer).
    steam_mixer: bool,
    /// Global neutral gate (counter) and the last counter the neutral handler ran for.
    neutral_next: u32,
    neutral_checked: Option<u32>,
    /// (sound name, time) of starts in the last second (dedup of a contact reported twice).
    recent: std::collections::VecDeque<(String, f64)>,
    /// TravelSound voices waiting for their units' lifecycle End events (castapi).
    travels: Vec<Travel>,
    travel_seq: u64,
    /// Surface footstep: (layer name, FootstepMaterial) per `terrainLayers` index, per biome stem.
    biome_steps: HashMap<String, Option<Vec<(String, String)>>>,
    /// Per unit kind: (window, layer, gait) of the last surface step logged.
    last_surface: HashMap<String, (String, u32, &'static str)>,
    /// The player's last hurt voice (sound player get-hit).
    player_hurt: Option<u64>,
    /// The last `surface` call ended on the game's classic path (empty material or no such name).
    surface_classic: bool,
    /// monstats2 `HitClass` per monstats id (None: unreadable).
    hit_classes: HashMap<String, Option<i64>>,
    /// Level music state.
    music: music::Music,
}

/// Play a monster's hit impacts and hurt voice only on get-hit entry (`UnitEvent::get_hit`).
/// Soft hits such as Static Field, Fire Wall, damage below the threshold and hits on frozen
/// units do not trigger this mode. `D2R_AUDIO_HIT_MODE_GATE=0` enables sounds for every hit.
fn hit_mode_gate() -> bool {
    !std::env::var("D2R_AUDIO_HIT_MODE_GATE").is_ok_and(|v| v == "0")
}

/// `D2R_AUDIO_COMPRESSOR=0|off|false|no` turns the channel compressor stage off.
/// Monsounds `Skill1`..`Skill4` when a monster (the Diablo avatar, a registry unit) enters mode S1..S4.
/// Set `D2R_AUDIO_MODE_SKILL=0` to disable sounds for these modes (8..11).
fn mode_skill_switch() -> bool {
    !std::env::var("D2R_AUDIO_MODE_SKILL").is_ok_and(|v| v == "0")
}

/// The Diablo avatar's animation sounds come from his own HD timelines and monsounds row
/// (`D2R_AUDIO_DIABLO_STEPS=0`: off, the old behaviour: his clips found no Sorceress timeline and were silent).
fn diablo_steps_switch() -> bool {
    !std::env::var("D2R_AUDIO_DIABLO_STEPS").is_ok_and(|v| v == "0")
}

/// SOURCE: monstats.txt `diablo` (MonSound `diablo`) and its HD directory `data/hd/character/enemy/diablo/`.
const DIABLO_MONSTATS: &str = "diablo";
const DIABLO_HD_DIR: &str = "diablo";

/// A clip that was not sounding at the last tick and is further in than this past the elapsed sound time was
/// entered mid-phase (s; one 25 Hz game frame of slack for the clock order inside a frame).
const ENTRY_SLACK_S: f32 = 0.04;
/// A ticker unit starting this close to a table-route voice of its skill and row
/// takes that voice over (two 25 Hz frames).
const TABLE_ADOPT_S: f64 = 0.08;

/// Clip-time windows `(from, to, from inclusive)` passed since the last tick, for one sounding clip.
/// `prev`: the clip's time at the last tick if it was sounding then; `elapsed`: sound time since the last tick (None:
/// the first tick).
/// - The same clip advancing (`now >= prev`): `(prev, now]` (empty when `now == prev`), or across the loop end for a
///   looped clip when `now < prev`.
/// - A non-looped clip restarting (`Some(prev)` with `now < prev`) or starting fresh (`None`): always `[0.0, now]`
///   inclusive, even when high attack or cast speed advances `now` past `elapsed + ENTRY_SLACK_S` within one tick.
/// - A looped clip entered mid-phase (`None` with `now > elapsed + ENTRY_SLACK_S`): only the elapsed part, so a run
///   clock that kept running under a run + cast layer (runcast) resumes without a burst of every event from time 0
///   (AUTHORED rule, no game source: the run + cast blend is the viewer's own).
fn clip_windows(prev: Option<f32>, now: f32, dur: f32, looped: bool, elapsed: Option<f32>) -> Vec<(f32, f32, bool)> {
    match (prev, looped) {
        (Some(p), _) if now >= p => {
            if now > p {
                vec![(p, now, false)]
            } else {
                Vec::new()
            }
        }
        (Some(p), true) => vec![(p, dur, false), (0.0, now, true)],
        (_, false) => vec![(0.0, now, true)],
        (None, true) => match elapsed {
            Some(e) if now > e + ENTRY_SLACK_S => vec![((now - e).max(0.0), now, false)],
            _ => vec![(0.0, now, true)],
        },
    }
}

fn compressor_switch() -> bool {
    !matches!(std::env::var("D2R_AUDIO_COMPRESSOR").map(|v| v.to_ascii_lowercase()).as_deref(), Ok("0" | "off" | "false" | "no"))
}

fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    let mut found = None;
    for (i, a) in args.iter().enumerate() {
        if a == name {
            found = args.get(i + 1).cloned();
        } else if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            found = Some(v.to_owned());
        }
    }
    found
}

/// Try GameFiles, then CASC, then the diagnostic extraction directory.
fn reader() -> Box<dyn Fn(&str) -> Result<Vec<u8>, String>> {
    let legacy = std::path::PathBuf::from(arg_value("--root").unwrap_or_else(|| ".".into())).join(".local/extracted");
    if d2r_assets::gamefiles::active().is_some() {
        return Box::new(move |rel: &str| d2r_assets::gamefiles::read_under(&legacy, rel).map_err(|e| e.to_string()));
    }
    match d2r_assets::casc::CascSource::locate() {
        Ok(c) => {
            let c = RefCell::new(c);
            Box::new(move |rel: &str| c.borrow_mut().read_raw(rel).map_err(|e| e.0))
        }
        Err(e) => {
            println!("906 sound WARNING no GameFiles and no CASC ({}): legacy extraction root {}", e.0, legacy.display());
            Box::new(move |rel: &str| d2r_assets::gamefiles::read_under(&legacy, rel).map_err(|e| e.to_string()))
        }
    }
}

fn start() -> State {
    if !enabled() {
        println!("906 sound off (Sound On off: D2R_AUDIO=0 or the options row; live: switching it on starts the sound)");
        return State::Disabled;
    }
    let k = match kind() {
        Ok(k) => k,
        Err(why) => {
            println!("906 sound off ({why})");
            return State::Off;
        }
    };
    match Audio::open(k) {
        Ok(a) => State::On(Box::new(a)),
        Err(e) => {
            println!("906 sound off: {e}");
            State::Off
        }
    }
}

impl Audio {
    fn open(kind: Kind) -> Result<Self, String> {
        let read = reader();
        let prewarmed = PREWARM_TABLES
            .lock()
            .ok()
            .and_then(|mut s| s.take())
            .and_then(|h| h.join().ok());
        let PrewarmedTables { bank, skills, missiles, levels, envs, settings, timelines } = match prewarmed {
            Some(Ok(tables)) => tables,
            Some(Err(_)) | None => load_tables(&*read)?,
        };
        let cap = |k: &str| settings["system"][k].as_u64().map(|v| v as usize).ok_or(format!("{SOUNDSETTINGS_HD}: no system.{k}"));
        let caps = [cap("2d-voice-count")?, cap("3d-voice-count")?];
        let falloffs = match t::Falloffs::from_settings(&settings) {
            Ok(f) => Some(f),
            Err(e) => {
                println!("906 sound WARNING {e} (every voice centred)");
                None
            }
        };
        let spatial = spatial();
        if let Some(f) = &falloffs {
            println!(
                "906 sound 3D voices {} (D2R_AUDIO_3D): monster and contact sounds positioned, falloff minimum {:?} px by sounds.txt Falloff class, rolloff {}, listener {:?} ({SOUNDSETTINGS_HD}); unit placement assumes the map emitter projection; missile travel voices follow their missile (travel3d, D2R_AUDIO_TRAVEL_3D=0 centred); cast / ambience / player footstep voices centred",
                if spatial { "on" } else { "OFF" },
                f.minimum,
                f.rolloff,
                f.listener
            );
        }
        let timelines = match timelines {
            Ok(v) => Some(v),
            Err(e) => {
                println!("906 sound WARNING {}: {e} (travel sounds withheld: no release point)", cast::SORC_TIMELINES);
                None
            }
        };
        let (mixer, sink) = match kind {
            Kind::Capture(path) => {
                let c = Capture::create(std::path::Path::new(&path), CAPTURE_RATE).map_err(|e| format!("capture {path}: {e}"))?;
                println!("906 sound capture {} ({} Hz 16-bit stereo, sim time; no device opened)", c.path.display(), CAPTURE_RATE);
                let mut m = Mixer::new(CAPTURE_RATE, caps);
                let wav = m.tap(REC_TAP_BLOCKS);
                (Arc::new(Mutex::new(m)), Sink::Capture(c, wav))
            }
            Kind::Pull => {
                println!("906 sound device-free mix for the recorder ({CAPTURE_RATE} Hz stereo, frame step; no device opened)");
                (Arc::new(Mutex::new(Mixer::new(CAPTURE_RATE, caps))), Sink::Pull)
            }
            Kind::Device => {
                let (device, config, name) = d2r_audio::mix::Output::probe()?;
                let mixer: Shared = Arc::new(Mutex::new(Mixer::new(config.sample_rate, caps)));
                let o = d2r_audio::mix::Output::open(device, config, name, mixer.clone())?;
                println!("906 sound device {:?} {} Hz {} ch", o.name, o.rate, o.channels);
                (mixer, Sink::Device(o))
            }
            Kind::Host(mixer) => {
                if let Ok(m) = mixer.lock() {
                    println!("906 sound hosted: the host's mixer {} Hz, voices 2D {} 3D {} (the host's caps; no device opened)", m.rate, caps[0], caps[1]);
                }
                (mixer, Sink::Host)
            }
        };
        rec::audio_source(mixer.lock().map_err(|_| "mixer poisoned")?.rate, 2);
        // steam_mixer: Steam Audio for positioned voices (phonon.dll beside the exe).
        let steam_mixer = !hosted() && steam_attach(&mixer); // The host's mixer keeps its own panning
        let compressor = compressor(); // live: the options row, else D2R_AUDIO_COMPRESSOR
        // Priority voice stealing at a full cap (D2R_AUDIO_STEAL=0: refuse only, the old rule).
        let steal = preload_switch(std::env::var("D2R_AUDIO_STEAL").ok().as_deref());
        let (effects, ambience) = bestiary_volumes();
        if let Ok(mut m) = mixer.lock() {
            if !hosted() {
                // A host keeps its own stealing and compressor settings
                m.steal = steal;
                m.bypass_compressors = !compressor; // live: before the first block
            }
            m.set_music_ducked(BESTIARY_AUDIO.lock().is_ok_and(|ui| ui.open));
            m.set_bestiary_volumes(effects, ambience);
        }
        println!("906 sound voice stealing {} (steal: a start at a full voice cap releases the lowest sounds.txt Priority voice of its class when that is below its own, else it is refused; voice selection is an assumption, map emitters use a separate pool; D2R_AUDIO_STEAL=0 off)", if steal { "on" } else { "OFF" });
        println!(
            // The music note of this line.
            "906 sound on: tables {:?}, {}; voices 2D {} 3D {} ({SOUNDSETTINGS_HD}); counter {COUNTER_HZ} Hz (HYPOTHESIS); selector seed {:?} (AUTHORED); day phase (SOURCE camp); channel compressor {} (Sound Compressor, D2R_AUDIO_COMPRESSOR; live live); other channel DSP NOT reproduced (3D falloff: the 3D voices line); level music: music lines",
            t::INPUTS,
            SOUNDSETTINGS_HD,
            caps[0],
            caps[1],
            SELECTOR_SEED,
            if compressor { "on" } else { "OFF" }
        );
        let async_load = matches!(sink, Sink::Device(_) | Sink::Host) && async_load_switch(std::env::var("D2R_AUDIO_ASYNC_LOAD").ok().as_deref()); // load
        Ok(Audio {
            read,
            bank,
            skills,
            missiles,
            levels,
            envs,
            timelines,
            sel: Selector::new(SELECTOR_SEED.0, SELECTOR_SEED.1),
            block_selector: {
                use std::hash::BuildHasher;
                let seed = std::collections::hash_map::RandomState::new().hash_one("Bestiary shield block");
                Selector::new(seed as u32, (seed >> 32) as u32)
            },
            block_pool: None,
            mixer,
            sink,
            clips: HashMap::new(),
            async_load,
            load: None,
            pre: Preload { on: async_load && preload_switch(std::env::var("D2R_AUDIO_PRELOAD").ok().as_deref()), ..Default::default() },
            refused: Refused::default(),
            oneshot: preload_switch(std::env::var("D2R_AUDIO_ONESHOT_PLAYOUT").ok().as_deref()),
            compound: preload_switch(std::env::var("D2R_AUDIO_COMPOUND").ok().as_deref()),
            insts: Vec::new(),
            impact: preload_switch(std::env::var("D2R_AUDIO_IMPACT_COMPOUND").ok().as_deref()),
            pair_on: preload_switch(std::env::var("D2R_AUDIO_IMPACT_PAIR").ok().as_deref()),
            act: Vec::new(),
            press: 0,
            press_tick: None,
            slots: (caps[0] + caps[1]) as u32,
            pair: std::collections::VecDeque::new(),
            pair_frames: preload_switch(std::env::var("D2R_AUDIO_IMPACT_PAIR_FRAMES").ok().as_deref()),
            #[cfg(test)]
            timeline_clone_test: false,
            cost: cost::Cost::new(cost::cost_switch(std::env::var("D2R_AUDIO_COST").ok().as_deref())),
            #[cfg(test)]
            test_level: None,
            host_area: None,
            area_play: false,
            skill_rows: HashMap::new(),
            missile_rows: HashMap::new(),
            casts_now: Vec::new(),
            time: 0.0,
            ticks: 0,
            pending: Vec::new(),
            scope: VoiceScope::Gameplay,
            world_paused: false,
            preview: PreviewPlayback::default(),
            cinematic: cinematic::Playback::default(),
            cinematic_sources: None,
            area: None,
            phase: Phase::Day,
            sched: AmbientSchedule::default(),
            ambient_events: Vec::new(),
            logged_seconds: 0,
            offline: OfflineClock::default(),
            wall: None,
            rec: None,
            no_level_said: false,
            anim: Vec::new(),
            anim_avatar: None,
            anim_at: None,
            peer_anim: HashMap::new(),
            shape_clips: HashMap::new(),
            hero: false,
            place_dist2: 0.0,
            said: Default::default(),
            buses: HashMap::new(),
            compressor,
            falloffs,
            listener: [0.0; 3],
            spatial,
            categories: [255; 8],
            emitters: HashMap::new(),
            emitters_gen: 0,
            oloops: HashMap::new(),
            oloop_compound: HashMap::new(),
            emitter_rng: EMITTER_SEED,
            emitter_reject: HashMap::new(),
            emitter_peak: 0,
            emitter_full: 0,
            emitter_swaps: 0,
            placed: Vec::new(),
            mon_tables: None,
            state_tables: None,
            mon_rows: HashMap::new(),
            unit_class: HashMap::new(),
            su_table: None,
            mon_timelines: HashMap::new(),
            hd_dirs: None,
            player_timelines: HashMap::new(),
            unit_cursor: 0,
            flee_stamp: 0,
            unit_states: HashMap::new(),
            units: HashMap::new(),
            unit_pos: HashMap::new(),
            missile_pos: HashMap::new(),
            mon_travels: Vec::new(),
            travel3d: travel3d_switch(std::env::var("D2R_AUDIO_TRAVEL_3D").ok().as_deref()),
            steam_mixer,
            neutral_next: 0,
            neutral_checked: None,
            recent: Default::default(),
            travels: Vec::new(),
            travel_seq: 0,
            biome_steps: HashMap::new(),
            last_surface: HashMap::new(),
            player_hurt: None,
            surface_classic: false,
            hit_classes: HashMap::new(),
            music: music::Music::new(),
        })
    }

    /// The mixer bus of `channel` (created on first use): its soundchannels.json path to the root,
    /// each group with its `compressor` nodes when the stage is on. Other node types are listed
    /// once as not reproduced.
    fn bus_for(&mut self, channel: &str) -> Option<usize> {
        if let Some(b) = self.buses.get(channel) {
            return *b;
        }
        let bus = match self.bank.channel_path(channel) {
            Ok(path) => {
                let mut spec = Vec::new();
                let mut lines = Vec::new();
                for (id, nodes) in &path {
                    let mut comps = Vec::new();
                    for n in nodes {
                        if n.kind == "compressor" {
                            let (p, skipped) = CompressorParams::from_node(|k| n.param(k));
                            lines.push(format!(
                                "906 sound channel {id} compressor threshold {} dB attack {} ms release {} ms makeup {} dB{}{}",
                                p.threshold_db,
                                p.attack_ms,
                                p.release_ms,
                                p.makeup_db,
                                if skipped.is_empty() { String::new() } else { format!(" (out of range, game default kept: {})", skipped.join(", ")) },
                                if self.compressor { "" } else { " OFF (Sound Compressor / D2R_AUDIO_COMPRESSOR; bypassed, live)" }
                            ));
                            comps.push(p); // live: always built; `Mixer::bypass_compressors` follows the switch
                        } else {
                            lines.push(format!("906 sound channel {id} DSP node {} {:?} NOT reproduced (UNRESOLVED)", n.kind, n.params));
                        }
                    }
                    spec.push((id.clone(), comps));
                }
                for l in lines {
                    self.say_once(&l.clone(), l);
                }
                cost::lock(&self.mixer).ok().map(|mut m| m.bus(&spec))
            }
            Err(e) => {
                self.say_once(channel, format!("906 sound channel {channel}: {e} (no bus: mixed without channel DSP)"));
                None
            }
        };
        self.buses.insert(channel.to_owned(), bus);
        bus
    }

    fn counter(&self) -> u32 {
        (self.time * COUNTER_HZ).floor() as u32
    }

    /// Select `name`, decode/open its file, start a voice. Logs one line per start.
    fn play(&mut self, event: &str, name: &str) -> Option<u64> {
        self.play_on(event, name, None)
    }

    /// Play a sound with an optional channel override for the local player's footsteps.
    fn play_on(&mut self, event: &str, name: &str, channel: Option<&str>) -> Option<u64> {
        self.play_with(event, name, channel, None, 1.0)
    }

    /// `play_on` at an optional world position (3D voice gains, sound_mon) with an extra voice
    /// gain (monsounds `Wea1Vol` / `Wea2Vol`).
    fn play_with(&mut self, event: &str, name: &str, channel: Option<&str>, emit: Option<Emit>, extra_gain: f32) -> Option<u64> {
        let preview_actor = self.scope == VoiceScope::Bestiary
            && matches!(&emit, Some(Emit::Unit(id, _)) if *id == crate::bestiary_view::PREVIEW_ID);
        let emit = if self.scope == VoiceScope::Bestiary { None } else { emit };
        let unit = match &emit {
            Some(Emit::Unit(id, _)) => Some(*id),
            _ => None,
        };
        let v = self.play_full(event, name, channel, emit, extra_gain, None);
        // A registry unit's voice of the death stop group is remembered for its death.
        self.vocal(event, unit, v);
        if preview_actor {
            self.preview.animation_voices.extend(v);
        }
        v
    }

    /// `play_with`; `emitter` = Some(runtime loop) for an emitters voice: it enters the mixer with
    /// [`EMITTER_PRIORITY`] (outside the voice caps: pool's 12 emitter slots admit it)
    /// and, with the runtime loop, loops whatever the row's `Loop` (the map emitter's loop request when both
    /// delay bounds are zero, with the whole file as the loop extent).
    fn play_full(&mut self, event: &str, name: &str, channel: Option<&str>, emit: Option<Emit>, extra_gain: f32, emitter: Option<bool>) -> Option<u64> {
        self.play_full_mode(event, name, channel, emit, extra_gain, emitter, false)
    }

    fn play_full_mode(&mut self, event: &str, name: &str, channel: Option<&str>, emit: Option<Emit>, extra_gain: f32, emitter: Option<bool>, force_no_random: bool) -> Option<u64> {
        if self.world_paused && self.scope == VoiceScope::Gameplay && !self.area_play {
            return None;
        }
        let c = if force_no_random {
            self.sel.select_no_random(&self.bank, name)
        } else {
            self.sel.select(&self.bank, name)
        };
        let c = match c {
            Ok(c) => c,
            Err(e) => {
                println!("906 sound {event} {name}: {e} (silent)");
                return None;
            }
        };
        self.play_choice(event, c, channel, emit, extra_gain, emitter, true)
    }

    fn play_choice(&mut self, event: &str, c: t::Choice, channel: Option<&str>, emit: Option<Emit>, extra_gain: f32, emitter: Option<bool>, allow_async: bool) -> Option<u64> {
        // cost (timing only): each start by its outcome.
        let b = self.cost.begin();
        let refused = self.refused.total;
        let v = self.play_choice_inner(event, c, channel, emit, extra_gain, emitter, allow_async);
        let k = match v {
            Some(_) => cost::S_START_OK,
            None if self.refused.total != refused => cost::S_START_REFUSED,
            None => cost::S_START_OTHER,
        };
        self.cost.add_nested(k, b);
        v
    }

    fn play_choice_inner(&mut self, event: &str, c: t::Choice, channel: Option<&str>, emit: Option<Emit>, extra_gain: f32, emitter: Option<bool>, allow_async: bool) -> Option<u64> {
        let name = &c.requested;
        let mut row = self.bank.rows[c.row].clone();
        // The diagnostic filter `D2R_AUDIO_SOLO=<text>` starts only
        // voices whose requested name or sounds.txt row contains <text>; every other start is skipped (music, bed,
        // emitters, skills). Unset: no effect.
        if let Some(solo) = std::env::var("D2R_AUDIO_SOLO").ok().filter(|v| !v.is_empty()) {
            if !name.contains(solo.as_str()) && !row.sound.contains(solo.as_str()) {
                self.say_once("solo", format!("906 sound solo: only voices containing {solo:?} start (D2R_AUDIO_SOLO, diagnostic)"));
                return None;
            }
        }
        if let Some(ch) = channel {
            row.channel = ch.to_owned();
        }
        // NPC Speech "Text Only" keeps an NPC conversation line (channel vo/eax/dialog_*, `<npc>_act<N>_...`,
        // not a greeting) from starting in the game world; every other row is unaffected, and so is a manual audition
        // (Bestiary Sounds picks and other menu sounds play in the Menu scope, the Bestiary preview in its own scope:
        // npc130, AUTHORED) (audio/npc_speech.rs).
        let speech = npc_speech::npc_speech();
        if self.scope == VoiceScope::Gameplay && !npc_speech::voice_allowed(speech, &row.sound, &row.channel) {
            self.say_once("npc", format!("906 sound npc: NPC Speech {:?}: NPC conversation voice lines do not start (text only)", speech.label()));
            return None;
        }
        if emitter.is_none() && self.hero {
            // Only local player sounds receive the priority bonus of 80. The reference is MIT-licensed.
            row.priority += d2r_audio::mix::LOCAL_PLAYER_PRIORITY_BONUS;
        }
        if let Some(runtime_loop) = emitter {
            row.priority = EMITTER_PRIORITY;
            if runtime_loop {
                row.looped = true;
                row.block1 = -1;
                if let Some(f) = &self.falloffs {
                    if row.fade_in == 0 {
                        row.fade_in = f.hd_emitter_fade_in_ticks;
                    }
                    if row.fade_out == 0 {
                        row.fade_out = f.hd_emitter_fade_out_ticks;
                    }
                }
            } else {
                // ord18 systemic emitter delay guard: an AudioEmitterComponent with non-zero randomDelay
                // (`runtime_loop == false`) is a scheduled periodic trigger, never a permanent infinite loop
                // even if its sounds.txt row carries Loop=1 (e.g. event_fe_act_2/3_torchloop_hd).
                row.looped = false;
            }
        }
        // Scheduled periodic `HD Day Event` / `HD Night Event` rows (e.g. Act II
        // `event_town_2_day_hd_1` -> `desertinsectloop1_hd.flac`, `Loop=1`, 1.55 s) are one-shot scheduled triggers,
        // never permanent infinite loops that outlive their schedule or act.
        if event == "ambient event" {
            row.looped = false;
        }
        let gain = match self.bank.channel_gain(&row.channel) {
            Ok((g, _)) => g * c.volume as f64 / 255.0 * extra_gain as f64,
            Err(e) => {
                println!("906 sound {event} {name} -> {}: {e} (silent)", row.sound);
                return None;
            }
        };
        if self.scope == VoiceScope::Gameplay {
            self.recent.push_back((name.to_owned(), self.time));
        }
        // load: a decoded clip starts from the cache without reading its file again (the first
        // readable path is the cached one: an earlier path that failed to read was never cached).
        let cached = if row.stream { None } else { row.paths().into_iter().find_map(|p| self.clips.get(&p).map(|c| (p, c.clone()))) };
        if cached.is_none() && allow_async && self.async_load && rec::audio_wanted() != Some(true) {
            return self.load_async(event, c, row, gain, emit);
        }
        let (path, src) = match cached {
            Some((p, clip)) => (p, Source::Clip(clip)),
            None => self.load_now(event, name, &row)?,
        };
        self.arm(event, &c, row, gain, emit, path, src, None)
    }

    /// Read and decode a row's file on this thread (capture / OFFLINE runs, D2R_AUDIO_ASYNC_LOAD=0).
    fn load_now(&mut self, event: &str, name: &str, row: &t::SoundRow) -> Option<(String, Source)> {
        let b = self.cost.begin();
        let r = self.load_now_inner(event, name, row);
        self.cost.add_nested(cost::S_SYNC_LOAD, b);
        r
    }

    fn load_now_inner(&mut self, event: &str, name: &str, row: &t::SoundRow) -> Option<(String, Source)> {
        {
            {
                let mut found = None;
                for p in row.paths() {
                    if let Ok(b) = (self.read)(&p) {
                        found = Some((p, b));
                        break;
                    }
                }
                let Some((path, bytes)) = found else {
                    println!("906 sound {event} {name} -> {}: no installed file {:?} (silent)", row.sound, row.paths());
                    return None;
                };
                let src = if row.stream {
                    match Stream::open(&path, bytes, row.looped) {
                        Ok(s) => Source::Stream(Box::new(s)),
                        Err(e) => {
                            println!("906 sound {event} {path}: {e} (silent)");
                            return None;
                        }
                    }
                } else {
                    match Clip::decode(&path, bytes) {
                        Ok(clip) => {
                            self.clips.insert(path.clone(), clip.clone());
                            Source::Clip(clip)
                        }
                        Err(e) => {
                            println!("906 sound {event} {e} (silent)");
                            return None;
                        }
                    }
                };
                Some((path, src))
            }
        }
    }

    /// load: reserve the voice now and hand the file to the loader thread.
    fn load_async(&mut self, event: &str, c: t::Choice, row: t::SoundRow, gain: f64, emit: Option<Emit>) -> Option<u64> {
        if self.load.is_none() {
            match Loader::spawn() {
                Ok(l) => self.load = Some(l),
                Err(e) => {
                    println!("906 sound load: no loader thread ({e}); files load on the frame thread");
                    self.async_load = false;
                    let (path, src) = self.load_now(event, &c.requested, &row)?;
                    return self.arm(event, &c, row, gain, emit, path, src, None);
                }
            }
        }
        let spec = VoiceSpec {
            gain: gain as f32,
            pitch_percent: c.pitch_percent,
            fade_in_ticks: row.fade_in,
            fade_out_ticks: row.fade_out,
            looped: row.looped,
            loop_start: 0,
            is_2d: row.is_2d,
            bus: self.bus_for(&row.channel),
        };
        let Some(id) = self.reserve(spec, row.priority) else {
            let line = format!("906 sound start frame {} t {:.3}s {event} {} -> {} REJECTED (voice cap) before loading", self.ticks, self.time, c.chain.join(" -> "), row.sound);
            self.refused(&c.requested, line);
            return None;
        };
        self.record(id, &c, &row);
        let l = self.load.as_mut()?;
        let paths = row.paths();
        let key = if row.stream { format!("{id}#stream") } else { paths.join("|") };
        println!("906 sound load frame {} t {:.3}s {event} {}: loading {:?} off the frame thread; voice {id} waits", self.ticks, self.time, row.sound, paths.first());
        let first = !l.waiting.contains_key(&key);
        l.waiting.entry(key.clone()).or_default().push(Waiting { id, event: event.to_owned(), c, row: row.clone(), gain, emit, asked: std::time::Instant::now() });
        if first && l.tx.send(LoadJob { key, paths: paths.to_vec(), stream: row.stream, looped: row.looped }).is_err() {
            println!("906 sound load: the loader thread is gone; voice {id} silent");
            cost::lock(&self.mixer).ok()?.stop(id);
            return None;
        }
        Some(id)
    }

    /// load: start the voices whose files arrived (each sound tick, before this tick's events).
    fn poll_loads(&mut self) {
        let Some(l) = self.load.as_mut() else { return };
        let mut ready = Vec::new();
        while let Ok(d) = l.rx.try_recv() {
            let waiters = l.waiting.remove(&d.key).unwrap_or_default();
            ready.push((d, waiters));
        }
        for (d, waiters) in ready {
            if self.pre.pending.remove(&d.key) {
                self.pre.loader_ms += d.ms;
                match &d.got {
                    Ok((_, Loaded::Clip(c))) => {
                        self.pre.files += 1;
                        self.pre.bytes += c.bytes();
                    }
                    _ => self.pre.failed += 1,
                }
            }
            match d.got {
                Ok((path, Loaded::Clip(clip))) => {
                    self.clips.insert(path.clone(), clip.clone());
                    for w in waiters {
                        let waited = w.asked.elapsed().as_secs_f64() * 1e3;
                        self.arm(&w.event, &w.c, w.row, w.gain, w.emit, path.clone(), Source::Clip(clip.clone()), Some((w.id, d.ms, waited)));
                    }
                }
                Ok((path, Loaded::Stream(s))) => {
                    let mut src = Some(Source::Stream(s));
                    for w in waiters {
                        let waited = w.asked.elapsed().as_secs_f64() * 1e3;
                        if let Some(src) = src.take() {
                            self.arm(&w.event, &w.c, w.row, w.gain, w.emit, path.clone(), src, Some((w.id, d.ms, waited)));
                        }
                    }
                }
                Err(e) => {
                    for w in waiters {
                        println!("906 sound {} {} -> {}: {e} (silent; loaded off the frame thread in {:.0} ms)", w.event, w.c.requested, w.row.sound, d.ms);
                        if let Ok(mut m) = cost::lock(&self.mixer) {
                            m.stop(w.id);
                        }
                    }
                }
            }
        }
        if self.pre.pending.is_empty() {
            if let Some(t0) = self.pre.since.take() {
                let p = &self.pre;
                println!(
                    "906 sound preload done frame {} t {:.3}s: {} of {} files decoded ({:.1} MB PCM in RAM in all), {} not readable; {:.0} ms after the first queue (loader time {:.0} ms)",
                    self.ticks, self.time, p.files, p.queued, p.bytes as f64 / 1048576.0, p.failed, t0.elapsed().as_secs_f64() * 1e3, p.loader_ms
                );
            }
        }
    }

    /// preload: twice a second, look for new registry kinds and castable skills (a registry lock and a
    /// list: no file, no table here) and hand them to a planning thread; queue a finished plan's files on
    /// the loader's low-priority queue (hash look-ups only). Reads, parses and decodes run off this thread.
    fn preload(&mut self) {
        if !self.pre.on || !self.async_load {
            return;
        }
        if let Some(rx) = &self.pre.plan_rx {
            match rx.try_recv() {
                Ok(r) => {
                    self.pre.plan_rx = None;
                    self.queue_plan(r);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.pre.plan_rx = None;
                    println!("906 sound preload: the planning thread ended without a plan; this batch is not preloaded");
                }
            }
        }
        if self.ticks < self.pre.next_check {
            return;
        }
        self.pre.next_check = self.ticks + 30;
        let known = &self.pre.kinds;
        let kinds: Vec<(String, String)> = units::with_units(|r| r.kinds().iter().filter(|k| !known.contains(&k.monstats)).map(|k| (k.monstats.clone(), k.hd_dir.clone())).collect());
        let mut skills: Vec<u32> = cast::admitted().into_iter().filter(|s| !self.pre.skills.contains(s)).collect();
        // The equipped melee actions admit Sacrifice and Smite outside the spell registry.
        if d2r_render::classes::on() {
            for skill in [96, 97] {
                if !self.pre.skills.contains(&skill) && !skills.contains(&skill) {
                    skills.push(skill);
                }
            }
        }
        if kinds.is_empty() && skills.is_empty() {
            return;
        }
        self.pre.kinds.extend(kinds.iter().map(|k| k.0.clone()));
        self.pre.skills.extend(skills.iter().copied());
        let (tx, rx) = std::sync::mpsc::channel();
        match std::thread::Builder::new().name("906 sound preload plan".into()).spawn(move || {
            let _ = tx.send(plan(&kinds, &skills));
        }) {
            Ok(_) => self.pre.plan_rx = Some(rx),
            Err(e) => {
                println!("906 sound preload: no planning thread ({e}); nothing preloaded");
                self.pre.on = false;
            }
        }
    }

    /// preload: queue a plan's files that are neither decoded nor loading (each file once per run).
    fn queue_plan(&mut self, r: Result<Plan, String>) {
        let p = match r {
            Ok(p) => p,
            Err(e) => {
                println!("906 sound preload: planning failed ({e}); this batch is not preloaded");
                return;
            }
        };
        if self.load.is_none() {
            match Loader::spawn() {
                Ok(l) => self.load = Some(l),
                Err(e) => {
                    println!("906 sound preload: no loader thread ({e}); nothing preloaded");
                    self.pre.on = false;
                    return;
                }
            }
        }
        let Some(l) = self.load.as_mut() else { return };
        let (mut cached, mut queued) = (0usize, 0usize);
        let total = p.files.len();
        for (key, paths, looped) in p.files {
            if paths.iter().any(|x| self.clips.contains_key(x)) {
                cached += 1;
                continue;
            }
            if l.waiting.contains_key(&key) || !self.pre.sent.insert(key.clone()) {
                continue; // loading already (a play request or an earlier batch)
            }
            l.waiting.insert(key.clone(), Vec::new()); // a play request for it joins this load
            self.pre.pending.insert(key.clone());
            if l.pre.send(LoadJob { key, paths, stream: false, looped }).is_err() {
                break;
            }
            queued += 1;
        }
        if queued > 0 && self.pre.since.is_none() {
            self.pre.since = Some(std::time::Instant::now());
        }
        self.pre.queued += queued;
        println!(
            "906 sound preload frame {} t {:.3}s: kinds {:?}, skills {:?}: {} sound names, {total} files (planned off the frame thread in {:.0} ms) -> {queued} queued on the loader thread (low priority; {cached} decoded already, {} names not in sounds.txt; stream rows not preloaded; D2R_AUDIO_PRELOAD=0 off)",
            self.ticks, self.time, p.kinds, p.skills, p.names, p.ms, p.unknown
        );
    }

    /// Start (or, load, fill the reserved voice of) a selected row with its decoded source.
    #[allow(clippy::too_many_arguments)]
    fn arm(&mut self, event: &str, c: &t::Choice, row: t::SoundRow, gain: f64, emit: Option<Emit>, path: String, src: Source, reserved: Option<(u64, f64, f64)>) -> Option<u64> {
        let len = match &src {
            Source::Clip(c) => c.frames.len() as u64,
            Source::Stream(_) | Source::Pending => u64::MAX,
        };
        let channels = match &src {
            Source::Clip(c) => c.source_channels,
            Source::Stream(s) => s.source_channels,
            Source::Pending => 2,
        };
        let (matrix, placed, where_, steer) = self.place_new(emit, &row, channels);
        let dist2 = self.place_dist2;
        let bus = self.bus_for(&row.channel);
        let spec = VoiceSpec {
            gain: gain as f32,
            pitch_percent: c.pitch_percent,
            fade_in_ticks: row.fade_in,
            fade_out_ticks: row.fade_out,
            looped: row.looped,
            loop_start: if row.block1 > 0 && (row.block1 as u64) < len { row.block1 as u64 } else { 0 },
            is_2d: row.is_2d,
            bus,
        };
        let id = match reserved {
            None => {
                let v = self.start(src, spec, matrix, steer, row.priority);
                if let (Some(v), true) = (v, dist2 > 0.0) {
                    if let Ok(mut m) = cost::lock(&self.mixer) {
                        m.set_distance(v, dist2); // The steal rule's distance order
                    }
                }
                v
            }
            Some((v, ms, waited)) => {
                let filled = {
                    let mut m = cost::lock(&self.mixer).ok()?;
                    let ok = m.fill(v, src, spec.loop_start, matrix);
                    m.set_steer(v, steer); // steam_mixer
                    m.set_distance(v, dist2); // The steal rule's distance order
                    ok
                };
                if !filled {
                    println!("906 sound load {event} {}: voice {v} was stopped while its file loaded ({ms:.0} ms); not started", row.sound);
                    return None;
                }
                println!("906 sound load {event} {}: {path} loaded off the frame thread in {ms:.0} ms; voice {v} starts {waited:.0} ms after the request", row.sound);
                Some(v)
            }
        };
        if let (Some(v), None) = (id, reserved) {
            self.record(v, c, &row);
        }
        // duration ( Act II crickets): the row's sounds.txt `Duration` ends the voice, loops included
        // (`Mixer::set_duration`; 1.14d `UpdateAllChannels`). The looping cricket and frog events no longer stack.
        // HOST POLICY: map emitter voices (pool, D2R only, no 1.14d counterpart; a continuous emitter forces its
        // row to loop) keep their own schedule; whether D2R applies `Duration` to them is UNRESOLVED.
        if let Some(v) = id.filter(|_| row.duration > 0 && row.priority != EMITTER_PRIORITY) {
            if let Ok(mut m) = cost::lock(&self.mixer) {
                m.set_duration(v, row.duration);
            }
        }
        if let (Some(v), Some(mut p)) = (id, placed) {
            p.voice = v;
            self.placed.push(p);
        }
        #[cfg(test)]
        if let Ok(mut h) = monster_tests::HISTORY.lock() {
            h.push((self.time, event.to_owned(), row.sound.clone(), matrix.map(|m| [m[0] + m[2], m[1] + m[3]])));
        }
        #[cfg(test)]
        if let Ok(mut h) = monster_tests::STARTS.lock() {
            h.push((event.to_owned(), row.sound.clone(), row.channel.clone(), row.priority, matrix.is_some()));
        }
        #[cfg(test)]
        if let Ok(mut o) = monster_tests::OUTCOMES.lock() {
            o.push((self.time, c.requested.clone(), id));
        }
        let line = format!(
            "906 sound start frame {} t {:.3}s {event} {} -> {} (variant {}/{}) file {path} sounds.txt line {} *Index {} channel {} vol {} pitch {} gain {:.4} loop {} fade {}/{}{where_} voice {}",
            self.ticks,
            self.time,
            c.chain.join(" -> "),
            row.sound,
            c.variant,
            c.count,
            row.line,
            row.index,
            row.channel,
            c.volume,
            c.pitch_percent,
            gain,
            row.looped as u8,
            row.fade_in,
            row.fade_out,
            id.map_or("REJECTED (voice cap)".into(), |v| v.to_string())
        );
        if id.is_some() {
            let after = self.admitted(&c.requested);
            if event_log() {
                println!("{line}{after}"); // Start line, gated
            }
        } else {
            self.refused(&c.requested, line);
        }
        id
    }

    fn skill_row(&mut self, skill: u32) -> Option<SkillSounds> {
        if let Some(r) = self.skill_rows.get(&skill) {
            return r.clone();
        }
        let r = match t::skill_sounds(&self.skills, &self.missiles, skill) {
            Ok(s) => {
                println!(
                    "906 sound skill {} {} (skills.txt line {}): stsound {:?} delay {} class {:?}; missile {:?} (missiles.txt line {:?}) TravelSound {:?} HitSound {:?} OnDiedSound {:?} ProgSound {:?}; dosound {:?}; other sound columns {:?} (not wired)",
                    s.skill, s.skill_name, s.skills_line, s.start, s.start_delay, s.start_class, s.missile, s.missiles_line, s.travel, s.hit, s.on_died, s.prog, s.do_sound, s.unwired
                );
                Some(s)
            }
            Err(e) => {
                println!("906 sound skill {skill}: {e} (silent)");
                None
            }
        };
        self.skill_rows.insert(skill, r.clone());
        r
    }

    /// Resolve the emitter's sounds.txt priority, falloff minimum, maximum volume and channel.
    /// Reject beyond 3.5 times the minimum distance. A missing row or falloff class, or zero
    /// `Volume Max`, returns `None` and logs once.
    fn emitter_row(&mut self, audio_id: &str, f: &t::Falloffs) -> Option<PoolRow> {
        if let Some(r) = self.emitter_reject.get(audio_id) {
            return r.clone();
        }
        let r = match self.bank.resolve(audio_id) {
            Ok(r) => {
                let row = &self.bank.rows[r.base];
                match f.min_for(row.falloff) {
                    Some(_) if row.volume_max <= 0 => {
                        println!("906 sound emitters {audio_id}: Volume Max 0 (SOURCE: no start; emitter silent)");
                        None
                    }
                    Some(m) => Some(PoolRow { priority: row.priority, min: m, volume: row.volume_max as f32, channel: row.channel.clone() }),
                    None => {
                        println!("906 sound emitters {audio_id}: Falloff class {} not in soundsettings.json (emitter silent)", row.falloff);
                        None
                    }
                }
            }
            Err(e) => {
                println!("906 sound emitters {audio_id}: {e} (emitter silent)");
                None
            }
        };
        self.emitter_reject.insert(audio_id.to_owned(), r.clone());
        r
    }

    /// Multiply the soundchannels.json volume and slider gain along the entire parent chain.
    /// An unknown channel contributes zero and is logged at start.
    fn pool_chain(&self, channel: &str) -> f32 {
        let Ok((g, chain)) = self.bank.channel_gain(channel) else { return 0.0 };
        let mul = cost::lock(&self.mixer).map(|m| chain.iter().map(|id| m.channel_multiplier(id)).product::<f32>()).unwrap_or(1.0);
        g as f32 * mul
    }

    /// Update the resident pieces' `AudioEmitterComponent` voices once per sound tick.
    /// Release finished voices, update active positions and stop or unschedule emitters beyond
    /// 3.5 times the falloff minimum. Draw the next deadline uniformly between the ordered
    /// delay bounds. Two zero bounds request a loop. Delay units are assumed to be seconds.
    ///
    /// Emitters have 12 dedicated slots. Use the first free slot or rank playing voices with
    /// [`pool_pick`], assuming each slot follows its emitter's current position. The viewer
    /// chooses the random seed, tries due emitters in key order and retries refusals after one
    /// second. Retail retry and membership rules remain uncertain, as do `forceNoRandom` and
    /// the emitter fade settings. Use standard group selection and the row's fades for now.
    fn emitters_tick(&mut self) {
        let latest = EMITTERS.lock().ok().and_then(|g| g.as_ref().map(|(n, l)| (*n, l.clone())));
        if let Some((generation, list)) = latest.filter(|(n, _)| *n != self.emitters_gen) {
            self.emitters_gen = generation;
            let mut next = HashMap::with_capacity(list.len());
            let mut kept = 0usize;
            for e in list.iter() {
                let st = match self.emitters.remove(&e.key) {
                    Some(s) if s.e.audio_id == e.audio_id && s.e.position == e.position => {
                        kept += 1;
                        s
                    }
                    Some(s) => {
                        if let Some(v) = s.voice {
                            if let Ok(mut m) = cost::lock(&self.mixer) {
                                m.stop(v);
                            }
                        }
                        Emitter { e: e.clone(), deadline: None, voice: None, dist: f32::INFINITY, slot: None, reject_px: None }
                    }
                    None => Emitter { e: e.clone(), deadline: None, voice: None, dist: f32::INFINITY, slot: None, reject_px: None },
                };
                next.insert(e.key.clone(), st);
            }
            let gone: Vec<u64> = self.emitters.drain().filter_map(|(_, s)| s.voice).collect();
            if let Ok(mut m) = cost::lock(&self.mixer) {
                for v in &gone {
                    m.stop(*v);
                }
            }
            self.emitters = next;
            println!(
                "906 sound emitters t {:.3}s: {} map emitters ({kept} kept with their voice and deadline, {} voices of removed emitters stopped; generation {generation})",
                self.time,
                self.emitters.len(),
                gone.len()
            );
            self.say_once(
                "emitters rules",
                "906 sound emitters: HD map AudioEmitterComponents use randomDelay and a separate 12-voice pool. Zero bounds enable looping. Starts beyond 3.5 x the row's falloff minimum are refused. A full pool ranks starts by loudness and priority. Emitter eligibility and fading remain unresolved; D2R_AUDIO_EMITTERS=0 off".into(),
            );
        }
        let emitters = std::mem::take(&mut self.emitters);
        self.emitters = self.advance_emitters(emitters, self.time, self.listener, "emitter");
    }

    fn advance_emitters(
        &mut self,
        mut ems: HashMap<String, Emitter>,
        now: f64,
        listener: [f32; 3],
        label: &str,
    ) -> HashMap<String, Emitter> {
        if ems.is_empty() {
            return ems;
        }
        let Some(f) = self.falloffs.clone() else {
            self.say_once("emitters falloffs", "906 sound emitters: no soundsettings.json falloff classes, map emitters silent".into());
            return ems;
        };
        let live: Vec<bool> = {
            let m = cost::lock(&self.mixer);
            ems.values().map(|s| s.voice.is_some_and(|v| m.as_ref().is_ok_and(|m| m.playing(v)))).collect()
        };
        let mut due: Vec<(f32, String)> = Vec::new();
        let mut unscheduled = Vec::new();
        for ((key, s), live) in ems.iter_mut().zip(live) {
            if s.voice.is_some() && !live {
                s.voice = None; // the voice ended (or the pool released it): released before the next scheduling
            }
            if s.voice.is_none() {
                s.slot = None;
            }
            let reject = match s.reject_px {
                Some(r) => r,
                None => *s.reject_px.insert(self.emitter_row(&s.e.audio_id, &f).map(|r| d2r_audio::spatial::reject_distance(r.min))),
            };
            let Some(reject_px) = reject else { continue };
            if s.voice.is_none() && self.scope != VoiceScope::Cinematic && emitter_far(s.e.position, listener, reject_px) {
                s.dist = f32::INFINITY;
                s.deadline = None;
                continue;
            }
            let relative = if self.scope == VoiceScope::Cinematic {
                cinematic::emitter_relative(s.e.position, listener)
            } else {
                t::relative_plane_hd(s.e.position, listener).ok()
            };
            s.dist = relative.map_or(f32::INFINITY, |[x, y, z]| (x * x + y * y + z * z).sqrt());
            let rejected = s.dist > reject_px;
            if let Some(v) = s.voice {
                if rejected {
                    if let Ok(mut m) = cost::lock(&self.mixer) {
                        m.stop(v);
                    }
                    s.voice = None;
                    s.slot = None;
                    s.deadline = None;
                }
                continue;
            }
            if rejected {
                s.deadline = None;
                continue;
            }
            match s.deadline {
                None => unscheduled.push((key, s)),
                Some(d) if d > now => {}
                Some(_) => due.push((s.dist, key.clone())),
            }
        }
        // Assign the shared delay draws in the same stable key order as starts.
        // Include zero-delay loops and defer newly scheduled starts until the next tick.
        unscheduled.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for (_, s) in unscheduled {
            let [low, high] = s.e.delay;
            self.emitter_rng ^= self.emitter_rng << 13;
            self.emitter_rng ^= self.emitter_rng >> 17;
            self.emitter_rng ^= self.emitter_rng << 5;
            let u = (self.emitter_rng & 0x7f_ffff) as f32 * 1.192_092_9e-7;
            s.deadline = Some(now + (u * (high - low) + low) as f64);
        }
        // Each due emitter requests a slot from the dedicated pool.
        due.sort_by(|a, b| a.1.cmp(&b.1));
        let mut chains: HashMap<String, f32> = HashMap::new();
        let mut spec = |a: &mut Self, s: &Emitter| -> Option<PoolRow> {
            let r = a.emitter_row(&s.e.audio_id, &f)?;
            let chain = *chains.entry(r.channel.clone()).or_insert_with(|| a.pool_chain(&r.channel));
            Some(PoolRow { volume: r.volume * chain, ..r })
        };
        let mut slots: [Option<String>; EMITTER_SLOTS] = Default::default();
        for (k, s) in ems.iter() {
            if let (Some(i), Some(_)) = (s.slot, s.voice) {
                slots[i] = Some(k.clone());
            }
        }
        let mut active = slots.iter().flatten().count();
        for (dist, key) in due {
            let Some(new) = ems.get(&key).and_then(|s| spec(self, s)) else { continue };
            let held: Vec<Option<(PoolRow, f32)>> = slots.iter().map(|k| k.as_ref().and_then(|k| ems.get(k)).and_then(|s| spec(self, s).map(|r| (r, s.dist)))).collect();
            let Some(slot) = pool_pick(&held, &new, dist, f.rolloff) else {
                self.emitter_full += 1;
                if let Some(s) = ems.get_mut(&key) {
                    s.deadline = Some(now + EMITTER_RETRY_S);
                }
                continue;
            };
            if let Some(old) = slots[slot].take() {
                if let Some(s) = ems.get_mut(&old) {
                    if let (Some(v), Ok(mut m)) = (s.voice.take(), cost::lock(&self.mixer)) {
                        m.stop(v);
                    }
                    s.slot = None;
                    s.deadline = None;
                }
                active -= 1;
                self.emitter_swaps += 1;
            }
            let Some(s) = ems.get_mut(&key) else { continue };
            s.deadline = None;
            let [low, high] = s.e.delay;
            let runtime_loop = low * low + high * high <= 1.175_494_4e-35;
            let what = format!("{label} {} {}", s.e.key, s.e.audio_id);
            let (name, at, no_random) = (s.e.audio_id.clone(), s.e.position, s.e.force_no_random);
            let emit = if self.scope == VoiceScope::Cinematic {
                cinematic::emitter_relative(at, listener).map(Emit::AudioPlane)
            } else {
                Some(Emit::At(at))
            };
            match self.play_full_mode(&what, &name, None, emit, 1.0, Some(runtime_loop), no_random) {
                Some(v) => {
                    if let Some(s) = ems.get_mut(&key) {
                        s.voice = Some(v);
                        s.slot = Some(slot);
                    }
                    slots[slot] = Some(key.clone());
                    active += 1;
                }
                None => {
                    if let Some(s) = ems.get_mut(&key) {
                        s.deadline = Some(now + EMITTER_RETRY_S);
                    }
                }
            }
        }
        if active > self.emitter_peak {
            self.emitter_peak = active;
            println!("906 sound emitters t {now:.3}s: {active} emitter voices at once (new peak; pool: {EMITTER_SLOTS} slots; {} starts refused by the pool, {} slots taken over so far)", self.emitter_full, self.emitter_swaps);
        }
        ems
    }

    /// Update the fire loops in [`OBJECT_LOOP_ROWS`] on the first tick and each mode change.
    /// Try A, then B, matching the current mode or mode 8 (all modes). Keep a matching sound,
    /// stop an obsolete one and retry a refused start on the next mode change. Rows with
    /// `sounds.txt` `Compound < 0` (torches, braziers, houses, hell braziers) share one voice
    /// positioned at the closest active in-range object, matching 1.14d `SOUND_PlaySound` and
    /// `SOUND_UpdateAllChannels` (`SoundInst.cpp`) so nearby fire objects never stack coherently
    /// in phase. Torches loop in every mode. `object_mode` supplies the bonfire mode. Assume the
    /// object's lifetime matches its resident piece and stop its loop on removal.
    /// `D2R_AUDIO_OBJECT_LOOPS=0` disables loops.
    fn object_loops_tick(&mut self) {
        let off = env_off("D2R_AUDIO_OBJECT_LOOPS");
        let list = if off { None } else { OBJECT_LOOPS.lock().ok().and_then(|g| g.clone()) };
        let Some(list) = list else {
            if off {
                self.say_once("oloop off", "906 sound oloop object mode loops OFF (D2R_AUDIO_OBJECT_LOOPS=0)".into());
            }
            let mut gone: Vec<u64> = self.oloops.drain().filter_map(|(_, s)| s.voice).collect();
            gone.extend(self.oloop_compound.drain().map(|(_, v)| v));
            gone.sort_unstable();
            gone.dedup();
            if let Ok(mut m) = cost::lock(&self.mixer) {
                for v in gone {
                    m.stop(v);
                }
            }
            return;
        };
        self.say_once(
            "oloop rules",
            "906 sound oloop: object mode loops by the client's per-object sound table (classic sound rows: RogueBonfire 39 object_fire_loop_brazier in mode 1 and mode 2, none in mode 0; torches and the Act II braziers 285 / 286 / 287 object_fire_loop_torch in every mode; FireSmall/Medium/Large object_fire_loop_house; HellBrazier1/2 object_fire_loop_hellbrazier), compounded per Compound < 0 row at the closest in-range object, normal 3D voice pool; D2R_AUDIO_OBJECT_LOOPS=0 off".into(),
        );
        let resident = OBJECT_RESIDENT.lock().ok().map(|g| g.clone()).unwrap_or_default();
        let modes = OBJECT_MODES.lock().ok().map(|g| g.clone()).unwrap_or_default();
        let falloffs = self.falloffs.clone();
        let listener = self.listener;
        let area_unloaded = matches!(self.host_area, Some(None));
        let compound_on = self.compound;
        // Best (closest) active in-range object per compounded resolved base row:
        // (dist2, object key, sound name, world position, mode, class).
        let mut compound_best: HashMap<usize, (f32, &str, &'static str, [f32; 3], u32, &str)> = HashMap::new();
        let mut compound_members: HashMap<usize, Vec<(String, u32, &'static str)>> = HashMap::new();
        let shared_voices: HashSet<u64> = self.oloop_compound.values().copied().collect();
        for o in list.iter() {
            let Some(row) = OBJECT_LOOP_ROWS.iter().find(|r| r.id == o.id) else { continue };
            if area_unloaded || !resident.contains(&o.piece) {
                if let Some(st) = self.oloops.remove(&o.key) {
                    if let Some(v) = st.voice
                        && !shared_voices.contains(&v)
                        && let Ok(mut m) = cost::lock(&self.mixer)
                    {
                        m.stop(v);
                        println!("906 sound oloop t {:.3}s {} {} left the resident pieces: voice {v} stopped", self.time, o.key, o.class);
                    }
                }
                continue;
            }
            let mode = if row.every_mode() {
                Some(modes.get(&o.class).copied().unwrap_or(0))
            } else {
                modes.get(&o.class).copied()
            };
            let Some(mode) = mode else {
                self.say_once(&format!("oloop mode {}", o.class), format!("906 sound oloop {} {}: no object mode reported (campfire hook missing), its mode loops wait (UNRESOLVED)", o.key, o.class));
                continue;
            };
            let pick = row.loop_for(mode);
            let resolved = pick.and_then(|name| self.bank.resolve(name).ok().map(|r| (name, r.base)));
            let rel = t::relative_plane_hd(o.position, listener).ok();
            let dist2 = rel.map_or(f32::INFINITY, |[x, y, _]| x * x + y * y);
            let in_range = match (resolved, falloffs.as_ref()) {
                (Some((_, base)), Some(f)) if self.spatial => {
                    let sr = &self.bank.rows[base];
                    sr.is_2d || rel.zip(f.min_for(sr.falloff)).is_some_and(|(r, min)| d2r_audio::spatial::within_distance(r, min))
                }
                _ => true,
            };
            let effective = if in_range { resolved } else { None };
            if let Some((name, base)) = effective
                && compound_on
                && self.bank.rows[base].compound < 0
            {
                let replace = match compound_best.get(&base) {
                    None => true,
                    Some(&(best_d2, best_key, ..)) => {
                        dist2 < best_d2 || (dist2 == best_d2 && o.key.as_str() < best_key)
                    }
                };
                if replace {
                    compound_best.insert(base, (dist2, o.key.as_str(), name, o.position, mode, o.class.as_str()));
                }
                compound_members.entry(base).or_default().push((o.key.clone(), mode, name));
                continue;
            }
            let effective_name = effective.map(|(n, _)| n);
            let st = self.oloops.entry(o.key.clone()).or_default();
            let first = st.mode.is_none();
            let (voice, sound) = (st.voice, st.sound);
            let own_voice = voice.filter(|v| !shared_voices.contains(v));
            if voice.is_some() && own_voice.is_none() {
                st.voice = None;
                st.sound = None;
            }
            let live = own_voice.is_some_and(|v| cost::lock(&self.mixer).is_ok_and(|m| m.playing(v)));
            if st.mode == Some(mode) && effective_name == if live { sound } else { None } {
                continue;
            }
            st.mode = Some(mode);
            match effective_name {
                Some(name) if live && sound == Some(name) => {}
                Some(name) => {
                    if let (Some(v), Ok(mut m)) = (own_voice, cost::lock(&self.mixer)) {
                        m.stop(v);
                    }
                    let what = format!("oloop {} {} mode {mode}{}", o.key, o.class, if first { " (first update)" } else { "" });
                    let v = self.play_full(&what, name, None, Some(Emit::At(o.position)), 1.0, None);
                    if let Some(st) = self.oloops.get_mut(&o.key) {
                        st.voice = v;
                        st.sound = v.map(|_| name);
                    }
                }
                None => {
                    if let (Some(v), Ok(mut m)) = (own_voice, cost::lock(&self.mixer)) {
                        m.stop(v);
                        if !in_range {
                            if event_log() {
                                println!("906 sound oloop t {:.3}s {} {} beyond 3.5x falloff: voice {v} stopped (Fade Out)", self.time, o.key, o.class);
                            }
                        } else {
                            println!("906 sound oloop t {:.3}s {} {} mode {mode}: no loop in this mode, voice {v} stopped (Fade Out)", self.time, o.key, o.class);
                        }
                    }
                    if let Some(st) = self.oloops.get_mut(&o.key) {
                        st.voice = None;
                        st.sound = None;
                    }
                }
            }
        }
        // Stop any compounded object loop voice that has no active resident in-range object left.
        let stale_compound: Vec<usize> = self
            .oloop_compound
            .keys()
            .copied()
            .filter(|base| !compound_best.contains_key(base))
            .collect();
        for base in stale_compound {
            if let Some(v) = self.oloop_compound.remove(&base)
                && let Ok(mut m) = cost::lock(&self.mixer)
            {
                m.stop(v);
            }
        }
        // Start or smoothly reposition the single shared voice for each active compounded group.
        let mut active_groups: Vec<(usize, &str, &'static str, [f32; 3], u32, &str)> = compound_best
            .into_iter()
            .map(|(base, (_, key, name, pos, mode, class))| (base, key, name, pos, mode, class))
            .collect();
        active_groups.sort_unstable_by_key(|(base, ..)| *base);
        for (base, key, name, pos, mode, class) in active_groups {
            let existing = self
                .oloop_compound
                .get(&base)
                .copied()
                .filter(|&v| cost::lock(&self.mixer).is_ok_and(|m| m.playing(v)));
            let voice = match existing {
                Some(v) => {
                    if let Some(p) = self.placed.iter_mut().find(|p| p.voice == v) {
                        p.emit = Emit::At(pos);
                    }
                    if let Some(loader) = self.load.as_mut() {
                        for waiters in loader.waiting.values_mut() {
                            for w in waiters.iter_mut().filter(|w| w.id == v) {
                                w.emit = Some(Emit::At(pos));
                            }
                        }
                    }
                    Some(v)
                }
                None => {
                    let what = format!("oloop {key} {class} mode {mode}");
                    let v = self.play_full(&what, name, None, Some(Emit::At(pos)), 1.0, None);
                    if let Some(v) = v {
                        self.oloop_compound.insert(base, v);
                    } else {
                        self.oloop_compound.remove(&base);
                    }
                    v
                }
            };
            if let Some(members) = compound_members.get(&base) {
                for (member_key, member_mode, member_sound) in members {
                    let st = self.oloops.entry(member_key.clone()).or_default();
                    st.mode = Some(*member_mode);
                    st.voice = voice;
                    st.sound = voice.map(|_| *member_sound);
                }
            }
        }
    }

    /// A registry monster's cast sound from its skills.txt row, placed at the unit. `action` false: the
    /// cast start (`SkillStarted`) plays `stsound`; true: the action frame (`SkillAction`, raised by monster right
    /// before the srvdofunc) plays `dosound`. The same table columns and the same HYPOTHESIS timing as the player's
    /// cast (`stsound` when the cast is taken, `dosound` at the do-function's action frame); a set `stsoundclass` or
    /// `stsounddelay` stays silent and is logged UNRESOLVED as for the player; `dosound a` / `dosound b` / `tgtsound`
    /// are not wired (listed in the row line). The monsounds Skill1..4 sound of the cast's S mode is separate
    /// (sound_i, on the clip entry). `D2R_AUDIO_MONSTER_CAST=0`: off.
    fn monster_cast_sound(&mut self, id: u64, monstats: &str, skill: &str, skill_id: i32, world: [f32; 3], action: bool) {
        if env_off("D2R_AUDIO_MONSTER_CAST") {
            self.say_once("mcast off", "906 sound mcast monster cast sounds OFF (D2R_AUDIO_MONSTER_CAST=0)".into());
            return;
        }
        let Ok(sid) = u32::try_from(skill_id) else { return };
        let Some(s) = self.skill_row(sid) else { return };
        let (col, name) = if action {
            ("dosound", s.do_sound.clone())
        } else if !s.start_class.is_empty() || s.start_delay != 0 {
            self.say_once(
                &format!("mcast class {sid}"),
                format!("906 sound mcast {monstats} {skill} ({sid}): stsoundclass {:?} / stsounddelay {} UNRESOLVED (start sound silent, as for the player)", s.start_class, s.start_delay),
            );
            return;
        } else {
            ("stsound", s.start.clone())
        };
        let Some(name) = name else { return };
        let what = format!("unit {id} {monstats} {skill} ({sid}) {col}");
        self.say_once(
            &format!("mcast {monstats} {sid} {col}"),
            format!("906 sound mcast {what} {name} at the unit ({}; HYPOTHESIS timing as for the player's cast; later casts of this pair are not logged)", if action { "action frame" } else { "cast start" }),
        );
        let now = self.time;
        self.pending.push((now, Then::Place { what, name, emit: Some(Emit::Unit(id, world)), gain: 1.0, dedup: false }));
    }

    /// missiles.txt sound columns of `missile` (cached; one line per row).
    fn missile_row(&mut self, missile: &str) -> Option<t::MissileSounds> {
        if let Some(r) = self.missile_rows.get(missile) {
            return r.clone();
        }
        let r = match t::missile_sounds(&self.missiles, missile) {
            Ok(m) => {
                println!(
                    "906 sound missile {} (missiles.txt line {}): TravelSound {:?} HitSound {:?} OnDiedSound {:?} ProgSound {:?} (OnDied / Prog not played: UNRESOLVED) Range {:?}",
                    m.missile, m.missiles_line, m.travel, m.hit, m.on_died, m.prog, m.range_cell
                );
                Some(m)
            }
            Err(e) => {
                println!("906 sound missile {missile:?}: {e} (silent)");
                None
            }
        };
        self.missile_rows.insert(missile.to_owned(), r.clone());
        r
    }

    fn cast(&mut self, avatars: &Avatars, c: &PendingCast) {
        let Some(s) = self.skill_row(c.skill) else { return };
        if c.avatar == AvatarId::Sorceress && avatars.active() == c.avatar
            && crate::classes::shout_vocal(s.skill, &s.start_class, s.start_delay)
        {
            self.play(&format!("skill {} stsoundclass", s.skill), &s.start_class);
        } else if !s.start_class.is_empty() || s.start_delay != 0 {
            println!("906 sound skill {}: stsoundclass {:?} / stsounddelay {} UNRESOLVED (start sound silent)", s.skill, s.start_class, s.start_delay);
        } else if let Some(st) = &s.start {
            self.play(&format!("skill {} stsound", s.skill), &st.clone());
        }
        // Client start function 15 plays the row's prgsound once per cast
        // (the state is not set before the cast). `D2R_PRGSOUND=0` off.
        if let Some(p) = &s.client_start_sound
            && std::env::var("D2R_PRGSOUND").map_or(true, |v| v != "0")
        {
            self.play(&format!("skill {} prgsound (cltstfunc 15)", s.skill), &p.clone());
        }
        let entry = avatars.skills(c.avatar).iter().find(|e| e.id == c.skill);
        if c.avatar == AvatarId::Sorceress && avatars.active() == c.avatar
            && entry.is_some_and(|e| e.class == "pal" && e.mode.is_empty())
            && let Some(name) = d2r_render::classfx::paladin_aura_sound(c.skill)
        {
            // start_aura queues this cast only on entry into a different right-slot aura.
            self.play(&format!("Paladin aura {} states.txt onsound", c.skill), &name);
        }
        let clip = entry.and_then(|e| e.clip.as_ref().map(|(_, k)| k.clone()));
        let (name, mode) = entry.map_or((String::new(), String::new()), |e| (e.name.clone(), e.mode.clone()));
        let release = self.release_of(c, &name, clip.as_deref());
        if c.avatar == AvatarId::Diablo {
            self.mode_skill_sound(None, DIABLO_MONSTATS, &mode, &format!("skill {} Diablo", c.skill), None);
        }
        if let Some(d) = s.do_sound.clone() {
            match &release {
                Ok(rel) => {
                    if event_log() {
                        println!("906 sound skill {} dosound {d} at the release {rel:.3}s (clip {:?}; HYPOTHESIS: action frame)", s.skill, clip.as_deref().unwrap_or("")); // Cast line, gated
                    }
                    self.pending.push((self.time + rel, Then::Start { what: format!("skill {} dosound", s.skill), name: d, stop_after: None, travel: None }));
                }
                Err(e) => println!("906 sound skill {} dosound {d} silent: release UNRESOLVED ({e})", s.skill),
            }
        }
        self.casts_now.push(CastNote { skill: c.skill, target: c.target, release: release.ok(), sounds: s });
    }

    fn smite_start(&mut self, cue: d2r_render::classfx::paladin_might::SmiteStartSound) {
        if self.world_paused || d2r_audio::music::paused() { return; }
        let (due, name) = cue.into_scheduled(self.time);
        self.pending.push((due, Then::Start {
            what: "skill 97 stsound".into(), name, stop_after: None, travel: None,
        }));
    }

    /// The scheduled stop of a unit's TravelSound voice (s after its start): the life traced at the unit's start.
    /// A live leg's moving lifetime is recalculated every frame, so
    /// its end moves (a unit walks in: earlier; the target walks away: later, at most the row's Range). For such a
    /// unit the scheduled stop is the row's Range (SOURCE column: the longest moving life) and the lifecycle End
    /// event that cast raises at the live end stops the voice (`missile_ends`); no per-frame polling.
    /// `D2R_AUDIO_LIVE_END=0`: the start life, as before.
    fn travel_stop(&mut self, l: &d2r_render::map_particles::castapi::LifeEvent, row: Option<&t::MissileSounds>) -> f64 {
        let life = l.life_s.max(0.0) as f64;
        if !l.live_end || std::env::var("D2R_AUDIO_LIVE_END").is_ok_and(|v| v == "0") {
            return life;
        }
        match row.and_then(|r| r.range_frames) {
            Some(f) => {
                let range = f as f64 / 25.0;
                self.say_once(&format!("live {}", l.missile), format!("906 sound {} live leg: TravelSound until the lifecycle End at its live end (scheduled stop at Range {f} frames = {range:.3}s instead of the start life {life:.3}s; D2R_AUDIO_LIVE_END=0 off)", l.missile));
                range.max(life)
            }
            None => life,
        }
    }

    /// Release of a cast (s after the cast start).
    /// - Sorceress: the cast clip's `AnimationReleasePoint` in her timelines (any weapon class: weaponcast puts the
    ///   class clip, `1hs_cast`, `stf_cast`, .., in the skill entry; each has its own marker, SOURCE).
    /// - Diablo: his HD clips carry no `AnimationReleasePoint` (SOURCE), so the Sorceress rule found
    ///   nothing. The release his effect uses: the cast's `release_delay_s` (DiabFire), else the one his castapi
    ///   plan recorded (diabskills), else the same AnimData rule read from the tables (classic frame-counter tick
    ///   of the mode's event frame; HD clip phase UNRESOLVED, as diabskills says).
    fn release_of(&mut self, c: &PendingCast, name: &str, clip: Option<&str>) -> Result<f64, String> {
        use d2r_render::map_particles::castapi::diabskills as diab;
        if c.avatar == AvatarId::Diablo {
            if c.release_delay_s > 0.0 {
                return Ok(c.release_delay_s as f64);
            }
            if let Some((r, _)) = diab::diablo_release(c.avatar, c.skill) {
                return Ok(r.time.max(0.0) as f64);
            }
            let read = &self.read;
            let f = |p: &str| read(p);
            return diab::diablo_release_from_tables(&f, name).map(|(r, _, _)| r.time.max(0.0) as f64);
        }
        match (&self.timelines, clip) {
            (Some(tl), Some(k)) => cast::clip_release(tl, k).map(|r| r.time.max(0.0) as f64),
            _ => Err("cast clip or timelines UNRESOLVED".into()),
        }
    }

    /// Play monsounds `Skill1`..`Skill4` on entry to S1..S4 (modes 8..11). First-frame timing
    /// is an assumption. SC and sequences have no skill cue here. Place the sound at the
    /// registry unit, or centre it for the active avatar when `id` is absent.
    fn mode_skill_sound(&mut self, id: Option<u64>, monstats: &str, mode: &str, who: &str, world: Option<[f32; 3]>) {
        if !mode_skill_switch() {
            self.say_once("mode skill off", "906 sound monster skill-mode sounds OFF (D2R_AUDIO_MODE_SKILL=0)".into());
            return;
        }
        let Some(n) = mode.strip_prefix('S').and_then(|d| d.parse::<usize>().ok()).filter(|n| (1..=4).contains(n)) else {
            self.say_once(&format!("modeskill {monstats} {mode}"), format!("906 sound {who}: mode {mode:?} has no monster skill sound (the dispatch covers S1..S4 only)"));
            return;
        };
        let Some(r) = self.unit_row(id, monstats) else { return };
        match r.skill[n - 1].clone() {
            Some(name) => {
                let what = format!("{who} mode S{n} monsounds {} Skill{n} (mode entry)", r.monsound);
                match (id, world) {
                    (Some(i), Some(w)) => {
                        self.play_with(&what, &name, None, Some(Emit::Unit(i, w)), 1.0);
                    }
                    _ => {
                        self.play(&what, &name);
                    }
                }
            }
            None => self.say_once(&format!("modeskill {monstats} S{n}"), format!("906 sound {who}: mode S{n}, monsounds {} Skill{n} empty (silent, as the table says)", r.monsound)),
        }
    }

    /// After the casts of this tick were started (scene, after cast): TravelSound of every missile
    /// unit, the parent row's HitSound for every unit a hit creates, HitSound of every wall contact;
    /// the skill's own missile row at the release when no unit carries it (DiabFire's flame circle,
    /// Blizzard's storm centre, casts without a plan). The same sound in the same 25 Hz frame starts
    /// once (ring missiles; a wall contact and the impact it creates).
    fn cast_units(&mut self) {
        use d2r_render::map_particles::castapi as api;
        self.summons();
        for (skill, id, world, sound) in d2r_render::classfx::take_monster_curse_sounds() {
            self.play_with(&format!("skill {skill} states.txt onsound unit {id}"),
                sound, None, Some(Emit::Unit(id, world)), 1.0);
        }
        let lives = api::take_life_events();
        let hits = api::take_hit_events();
        let casts = std::mem::take(&mut self.casts_now);
        if std::env::var("D2R_AUDIO_MISSILES").is_ok_and(|v| v == "0") {
            if !casts.is_empty() {
                self.say_once("missiles off", "906 sound missile travel / hit sounds OFF (D2R_AUDIO_MISSILES=0)".into());
            }
            return;
        }
        let now = self.time;
        let mut voices: std::collections::HashSet<(String, i64)> = Default::default();
        let mut shared: HashMap<(String, i64), u64> = HashMap::new();
        let mut done = std::collections::HashSet::new();
        for note in &casts {
            if !done.insert(note.skill) {
                continue; // a second cast of the same skill this tick: its units are in the first's list
            }
            let mine: Vec<&api::LifeEvent> = lives.iter().filter(|l| l.skill == note.skill).collect();
            let root = note.sounds.missile.clone();
            self.center_prog_sound(note);
            let parents = root.as_deref().map(|m| t::missile_chain(&self.missiles, m).1).unwrap_or_default();
            let mut per: std::collections::BTreeMap<String, (usize, usize, Option<String>)> = Default::default();
            for l in &mine {
                let row = if l.missile.is_empty() { None } else { self.missile_row(&l.missile) };
                let travel = row.as_ref().and_then(|r| r.travel.clone());
                let at = now + l.after_cast_s.max(0.0) as f64;
                let e = per.entry(if l.missile.is_empty() { format!("program {}", l.program) } else { l.missile.clone() }).or_insert((0, 0, travel.clone()));
                e.0 += 1;
                if let Some(travel) = travel {
                    let key = (travel.clone(), (at * 25.0).round() as i64);
                    if voices.insert(key.clone()) {
                        e.1 += 1;
                        self.travel_seq += 1;
                        let id = self.travel_seq;
                        let what = format!("skill {} {} TravelSound", note.skill, l.missile);
                        self.travels.push(Travel { id, missile: l.missile.clone(), units: 1, voice: None, what: what.clone(), cancelled: false, table: None, anchor: l.world, serials: Vec::new() });
                        shared.insert(key, id);
                        let stop = self.travel_stop(l, row.as_ref());
                        self.pending.push((at, Then::Start { what, name: travel, stop_after: Some(stop), travel: Some(id) }));
                    } else if let Some(t) = shared.get(&key).and_then(|id| self.travels.iter_mut().find(|t| t.id == *id)) {
                        t.units += 1;
                    }
                }
                // A unit that a hit creates (ExplosionMissile / HitSubMissile / CltHitSubMissile of a row in
                // the chain): the hit happened at its start, so the creating row's HitSound plays there.
                // The units one hit creates start together (Fire Ball: 29 fireexplosion2), so the same sound in the
                // same 25 Hz frame reports once (HYPOTHESIS: the life events do not name the hit that created them).
                // Pair the `Created` report with the contact so one Fire Ball wall hit starts
                // only one impact voice. `D2R_AUDIO_IMPACT_COMPOUND=0` restores the old behavior.
                for parent in parents.get(&l.missile).cloned().unwrap_or_default() {
                    let Some(hit) = self.missile_row(&parent).and_then(|r| r.hit) else { continue };
                    if voices.insert((hit.clone(), (at * 25.0).round() as i64)) {
                        let what = format!("skill {} {parent} HitSound (creates {})", note.skill, l.missile);
                        if self.impact {
                            self.pending.push((at, Then::Impact { what, name: hit, emit: Some(Emit::At(l.world)), missile: parent.clone(), side: Side::Created }));
                        } else {
                            self.pending.push((at, Then::Start { what, name: hit, stop_after: None, travel: None }));
                        }
                    }
                }
            }
            if !mine.is_empty() {
                let parts: Vec<String> = per.iter().map(|(m, (units, v, tr))| format!("{m} x{units} -> {v} voice(s) of {tr:?}")).collect();
                if event_log() {
                    println!("906 sound skill {} missile units: {} (TravelSound from start to end; same sound in the same 25 Hz frame shares a voice, HYPOTHESIS)", note.skill, parts.join("; ")); // Cast line, gated
                }
            }
            // Table route: the skill's own missile row when no unit carries it, at the release, for its Range.
            let Some(m) = root else { continue };
            if d2r_render::classfx::class_ring_travel_from_release(note.skill, &m) {
                continue;
            }
            if mine.iter().any(|l| l.missile == m) {
                continue;
            }
            let Some(ms) = self.missile_row(&m) else { continue };
            let Some(travel) = ms.travel.clone() else { continue };
            if note.sounds.srv_do_func == 29 {
                self.say_once(&format!("needs target {}", note.skill), format!("906 sound skill {} {m} TravelSound {travel} silent: srvdofunc 29 creates {m} only on a target; no monsters", note.skill));
                continue;
            }
            let Some(rel) = note.release else {
                println!("906 sound skill {} {m} TravelSound {travel} silent: release UNRESOLVED", note.skill);
                continue;
            };
            let Some(frames) = ms.range_frames else {
                println!("906 sound skill {} {m} TravelSound {travel} silent: Range {:?} not a number", note.skill, ms.range_cell);
                continue;
            };
            let life = frames as f64 / 25.0;
            let at = now + rel;
            if voices.insert((travel.clone(), (at * 25.0).round() as i64)) {
                if event_log() {
                    println!("906 sound skill {} {m} TravelSound {travel}: table route (no drawn unit carries the skill's missile row): release {rel:.3}s, stop at Range {frames} frames = {life:.3}s (HYPOTHESIS: one voice per cast; a ticker unit of the row starting within {TABLE_ADOPT_S} s takes it over)", note.skill); // Cast line, gated
                }
                self.travel_seq += 1;
                let id = self.travel_seq;
                let what = format!("skill {} {m} TravelSound", note.skill);
                self.travels.push(Travel { id, missile: m.clone(), units: 1, voice: None, what: what.clone(), cancelled: false, table: Some((note.skill, at)), anchor: self.listener, serials: Vec::new() });
                self.pending.push((at, Then::Start { what, name: travel, stop_after: Some(life), travel: Some(id) }));
            }
        }
        // Units a skill's ticker starts in a later frame (Chain Lightning legs, Thunder Storm strikes, Blaze and
        // Inferno pieces): cast pushes their life events in the frame it starts them, counted from now.
        let mut ticker: std::collections::BTreeMap<(u32, String), (usize, usize, Option<String>)> = Default::default();
        for l in lives.iter().filter(|l| !done.contains(&l.skill)) {
            let row = if l.missile.is_empty() { None } else { self.missile_row(&l.missile) };
            let travel = row.as_ref().and_then(|r| r.travel.clone());
            let at = now + l.after_cast_s.max(0.0) as f64;
            let e = ticker.entry((l.skill, if l.missile.is_empty() { format!("program {}", l.program) } else { l.missile.clone() })).or_insert((0, 0, travel.clone()));
            e.0 += 1;
            let Some(travel) = travel else { continue };
            let key = (travel.clone(), (at * 25.0).round() as i64);
            // The table-route voice of this skill and row (started or pending) is this unit's voice.
            if let Some(t) = self.travels.iter_mut().find(|t| t.missile == l.missile && t.table.is_some_and(|(sk, t0)| sk == l.skill && (t0 - at).abs() <= TABLE_ADOPT_S)) {
                t.table = None;
                t.what = format!("{} (ticker unit took over the table route)", t.what);
                if event_log() {
                    println!("906 sound skill {} ticker unit {}: takes over the table-route voice of {travel} (one voice, not two)", l.skill, l.missile); // Cast line, gated
                }
                voices.insert(key.clone());
                shared.insert(key, t.id);
                continue;
            }
            if voices.insert(key.clone()) {
                e.1 += 1;
                self.travel_seq += 1;
                let id = self.travel_seq;
                let what = format!("skill {} {} TravelSound (ticker unit)", l.skill, l.missile);
                self.travels.push(Travel { id, missile: l.missile.clone(), units: 1, voice: None, what: what.clone(), cancelled: false, table: None, anchor: l.world, serials: Vec::new() });
                shared.insert(key, id);
                let stop = self.travel_stop(l, row.as_ref());
                self.pending.push((at, Then::Start { what, name: travel, stop_after: Some(stop), travel: Some(id) }));
            } else if let Some(t) = shared.get(&key).and_then(|id| self.travels.iter_mut().find(|t| t.id == *id)) {
                t.units += 1;
            }
        }
        for ((skill, m), (units, v, tr)) in &ticker {
            self.say_once(
                &format!("ticker {skill} {m}"),
                format!("906 sound skill {skill} ticker units {m}: {units} unit(s) this frame -> {v} voice(s) of {tr:?} (TravelSound from the unit's start to its end, as the cast's units; printed once per row)"),
            );
        }
        for h in hits {
            match h.hit_sound {
                Some(name) => {
                    let at = now + h.after_cast_s.max(0.0) as f64;
                    // impact: every contact report goes to the receiver join (D2R_AUDIO_IMPACT_COMPOUND=0: the old
                    // name + 25 Hz frame set).
                    if self.impact || voices.insert((name.clone(), (at * 25.0).round() as i64)) {
                        let how = if h.wall { "wall contact (collide wall dispatch, HYPOTHESIS)" } else { "unit contact (castapi contact event)" };
                        if event_log() {
                            println!("906 sound {} {} HitSound {name} at the {how} {:.3}s after the cast at {:?}", h.skill, h.missile, h.after_cast_s, h.world); // Cast line, gated
                        }
                        let emit = Some(Emit::At(h.world));
                        let side = if h.wall { Side::Wall } else { Side::Contact };
                        self.pending.push((at, Then::Impact { what: format!("{} {} HitSound ({})", h.skill, h.missile, if h.wall { "wall" } else { "unit" }), name, emit, missile: h.missile.clone(), side }));
                    }
                }
                None => self.say_once(&format!("nohit {}", h.missile), format!("906 sound {} {} {} contact: no HitSound in its row", h.skill, h.missile, if h.wall { "wall" } else { "unit" })),
            }
        }
    }

    /// Play `meteorcenter`'s `ProgSound` once at the target after `CltParam1 - 2` frames
    /// (`pCltDoFunc` 9 in missiles.txt). For Meteor, `sorceress_meteor_impact` plays 57 frames
    /// after release, three frames before the impact at Range 60.
    fn center_prog_sound(&mut self, note: &CastNote) {
        let Some(root) = note.sounds.missile.clone() else { return };
        let Some(row) = self.missile_row(&root) else { return };
        if row.clt_do_func != 9 {
            return;
        }
        let Some(prog) = row.prog.clone() else { return };
        if std::env::var("D2R_AUDIO_PROGSOUND").is_ok_and(|v| v == "0") {
            self.say_once("prog off", "906 sound missile ProgSound OFF (D2R_AUDIO_PROGSOUND=0)".into());
            return;
        }
        let (Some(p1), Some(rel)) = (row.clt_param1, note.release) else {
            println!("906 sound skill {} {root} ProgSound {prog} silent: CltParam1 {:?} / release {:?} UNRESOLVED", note.skill, row.clt_param1, note.release);
            return;
        };
        let frames = (p1 - 2).max(0);
        let at = self.time + rel + frames as f64 / 25.0;
        println!(
            "906 sound skill {} {root} ProgSound {prog}: elapsed frame CltParam1 {p1} - 2 = {frames} ({:.3}s) after its start at the release {rel:.3}s, at the target {:?} (pCltDoFunc 9; start = release, HYPOTHESIS as meteor)",
            note.skill,
            frames as f64 / 25.0,
            note.target
        );
        self.pending.push((at, Then::Place { what: format!("skill {} {root} ProgSound", note.skill), name: prog, emit: Some(Emit::At(note.target)), gain: 1.0, dedup: true }));
    }

    fn area_for(&mut self, at: [f32; 3]) -> Option<i64> {
        #[cfg(test)]
        if self.test_level.is_some() {
            return self.test_level;
        }
        if let Some(level) = self.host_area {
            return level; // bug 3: the connected client's server level
        }
        let (tx, tz) = ((at[0] / 10.0).floor() as i64, (at[2] / 10.0).floor() as i64);
        let levels = crate::generated::plan_levels();
        if levels.is_empty() {
            // Single-level seed run (`--seed N --level <id|name>`, no joined rects): that level.
            if let Some(l) = arg_value("--level").or_else(crate::rof::level_arg).filter(|l| !l.contains('+')) { // Level of --start-map
                let id = d2r_map::generation::seed_world::level_ref(&l).map(i64::from);
                if id.is_none() && !self.no_level_said {
                    println!("906 sound --level {l:?} has no levels.txt row (ambience silent)");
                    self.no_level_said = true;
                }
                return id;
            }
        }
        let hit = levels.iter().find(|(_, [ox, oz, sx, sz])| tx >= *ox && tx < ox + sx && tz >= *oz && tz < oz + sz);
        match hit {
            Some((name, _)) => match t::level_id_by_name(&self.levels, name) {
                Some(id) => Some(id),
                None => {
                    if !self.no_level_said {
                        println!("906 sound plan level {name:?} has no levels.txt row (ambience silent)");
                        self.no_level_said = true;
                    }
                    None
                }
            },
            None => {
                if !self.no_level_said {
                    println!("906 sound player tile [{tx},{tz}] in no joined plan level ({} levels): ambience silent (UNRESOLVED)", levels.len());
                    self.no_level_said = true;
                }
                None
            }
        }
    }

    fn stop_ambient_events(&mut self) {
        if !self.ambient_events.is_empty() {
            if let Ok(mut m) = cost::lock(&self.mixer) {
                for id in self.ambient_events.drain(..) {
                    m.stop(id);
                }
            } else {
                self.ambient_events.clear();
            }
        }
        self.sched = AmbientSchedule::default();
    }

    fn ambience(&mut self, at: [f32; 3]) {
        let level = self.host_area.flatten().or_else(|| self.area_for(at));
        // Preserve explicit map volumes. Elsewhere the hosted tick supplies
        // confirmed membership before both ambience and music are sampled.
        let env_override = level.and_then(|_| {
            env_override_at(at).or_else(|| {
                (self.host_area.is_some() && d2r_audio::music::terror_zone())
                    .then(|| "ESOUNDENVIRON_INHERIT_DESECRATED".to_owned())
            })
        });
        let phase = self.phase;
        if self.area.as_ref().map(|a| (a.level, a.override_handle.as_deref(), a.plan.phase))
            != level.map(|l| (l, env_override.as_deref(), phase))
        {
            self.stop_ambient_events();
            let old_bed = self.area.take().and_then(|a| a.bed);
            let plan = level.and_then(|l| {
                let res = t::area_ambience_override(&self.levels, &self.envs, l, env_override.as_deref(), phase)
                    .or_else(|e| {
                        if let Some(h) = &env_override {
                            println!("906 sound env override {h:?}: {e} (falling back to level SoundEnv)");
                            t::area_ambience(&self.levels, &self.envs, l, phase)
                        } else {
                            Err(e)
                        }
                    });
                match res {
                    Ok(p) => Some(p),
                    Err(e) => {
                        println!("906 sound level {l}: {e} (ambience silent)");
                        None
                    }
                }
            });
            if let Some(p) = &plan {
                let ov_note = env_override.as_deref().map_or(String::new(), |h| format!(" [AudioEnvironmentOverride {h}]"));
                println!(
                    "906 sound level {} {:?} (levels.txt line {}) SoundEnv {} {}{ov_note} (soundenviron.txt line {}, Indoors={}): {:?} ambience {:?}, event {:?} every {} ticks +- 1/3",
                    p.level, p.level_name, p.levels_line, p.env, p.env_handle, p.soundenviron_line, usize::from(p.indoors), p.phase, p.ambience, p.event, p.event_delay
                );
                // The environment's reverb descriptors, reported as not applied (audio/reverb.rs).
                println!("{}", reverb::describe(&self.envs, p.env));
            }
            let want = plan.as_ref().and_then(|p| p.ambience.clone());
            let bed = match old_bed {
                Some((name, id))
                    if Some(&name) == want.as_ref()
                        && cost::lock(&self.mixer).is_ok_and(|m| m.playing(id)) =>
                {
                    Some((name, id))
                }
                old => {
                    if let Some((name, id)) = old {
                        if let Ok(mut m) = cost::lock(&self.mixer) {
                            m.stop(id);
                        }
                        println!("906 sound stop frame {} ambience {name} voice {id} (Fade Out)", self.ticks);
                    }
                    want.and_then(|w| self.play("ambience", &w).map(|id| (w, id)))
                }
            };
            self.area = level.zip(plan).map(|(level, plan)| Area { level, override_handle: env_override, plan, bed });
        } else if let Some(want) = self.area.as_ref().and_then(|a| {
            let w = a.plan.ambience.as_ref()?;
            let alive = a.bed.as_ref().is_some_and(|(_, id)| cost::lock(&self.mixer).is_ok_and(|m| m.playing(*id)));
            (!alive).then(|| w.clone())
        }) {
            // recover an ambient bed if a transient voice cap or external stop interrupted it so wind never drops permanently.
            if let Some(id) = self.play("ambience", &want)
                && let Some(a) = self.area.as_mut()
            {
                a.bed = Some((want, id));
            }
        }
        let Some(a) = &self.area else { return };
        let (event, delay) = (a.plan.event.clone(), a.plan.event_delay);
        let counter = self.counter();
        // Keep the deadline after a refusal and retry on the next update. Draw a new delay
        // only after a voice starts, so full voice caps can cause a retry on every frame.
        if self.sched.due(counter, event.as_deref(), delay, &mut self.sel.lcg) {
            let name = event.unwrap_or_default();
            match self.sel.select(&self.bank, &name) {
                Ok(c) => {
                    // Apply the scheduler's audio-plane helper position
                    // (`Emit::AudioPlane`) so 3D ambient events (like Act II `desertinsectloop1_hd.flac`, `Is2D=0`,
                    // `Falloff=2`) attenuate and pan naturally instead of blasting centered at 100% volume.
                    let mut preview_lcg = self.sel.lcg;
                    let mut preview_sched = self.sched.clone();
                    let pos = preview_sched.accepted(counter, delay, &mut preview_lcg);
                    let emit = Some(Emit::AudioPlane([pos[0] as f32, pos[1] as f32, 0.0]));
                    if let Some(id) = self.play_choice("ambient event", c, None, emit, 1.0, None, true) {
                        let accepted_pos = self.sched.accepted(counter, delay, &mut self.sel.lcg);
                        if let Ok(m) = cost::lock(&self.mixer) {
                            self.ambient_events.retain(|&v| m.playing(v));
                        }
                        self.ambient_events.push(id);
                        let (last, next) = self.sched.deadline();
                        println!("906 sound ambient event counter {counter}: helper position {accepted_pos:?} (AudioPlane), voice {id}, next after {next} ticks from {last}");
                    }
                }
                Err(e) => {
                    println!("906 sound ambient event {name}: {e} (silent)");
                }
            }
        }
    }

    /// refused: a start refused by the voice cap (see [`Refused`]).
    fn refused(&mut self, name: &str, line: String) {
        let time = self.time;
        let r = &mut self.refused;
        r.total += 1;
        r.window += 1;
        let n = r.names.entry(name.to_owned()).or_insert(0);
        *n += 1;
        if *n == 1 {
            r.lines += 1;
            println!("{line} (further refusals of {name} are counted, not logged, until it starts)");
        }
        if time >= r.next_summary {
            let (active, held) = cost::lock(&self.mixer).map(|m| (m.active(), m.hold_sound)).unwrap_or_default();
            r.lines += 1;
            println!(
                "906 sound voice cap t {time:.3}s: {} starts refused in the last 10 s ({} since the start; {} sound names refused since their last start); {} voices released for higher-priority starts since the start; {active} voices in the mixer{}",
                r.window,
                r.total,
                r.names.len(),
                r.stolen,
                if held { ", sound voices HELD by the pause (held voices neither advance nor end)" } else { "" }
            );
            r.window = 0;
            r.next_summary = time + 10.0;
        }
    }

    /// Reserve a voice with the row's priority; a released lower-priority voice is logged.
    fn reserve(&mut self, spec: VoiceSpec, priority: i64) -> Option<u64> {
        let (id, stolen) = {
            let mut m = cost::lock(&self.mixer).ok()?;
            let id = m.reserve_scoped(spec, priority, self.scope);
            (id, m.last_stolen.take())
        };
        self.stolen(stolen, priority);
        id
    }

    /// Start a voice with the row's priority; a released lower-priority voice is logged.
    fn start(&mut self, src: Source, spec: VoiceSpec, matrix: Option<[f32; 4]>, steer: Option<Steer>, priority: i64) -> Option<u64> {
        let (id, stolen) = {
            let mut m = cost::lock(&self.mixer).ok()?;
            let loop_start = spec.loop_start;
            let id = m.reserve_scoped(spec, priority, self.scope);
            if let Some(v) = id {
                m.fill(v, src, loop_start, matrix);
                m.set_steer(v, steer); // steam_mixer: same lock, so the first block already uses it
            }
            (id, m.last_stolen.take())
        };
        self.stolen(stolen, priority);
        id
    }

    fn stolen(&mut self, stolen: Option<(u64, i64)>, priority: i64) {
        let Some((v, p)) = stolen else { return };
        self.refused.stolen += 1;
        if self.refused.stolen <= 3 {
            println!("906 sound voice cap full: voice {v} (Priority {p}) released for a start of Priority {priority} (events, 1.14d order: the lowest priority, then the farthest, then the oldest goes; ties are refused, HYPOTHESIS; later releases are counted in the 10 s voice cap line; D2R_AUDIO_STEAL=0 off)");
        }
    }

    /// Track gameplay voices for impact admission. Exclude menu, Bestiary and dedicated
    /// emitter voices. Whether the game counts all voices together is uncertain.
    fn record(&mut self, voice: u64, c: &t::Choice, row: &t::SoundRow) {
        if self.scope != VoiceScope::Gameplay || row.priority == EMITTER_PRIORITY {
            return;
        }
        let base = self.bank.resolve(&c.requested).map_or(c.row, |r| r.base);
        let start = self.counter().wrapping_add(self.bank.rows[base].delay.max(0) as u32);
        self.act.push(Act { voice, row: c.row, base, start, priority: row.priority, stopping: false });
    }

    /// impact: the recorded voices still playing, with their stopping state.
    fn active(&mut self) -> Vec<Act> {
        let Ok(m) = cost::lock(&self.mixer) else { return Vec::new() };
        self.act.retain(|a| m.playing(a.voice));
        self.act.iter().map(|a| Act { stopping: !m.joinable(a.voice), ..*a }).collect()
    }

    /// impact: step the pressure level once per counter tick passed (at most 125 steps: the level is
    /// clamped to 0..=125, so more steps change nothing).
    fn press_tick(&mut self) {
        if !self.impact {
            return;
        }
        let c = self.counter();
        let Some(last) = self.press_tick.replace(c) else { return };
        let steps = c.wrapping_sub(last).min(126);
        if steps == 0 {
            return;
        }
        let active = self.active();
        let before = self.press;
        for _ in 0..steps {
            self.press = press_step(self.press, &active, self.slots);
        }
        if (before == 0) != (self.press == 0) {
            println!(
                "906 sound frame {} t {:.3}s impact pressure {before} -> {} ({} of {} voices busy; once per counter step, ratio > 0.85 and average Priority >= 100 raise it by 12, else it falls by 1)",
                self.ticks, self.time, self.press, active.len(), self.slots
            );
        }
    }

    /// Count registry and missile reports of one contact once. Join a live voice in the same
    /// group if the HD row's `Compound` permits it. Otherwise choose a variant and check admission.
    fn impact(&mut self, now: f64, what: String, name: String, emit: Option<Emit>, missile: String, side: Side) {
        if !self.impact {
            if self.recent.iter().any(|(n, t)| *n == name && (now - *t).abs() < 1.0 / COUNTER_HZ) {
                if event_log() {
                    println!("906 sound skip frame {} t {now:.3}s {what} {name}: the same sound started within one 25 Hz frame (D2R_AUDIO_IMPACT_COMPOUND=0: the old de-duplication)", self.ticks); // Per-event line, gated like the perf ones
                }
            } else {
                self.play_with(&what, &name, None, emit, 1.0);
            }
            return;
        }
        if self.world_paused && !self.area_play {
            return;
        }
        while self.pair.front().is_some_and(|p| p.1 < now - 1.0) {
            self.pair.pop_front();
        }
        if self.pair_on {
            let unit_side = |s: Side| matches!(s, Side::Registry | Side::Contact);
            // (A) The registry and missile-side reports of one unit contact, one to one.
            if unit_side(side) {
                let (ticks, frames) = (self.ticks, self.pair_frames);
                // Within the seconds window, or within PAIR_TICKS sound ticks (slow frames).
                let near = |p: &(String, f64, Side, bool, bool, u64)| (now - p.1).abs() <= PAIR_S || (frames && ticks.abs_diff(p.5) <= PAIR_TICKS);
                if let Some(p) = self.pair.iter_mut().find(|p| !p.3 && p.2 != side && unit_side(p.2) && p.0 == missile && near(p)) {
                    p.3 = true;
                    let by = if (now - p.1).abs() <= PAIR_S { "" } else { " (pairframe: a slow frame, the reports are within 2 sound ticks; D2R_AUDIO_IMPACT_PAIR_FRAMES=0 off)" };
                    if event_log() {
                        println!("906 sound skip frame {} t {now:.3}s {what} {name}: the {:?} report of the contact already counted {:.3}s earlier (one request per client hit; impact HOST POLICY pairing, D2R_AUDIO_IMPACT_PAIR=0 off){by}", self.ticks, p.2, now - p.1); // Per-event line, gated like the perf ones
                    }
                    return;
                }
            }
            // (B) The unit a client hit creates and that hit's registry, contact or wall report, one to one (either
            // order). The report still stands for (A).
            let created = side == Side::Created;
            let hit = self.pair.iter_mut().find(|p| !p.4 && (p.2 == Side::Created) != created && p.0 == missile && (now - p.1).abs() <= PAIR_S).map(|p| {
                p.4 = true;
                (p.2, now - p.1)
            });
            self.pair.push_back((missile, now, side, false, hit.is_some(), self.ticks));
            if let Some((other, dt)) = hit {
                if event_log() {
                    println!("906 sound skip frame {} t {now:.3}s {what} {name}: the {other:?} report of the same client hit already counted {dt:.3}s earlier (one request per client hit; impact HOST POLICY pairing of a created unit, D2R_AUDIO_IMPACT_PAIR=0 off)", self.ticks); // Per-event line, gated like the perf ones
                }
                return;
            }
        }
        let Ok(r) = self.bank.resolve(&name) else {
            println!("906 sound {what} {name}: no sounds.txt row (silent)");
            return;
        };
        let compound = self.bank.rows[r.base].compound;
        let counter = self.counter();
        if compound != 0 {
            // Try the oldest matching gameplay voice first. A get-hit sound such as Ice Bolt's
            // `impact_cold_1` can also be joined.
            let joinable: Vec<(u64, u32)> = {
                if let Ok(m) = cost::lock(&self.mixer) {
                    self.insts.retain(|i| m.playing(i.0));
                }
                self.active().into_iter().filter(|a| a.base == r.base && !a.stopping).map(|a| (a.voice, a.start)).collect()
            };
            if let Some((v, st)) = joinable.into_iter().find(|(_, st)| joins(compound, counter, *st)) {
                if let Some(i) = self.insts.iter_mut().find(|i| i.0 == v) {
                    i.3 += 1;
                }
                if event_log() {
                    println!("906 sound join frame {} t {now:.3}s {what} {name}: joins voice {v} ({} tick(s) after its start, Compound {compound}; no new voice; impact)", self.ticks, counter.wrapping_sub(st)); // Per-event line, gated like the perf ones
                }
                return;
            }
        }
        let c = match self.sel.select(&self.bank, &name) {
            Ok(c) => c,
            Err(e) => {
                println!("906 sound {what} {name}: {e} (silent)");
                return;
            }
        };
        // The instance start uses the HD-redirected row's Delay (set before the variant is selected), the
        // priority is the selected row's (HYPOTHESIS for groups whose variants differ in Priority).
        let delay = self.bank.rows[r.base].delay.max(0) as u32;
        let cand = Act { voice: 0, row: c.row, base: r.base, start: counter.wrapping_add(delay), priority: self.bank.rows[c.row].priority, stopping: false };
        let group = self.bank.rows[r.base].sound.clone();
        let active = self.active();
        if let Err(why) = admit(&cand, &group, &active, self.press) {
            if event_log() {
                println!("906 sound skip frame {} t {now:.3}s {what} {name} -> {} (variant {}/{}): refused, {why} (impact voice admission)", self.ticks, self.bank.rows[c.row].sound, c.variant, c.count); // Per-event line, gated like the perf ones
            }
            return;
        }
        let start = cand.start as f64 / COUNTER_HZ; // the instance start in whole ticks (joins compare ticks)
        if let Some(id) = self.play_choice(&what, c, None, emit, 1.0, None, true) {
            self.insts.push((id, r.base, start, 1));
        }
    }

    /// Join the first eligible voice in creation order without starting another voice. Skip
    /// stopping voices. For the HD row, `Compound` below zero always permits joining, zero
    /// disables it and a positive value limits age in ticks from the start including `Delay`.
    /// Matching on the HD row is an assumption. Applicability to non-missile sounds is unknown.
    fn join(&mut self, name: &str, now: f64) -> Option<u64> {
        if !self.compound {
            return None;
        }
        let r = self.bank.resolve(name).ok()?;
        let c = self.bank.rows[r.base].compound;
        if c == 0 {
            return None;
        }
        let m = cost::lock(&self.mixer).ok()?;
        self.insts.retain(|i| m.playing(i.0));
        let inst = self.insts.iter_mut().find(|i| i.1 == r.base && m.joinable(i.0) && (c < 0 || (now >= i.2 && (now - i.2) * COUNTER_HZ <= c as f64 + 1e-6)))?;
        inst.3 += 1;
        Some(inst.0)
    }

    /// compound: a new instance of `name` (voice `id`) that later units may join.
    fn instance(&mut self, name: &str, id: u64, now: f64) {
        if !self.compound {
            return;
        }
        if let Ok(r) = self.bank.resolve(name) {
            let start = now + self.bank.rows[r.base].delay.max(0) as f64 / COUNTER_HZ;
            self.insts.push((id, r.base, start, 1));
        }
    }

    /// When the last unit releases a voice, fade it out only if the HD-redirected row sets
    /// `Loop` (sounds.bin flag 0x10). Let one-shots finish. Generic missile removal and
    /// pending fades may require additional handling.
    fn end_stops(&self, voice: Option<u64>, name: Option<&str>) -> bool {
        if !self.oneshot {
            return true;
        }
        let looped = match voice {
            Some(v) => cost::lock(&self.mixer).ok().and_then(|m| m.looped(v)),
            None => name.and_then(|n| self.bank.resolve(n).ok()).map(|r| self.bank.rows[r.base].looped),
        };
        looped.unwrap_or(true)
    }

    /// compound: the last unit let go of a shared voice: one line with the units it held.
    fn end(&mut self, voice: u64, what: &str) {
        if let Some(k) = self.insts.iter().position(|i| i.0 == voice) {
            let (_, _, start, units) = self.insts[k];
            if units > 1 {
                println!("906 sound frame {} t {:.3}s {what}: the last of {units} units let go of voice {voice} (one instance for {:.2} s, compound)", self.ticks, self.time, self.time - start);
            }
            self.insts.remove(k);
        }
    }

    /// refused: the refusals of `name` since its first refused line, for its start line.
    fn admitted(&mut self, name: &str) -> String {
        self.refused.names.remove(name).map_or(String::new(), |n| format!(" (after {n} refusals by the voice cap)"))
    }

    fn say_once(&mut self, key: &str, line: String) {
        if self.said.insert(key.to_owned()) {
            println!("{line}");
        }
    }

    /// HD animation sound events (combined.timelines `animationEvents`) of the clip the active avatar draws this tick,
    /// and of `layer` (the run clip, its time and length under a run + cast, when the host passes one), fired when the
    /// clip time passes their `eventTimestamp` ([`clip_windows`]).
    /// - Sorceress: her player timelines and the player footstep route. Any weapon class: the drawn clip's own events
    ///   (`1hs_run`, `stf_walk`, ..; nothing is bound to the hth names).
    /// - Diablo: his enemy timelines (`data/hd/character/enemy/diablo/`) and his monsounds row as a monster
    ///   unit (category 1 footstep, 2 weapon, 3 attack voice); before, his clips were looked up in the Sorceress file
    ///   and were silent.
    fn steps(&mut self, avatars: &Avatars, layer: Option<(String, f32, f32)>) {
        // Observe the avatar when sound initializes after an accepted switch.
        if !self.world_paused {
            self.diablo_appears(avatars.active(), d2r_render::camera::shake::diablo_appears_delay_ms());
        }
        self.steps_actor(avatars.active(), avatars.active_actor(), layer);
    }

    fn steps_actor(&mut self, avatar: AvatarId, actor: &d2r_render::map_actor::PlayerActor, layer: Option<(String, f32, f32)>) {
        self.steps_unit(avatar, None, actor, layer);
    }

    /// The animation sound events of one drawn hero actor: the local hero / active avatar (`peer` None,
    /// its sounds at the local player's priority) or another player (`peer` Some(unit id): its footstep, id and weapon
    /// events, 3D at its position, audio-followups). Each unit keeps its own clip times.
    fn steps_unit(&mut self, avatar: AvatarId, peer: Option<u32>, actor: &d2r_render::map_actor::PlayerActor, layer: Option<(String, f32, f32)>) {
        let Some((clip, now, dur, looped)) = actor.clip_now() else { return };
        let mut tracks = vec![(clip.to_owned(), now, dur, looped)];
        if let Some((c, t, d)) = layer.filter(|l| l.0 != clip) {
            tracks.push((c, t, d, true));
        }
        let run_clip = actor.clips().1.to_owned();
        let walks = actor.walks(); // A walk clip steps as a walk (merged into the per-track run rule)
        let unit_at = actor.at();
        let entity_path = actor.entity_path().to_owned();
        let variant = actor.variant().to_owned();
        let (elapsed, prev) = match peer {
            None => {
                let elapsed = self.anim_at.map(|t| (self.time - t).max(0.0) as f32);
                self.anim_at = Some(self.time);
                let mut prev = std::mem::take(&mut self.anim);
                if self.anim_avatar != Some(avatar) {
                    prev.clear();
                    self.anim_avatar = Some(avatar);
                }
                (elapsed, prev)
            }
            Some(id) => {
                let time = self.time;
                // A player not drawn for 5 s starts over (its old clip times are stale).
                self.peer_anim.retain(|_, (_, at)| time - *at < 5.0);
                match self.peer_anim.remove(&id) {
                    Some((prev, at)) => (Some((time - at).max(0.0) as f32), prev),
                    None => (None, Vec::new()),
                }
            }
        };
        let mut sounding = Vec::new();
        let hero = std::mem::replace(&mut self.hero, peer.is_none() && avatar != AvatarId::Diablo);
        for (clip, now, dur, looped) in tracks {
            let windows = clip_windows(prev.iter().find(|(c, _)| *c == clip).map(|(_, t)| *t), now, dur, looped, elapsed);
            sounding.push((clip.clone(), now));
            let is_run = (clip == run_clip || clip.ends_with("_run") || clip.contains("_run_")) && !walks;
            if !self.world_paused && !windows.is_empty() {
                self.clip_events(avatar, peer, &entity_path, &variant, &clip, &windows, is_run, unit_at);
            }
        }
        self.hero = hero;
        match peer {
            None => self.anim = sounding,
            Some(id) => {
                self.peer_anim.insert(id, (sounding, self.time));
            }
        }
    }

    /// load & cache `<class dir>/animation/combined.timelines` for any hero class (Barbarian dual-wield, Assassin claws, etc.).
    fn player_timeline(&mut self, entity_path: &str) -> (Option<Arc<serde_json::Value>>, String) {
        let Some(path) = player_timeline_path(entity_path) else {
            return (None, cast::SORC_TIMELINES.to_owned());
        };
        if path.eq_ignore_ascii_case(cast::SORC_TIMELINES) {
            return (None, path);
        }
        if !self.player_timelines.contains_key(&path) {
            let v = match (self.read)(&path).and_then(|b| {
                let b = b.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(&b);
                serde_json::from_slice::<serde_json::Value>(b).map_err(|e| e.to_string())
            }) {
                Ok(v) => Some(Arc::new(v)),
                Err(e) => {
                    println!("906 sound {path}: {e} (falling back to Sorceress timelines)");
                    None
                }
            };
            self.player_timelines.insert(path.clone(), v);
        }
        (self.player_timelines.get(&path).cloned().flatten(), path)
    }

    /// The sound events of one avatar clip inside `windows`.
    fn clip_events(&mut self, avatar: AvatarId, peer: Option<u32>, entity_path: &str, variant: &str, clip: &str, windows: &[(f32, f32, bool)], running: bool, unit_at: [f32; 3]) {
        let diablo = avatar == AvatarId::Diablo && diablo_steps_switch();
        let pick = |tl: &serde_json::Value| {
            let v = &tl["timelines"][clip];
            v.is_object().then(|| v["animationEvents"].as_array().cloned().unwrap_or_default())
        };
        let (events, src) = if diablo {
            let src = "data/hd/character/enemy/diablo/animation/combined.timelines";
            (self.mon_timeline(DIABLO_HD_DIR).and_then(|tl| pick(&tl)), format!("no timeline in {src}"))
        } else {
            let (class_tl, class_src) = self.player_timeline(entity_path);
            match class_tl.and_then(|tl| pick(&tl)) {
                Some(ev) => (Some(ev), String::new()),
                // A clip absent from the class's own timelines is looked up in the Sorceress timelines
                // (the viewer's old default); the line names the class file the clip is missing from.
                None => (self.timelines.as_ref().and_then(pick), missing_clip_note(&class_src)),
            }
        };
        let Some(events) = events else {
            self.say_once(&format!("tl {entity_path} {clip}"), format!("906 sound clip {clip} of {entity_path}: {src} (its animation sounds UNRESOLVED, silent)"));
            return;
        };
        let step_base = match variant {
            "med" => 0xad0,
            "hvy" => 0xb00,
            _ => PLAYER_STEP_BASE,
        };
        for e in events {
            let ts = e["eventTimestamp"].as_f64().unwrap_or(-1.0) as f32;
            if !windows.iter().any(|&(a, b, incl)| (ts > a || (incl && ts >= a)) && ts <= b) {
                continue;
            }
            let param = |n: &str| e["eventParams"].as_array().into_iter().flatten().find(|p| p["parameterName"] == n).map(|p| p["value"].clone());
            let volume = param("volume").and_then(|v| v.as_i64()).unwrap_or(-1);
            if volume != -1 {
                self.say_once(&format!("vol {clip}"), format!("906 sound clip {clip}: event volume {volume} (replaces the selected volume; unit UNRESOLVED, selected volume kept)"));
            }
            let kind = e["type"].as_str().unwrap_or("");
            let category = param("category").and_then(|v| v.as_i64());
            // Use the other player's position, channel and unmodified row priority. At the voice
            // cap, evict the lowest priority, breaking ties by distance and then age.
            match kind {
                "PlaySoundById" => {
                    if let Some(id) = param("id").and_then(|v| v.as_str().map(str::to_owned)) {
                        match peer {
                            None => {
                                self.play(&format!("anim {clip} {ts:.3}s id"), &id);
                            }
                            // SOURCE (installed timelines): every player `PlaySoundById` event has `useEntityHUnit`
                            // true (1401 events, the eight class files): the sound belongs to the drawn entity's unit.
                            Some(pid) if param("useEntityHUnit").and_then(|v| v.as_bool()) != Some(false) => {
                                self.play_with(&format!("anim {clip} {ts:.3}s id player {pid}"), &id, None, Some(Emit::At(unit_at)), 1.0);
                            }
                            Some(_) => self.say_once(
                                &format!("id nounit {clip} {id}"),
                                format!("906 sound clip {clip}: PlaySoundById {id} with useEntityHUnit false on another player (placement UNRESOLVED; silent)"),
                            ),
                        }
                    }
                }
                "PlaySoundByCategory" => match category {
                    Some(k) if diablo => self.cue(None, DIABLO_MONSTATS, clip, unit_at, k, &format!("Diablo {clip} {ts:.3}s")),
                    Some(1) => self.footstep_unit(peer, clip, ts, step_base, running, unit_at),
                    Some(2) => self.weapon_event(peer, entity_path, clip, ts, windows, unit_at),
                    Some(k) => self.say_once(&format!("cat{k} {clip}"), format!("906 sound clip {clip}: sound category {k} not wired for a player (monster vocal; silent)")),
                    None => {}
                },
                _ => {}
            }
        }
    }

    /// Category 2 (the HD weapon event) of a hero clip: the weapon sound of the hero's equipped weapon hit
    /// class ([`d2r_audio::tables::player_weapon_sound`]). The local hero's plays centred at the local
    /// player's priority; another player's at its position. A class without a sound (bow, crossbow) plays none
    /// here. No published hit class (the map viewer's avatar): silent, said once.
    fn weapon_event(&mut self, peer: Option<u32>, entity_path: &str, clip: &str, ts: f32, windows: &[(f32, f32, bool)], at: [f32; 3]) {
        let who = peer.map_or("local hero".to_owned(), |id| format!("player {id}"));
        let Some(hit) = hero_hit_class(peer) else {
            self.say_once(
                &format!("hc none {who}"),
                format!("906 sound clip {clip} of {entity_path}: weapon event, but the {who} has no published weapon hit class (silent)"),
            );
            return;
        };
        let clip_t = windows.last().map_or(ts, |w| w.1);
        let Some(index) = d2r_audio::tables::player_weapon_sound(hit) else {
            println!("906 sound events swing {who} clip {clip} event {ts:.3}s clip time {clip_t:.3}s hit class {hit}: no weapon sound for this hit class (SOURCE table)");
            return;
        };
        let Some(name) = self.bank.row_indexed(index).map(|r| r.sound.clone()) else {
            self.say_once(&format!("hc row {index}"), format!("906 sound events: sounds.txt has no *Index {index} (weapon hit class {hit}; silent)"));
            return;
        };
        println!("906 sound events swing {who} clip {clip} event {ts:.3}s clip time {clip_t:.3}s hit class {hit} -> {name} (*Index {index})");
        #[cfg(test)]
        if let Ok(mut w) = WEAPON_EVENTS.lock() {
            w.push((peer, clip.to_owned(), ts, name.clone()));
        }
        let what = format!("anim {clip} {ts:.3}s weapon {who}");
        match peer {
            None => self.play(&what, &name),
            Some(_) => self.play_with(&what, &name, None, Some(Emit::At(at)), 1.0),
        };
    }

    /// Category 1 plays equipment foley followed by a surface footstep.
    #[allow(dead_code)]
    fn footstep(&mut self, clip: &str, ts: f32, running: bool, at: [f32; 3]) {
        self.footstep_base(clip, ts, PLAYER_STEP_BASE, running, at);
    }

    fn footstep_base(&mut self, clip: &str, ts: f32, base: u32, running: bool, at: [f32; 3]) {
        self.footstep_unit(None, clip, ts, base, running, at);
    }

    /// Centre the local hero's category 1 sounds and route the step to `sfx/ambient/footsteps-player`.
    /// Play a peer's foley and step at their position on the rows' own channels.
    fn footstep_unit(&mut self, peer: Option<u32>, clip: &str, ts: f32, base: u32, running: bool, at: [f32; 3]) {
        let (who, emit, step_channel) = match peer {
            None => ("player".to_owned(), None, Some("sfx/ambient/footsteps-player")),
            Some(id) => (format!("player {id}"), Some(Emit::At(at)), None),
        };
        let tag = peer.map_or(String::new(), |id| format!(" player {id}"));
        // Equipment foley: authentic CASC `leather_footstep_foley` layer.
        self.play_with(&format!("anim {clip} {ts:.3}s footstep foley{tag}"), "leather_footstep_foley", None, emit.clone(), 1.0);
        // Prefer the terrain layer's footstep material and fall back to the classic terrain class.
        let (name, how) = match self.surface(&who, base, running, at) {
            Some(n) => (n, "surface"),
            None if !self.surface_classic => return,
            None => match self.classic_step(&who, base, running, at) {
                Some(n) => (n, "classic"),
                None => return,
            },
        };
        self.play_with(&format!("anim {clip} {ts:.3}s footstep {how}{tag}"), &name, step_channel, emit, 1.0);
    }

    /// Build the HD step name from the base weight (`medium_` for 2768, `heavy_` for 2816,
    /// otherwise `light_`), `run_` or `walk_`, the layer's `FootstepMaterial` and `_1`.
    /// Return `None` for an empty material, absent sound, missing map or disabled lookup.
    fn surface(&mut self, who: &str, base: u32, run: bool, at: [f32; 3]) -> Option<String> {
        let gait = if run { "run" } else { "walk" };
        self.surface_classic = false;
        if std::env::var("D2R_AUDIO_SURFACE").is_ok_and(|v| v == "0") {
            self.say_once("surface off", "906 sound footstep surface sound OFF (D2R_AUDIO_SURFACE=0)".into());
            return None;
        }
        let Some((key, m)) = footstep::window_at(at[0], at[2]) else {
            let (n, b) = footstep::stats();
            self.say_once(
                &format!("surface nowin {who}"),
                format!("906 sound {who} footstep surface at {at:?}: no prepared window layer map holds the unit ({n} windows, {b} B): classic path"),
            );
            self.surface_classic = true;
            return None;
        };
        let (texel, layer) = m.query(at);
        let biome = m.biome.clone();
        let entry = self.biome_steps(&biome).and_then(|v| v.get(layer as usize).cloned());
        let Some((layer_name, material)) = entry else {
            self.say_once(
                &format!("surface nolayer {biome} {layer}"),
                format!("906 sound {who} footstep surface at {at:?}: layer {layer} is outside biome {biome} terrainLayers: classic path"),
            );
            self.surface_classic = true;
            return None;
        };
        if material.is_empty() {
            self.say_once(
                &format!("surface empty {who} {biome} {layer}"),
                format!("906 sound {who} footstep surface: layer {layer} ({layer_name}) of biome {biome} has an empty FootstepMaterial: the game takes its classic terrain class"),
            );
            self.surface_classic = true;
            return None;
        }
        let weight = match base {
            0xad0 => "medium",
            0xb00 => "heavy",
            _ => "light",
        };
        let name = format!("{weight}_{gait}_{material}_1");
        if self.bank.row_named(&name).is_none() {
            self.say_once(&format!("surface noname {name}"), format!("906 sound {who} footstep surface {name}: no sounds.txt row: classic path"));
            self.surface_classic = true;
            return None;
        }
        let k = (format!("{who} {key}"), layer, gait);
        if self.last_surface.get(who) != Some(&k) {
            if event_log() {
                println!("906 sound {who} footstep surface at {at:?}: window {key} ring texel {texel:?} layer {layer} ({layer_name}) of biome {biome}, FootstepMaterial {material:?}, base {base} -> {name} (cs_terrain_query_c CPU port)"); // Footstep line, gated
            }
            self.last_surface.insert(who.to_owned(), k);
        }
        Some(name)
    }

    /// The game's classic footstep where the HD surface path gives no name (empty `FootstepMaterial`):
    /// Classic steps distinguish dirt, indoor stone, outdoor stone, sand, wood and snow.
    /// Act I floor tiles have none of the material flags, so skip the flags and use levels.txt
    /// `SoundEnv`. Assume soundenviron.txt `HD Material 1` supplies the default terrain class.
    /// Without a level use class 0 (dirt). Setting `D2R_AUDIO_CLASSIC_STEP=0` leaves players
    /// with foley only and monsters with their unmodified `Footstep`.
    fn classic_step(&mut self, who: &str, base: u32, run: bool, at: [f32; 3]) -> Option<String> {
        if std::env::var("D2R_AUDIO_SURFACE").is_ok_and(|v| v == "0") {
            return None;
        }
        if std::env::var("D2R_AUDIO_CLASSIC_STEP").is_ok_and(|v| v == "0") {
            self.say_once("classic off", "906 sound classic footstep fallback OFF (D2R_AUDIO_CLASSIC_STEP=0)".into());
            return None;
        }
        let level = self.host_area.flatten().or_else(|| self.area_for(at));
        let env_override = level.and_then(|_| env_override_at(at));
        let phase = self.phase;
        let env = level.map(|l| {
            t::area_ambience_override(&self.levels, &self.envs, l, env_override.as_deref(), phase)
                .or_else(|_| t::area_ambience(&self.levels, &self.envs, l, phase))
        });
        let (class, src) = match &env {
            Some(Ok(p)) => (p.material1, format!("level {} SoundEnv {} {} HD Material 1 = {}", p.level, p.env, p.env_handle, p.material1)),
            Some(Err(e)) => (0, format!("sound environment unreadable ({e}): class 0")),
            None => (0, "no level under the unit: class 0".into()),
        };
        let id = t::classic_step(base, class, run);
        let Some(name) = self.bank.row_indexed(id).map(|r| r.sound.clone()) else {
            self.say_once(&format!("classic noid {id}"), format!("906 sound {who} classic footstep id {id}: no sounds.txt row (silent)"));
            return None;
        };
        self.say_once(
            &format!("classic {who} {class} {run}"),
            format!("906 sound {who} classic footstep (empty FootstepMaterial): {src}; no floor tile flag read (Act 1 floor DT1s have none) -> base {base} + class / run offset = {id} {name} (classic fallback, column assumed)"),
        );
        Some(name)
    }

    /// (layer name, FootstepMaterial) per `terrainDataUltra.terrainLayers` index of biome `stem`
    /// (`data/hd/env/biome/<stem>.json`; the array the viewer's terrain and grass tables use).
    fn biome_steps(&mut self, stem: &str) -> Option<Vec<(String, String)>> {
        if !self.biome_steps.contains_key(stem) {
            let path = format!("data/hd/env/biome/{stem}.json");
            let v = (self.read)(&path).and_then(|b| {
                let b = b.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(&b);
                serde_json::from_slice::<serde_json::Value>(b).map_err(|e| e.to_string())
            });
            let list = match v {
                Ok(v) => {
                    let layers = |q: &str| -> Option<Vec<(String, String)>> {
                        v[q]["terrainLayers"].as_array().map(|a| {
                            a.iter().map(|l| (l["name"].as_str().unwrap_or("").to_owned(), l["FootstepMaterial"].as_str().unwrap_or("").to_owned())).collect()
                        })
                    };
                    let ultra = layers("terrainDataUltra");
                    let other: Vec<&str> = ["terrainDataHigh", "terrainDataMed", "terrainDataLow"]
                        .into_iter()
                        .filter(|q| layers(q).is_some_and(|l| ultra.as_ref().is_some_and(|u| l.iter().map(|x| &x.1).ne(u.iter().map(|x| &x.1)))))
                        .collect();
                    println!(
                        "906 sound footstep biome {stem} ({path}): terrainDataUltra FootstepMaterial {:?}{}",
                        ultra.as_ref().map(|u| u.iter().map(|x| x.1.as_str()).collect::<Vec<_>>()),
                        if other.is_empty() { String::new() } else { format!("; differs in {other:?} (quality choice HYPOTHESIS: Ultra)") }
                    );
                    ultra
                }
                Err(e) => {
                    println!("906 sound footstep biome {path}: {e} (surface steps silent there)");
                    None
                }
            };
            self.biome_steps.insert(stem.to_owned(), list);
        }
        self.biome_steps.get(stem).cloned().flatten()
    }

    /// 3D gains for a new voice of `row` (None: centred) and its re-evaluation record.
    fn place_new(&mut self, emit: Option<Emit>, row: &t::SoundRow, channels: usize) -> (Option<[f32; 4]>, Option<Placed>, String, Option<Steer>) {
        self.place_dist2 = 0.0;
        let Some(e) = emit else { return (None, None, String::new(), None) };
        if !self.spatial {
            return (None, None, " centred (D2R_AUDIO_3D=0)".into(), None);
        }
        if row.is_2d {
            return (None, None, " centred (Is2D)".into(), None);
        }
        let Some(f) = self.falloffs.clone() else { return (None, None, " centred (no falloff classes)".into(), None) };
        match self.voice_matrix_at(&e, &f, row.falloff, row.spread, channels) {
            Ok((m, rel, g)) => {
                self.place_dist2 = rel[0] * rel[0] + rel[1] * rel[1];
                // A row without `Tracking` keeps the position it started at.
                let pos = self.emit_pos(&e);
                let at = if matches!(e, Emit::AudioPlane(_)) { String::new() } else { format!(" at [{:.1},{:.1}]", pos[0], pos[2]) };
                let emit = if row.tracking || matches!(e, Emit::AudioPlane(_)) { e } else { Emit::At(pos) };
                let note = format!(
                    "{at} rel [{:.0},{:.0}] px atten {g:.4} falloff {} spread {} tracking {} gains L {:.3} R {:.3}",
                    rel[0],
                    rel[1],
                    row.falloff,
                    row.spread,
                    row.tracking as u8,
                    m[0] + m[2],
                    m[1] + m[3]
                );
                let steer = self.steer(rel, g, &f, row.spread, channels);
                let note = if steer.is_some() { format!("{note} steam") } else { note };
                (Some(m), Some(Placed { voice: 0, emit, falloff: row.falloff, spread: row.spread, channels }), note, steer)
            }
            Err(err) => {
                self.say_once(&format!("3d {err}"), format!("906 sound 3D position UNRESOLVED ({err}): voice centred"));
                (None, None, " centred (3D UNRESOLVED)".into(), None)
            }
        }
    }

    /// Each travel record's position this tick = the mean of its live units (castapi
    /// `live_missiles`, the last stepped frame). A record whose units are not live keeps its last position.
    /// AUTHORED: several units sharing one voice (a ring) sound at their mean point; which unit the original
    /// voice follows is UNRESOLVED.
    fn travel_positions(&mut self) {
        if !self.travel3d || self.travels.is_empty() {
            self.missile_pos.clear();
            return;
        }
        let live: HashMap<u64, [f32; 3]> = d2r_render::map_particles::castapi::live_missiles().into_iter().map(|l| (l.id, l.world)).collect();
        let ids: std::collections::HashSet<u64> = self.travels.iter().map(|t| t.id).collect();
        self.missile_pos.retain(|id, _| ids.contains(id));
        for t in &self.travels {
            let pts: Vec<[f32; 3]> = t.serials.iter().filter_map(|s| live.get(s).copied()).collect();
            if pts.is_empty() {
                continue;
            }
            let n = pts.len() as f32;
            let mean = pts.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n, a[2] + p[2] / n]);
            self.missile_pos.insert(t.id, mean);
        }
    }

    /// Each path monster missile launch
    /// starts its missiles.txt `TravelSound` at the launch point; the voice follows the flight (origin + direction x
    /// speed x age, travel3d placement; `D2R_AUDIO_TRAVEL_3D=0`: it stays at the launch point) until the flight
    /// ends (its end age, else its Range life). At the end a looping row stops (Fade Out), a one-shot plays out
    /// (`D2R_AUDIO_ONESHOT_PLAYOUT=0` stops every voice). The same
    /// column and rule as the player's missiles; HYPOTHESIS: the voice starts when the sound thread drains the
    /// launch (at most one sound tick late). Off with the monster sounds (`D2R_AUDIO_MONSTERS=0`).
    fn monster_travel(&mut self) {
        let launches = d2r_render::map_monster_missile::take_audio_launches();
        if std::env::var("D2R_AUDIO_MONSTERS").is_ok_and(|v| v == "0") {
            return;
        }
        let now = self.time;
        for l in launches {
            let Some(row) = self.missile_row(&l.missile) else { continue };
            let Some(name) = row.travel.clone() else {
                self.say_once(&format!("mtravel none {}", l.missile), format!("906 sound monster missile {} ({}): no TravelSound (silent)", l.missile, l.monstats));
                continue;
            };
            let id = MON_TRAVEL_BIT | l.serial;
            self.missile_pos.insert(id, l.origin);
            let what = format!("monster {} missile {} TravelSound (flight {})", l.monstats, l.missile, l.serial);
            let emit = if self.travel3d { Emit::Missile(id, l.origin) } else { Emit::At(l.origin) };
            let voice = self.play_with(&what, &name, None, Some(emit), 1.0);
            let looped = self.bank.resolve(&name).map(|r| self.bank.rows[r.base].looped).unwrap_or(false);
            self.mon_travels.push(MonTravel { id, voice, origin: l.origin, dir: l.dir, speed: l.speed_world_per_s, life_s: l.life_s, start: now, shared: l.shared, looped });
        }
        let mut list = std::mem::take(&mut self.mon_travels);
        list.retain(|t| {
            let age = (now - t.start) as f32;
            let end = t.shared.end_s().unwrap_or(f32::INFINITY).min(t.life_s);
            let k = t.speed * age.min(end);
            self.missile_pos.insert(t.id, [t.origin[0] + t.dir[0] * k, t.origin[1] + t.dir[1] * k, t.origin[2] + t.dir[2] * k]);
            if age < end {
                return true;
            }
            if let Some(v) = t.voice.filter(|_| t.looped || !self.oneshot) {
                if let Ok(mut m) = cost::lock(&self.mixer) {
                    m.stop(v);
                }
            }
            false
        });
        self.mon_travels = list;
    }

    /// shatter (sorccold seam `take_audio_shatters`): a frozen monster killed creates its shatter missile
    /// (missiles.txt `icebreaksmall` / `icebreakmedium` / `icebreaklarge`) outside any cast; each starts its row's
    /// `TravelSound` (SOURCE column: `impact_shatter_1`) at the shatter origin, as every missile unit does at its
    /// creation. A row with the Loop bit stops at the row's `Range` (frames at 25 Hz, the shatter's life); a one-shot
    /// plays out (oneshot). A row without TravelSound stays silent (one line). `D2R_AUDIO_SHATTER=0` (or
    /// `D2R_AUDIO_MISSILES=0`): off.
    fn shatter_sounds(&mut self) {
        let list = d2r_render::map_particles::castapi::state::shatter::take_audio_shatters();
        if list.is_empty() {
            return;
        }
        if env_off("D2R_AUDIO_SHATTER") || env_off("D2R_AUDIO_MISSILES") {
            self.say_once("shatter off", "906 sound shatter ice shatter sounds OFF (D2R_AUDIO_SHATTER=0 or D2R_AUDIO_MISSILES=0)".into());
            return;
        }
        for sh in list {
            self.shatter_sound(&sh);
        }
    }

    /// shatter: one shatter's TravelSound (see `shatter_sounds`). Returns the voice.
    fn shatter_sound(&mut self, sh: &d2r_render::map_particles::castapi::state::shatter::Shatter) -> Option<u64> {
        let row = self.missile_row(&sh.missile)?;
        let Some(name) = row.travel.clone() else {
            self.say_once(&format!("shatter none {}", sh.missile), format!("906 sound shatter {} ({}): no TravelSound (silent)", sh.missile, sh.monstats));
            return None;
        };
        let what = format!("shatter unit {} {} missile {} TravelSound", sh.unit, sh.monstats, sh.missile);
        let voice = self.play_with(&what, &name, None, Some(Emit::At(sh.origin)), 1.0);
        let looped = self.bank.resolve(&name).map(|r| self.bank.rows[r.base].looped).unwrap_or(false);
        if let (Some(v), Some(f)) = (voice, row.range_frames) {
            if looped || !self.oneshot {
                self.pending.push((self.time + f as f64 / 25.0, Then::Stop { voice: v, what: format!("{what} at its Range {f} frames"), travel: None }));
            }
        }
        voice
    }

    /// steam_mixer: the Steam input of a positioned voice: one point per channel of the game's pan law, turned by
    /// the row's `Spread` (None: Steam off).
    fn steer(&self, rel: [f32; 3], gain: f32, f: &t::Falloffs, spread: i64, channels: usize) -> Option<Steer> {
        if !self.steam_mixer {
            return None;
        }
        d2r_audio::mix::steer_from_rel(rel, f.listener[1], gain, spread, channels)
    }

    /// steam_mixer: a render error detached Steam Audio: say it once (the voices went back to the matrix).
    fn steam_check(&mut self) {
        if !self.steam_mixer {
            return;
        }
        let failed = cost::lock(&self.mixer).ok().and_then(|mut m| m.steam_failed.take());
        if let Some(e) = failed {
            self.steam_mixer = false;
            println!("906 sound Steam Audio stopped ({e}): positioned voices use the mixer's pan matrix from now on");
        }
    }

    fn emit_pos(&self, e: &Emit) -> [f32; 3] {
        match e {
            Emit::Player => self.listener,
            Emit::Unit(id, p) => self.unit_pos.get(id).copied().unwrap_or(*p),
            Emit::At(p) => *p,
            Emit::AudioPlane(rel) => *rel,
            Emit::Missile(id, p) => self.missile_pos.get(id).copied().unwrap_or(*p),
        }
    }

    fn voice_matrix_at(&self, emit: &Emit, f: &t::Falloffs, falloff: i64, spread: i64, channels: usize) -> Result<([f32; 4], [f32; 3], f32), String> {
        match emit {
            Emit::AudioPlane(rel) => t::voice_matrix_relative(*rel, f, falloff, spread, channels),
            _ => t::voice_matrix_hd(self.emit_pos(emit), self.listener, f, falloff, spread, channels),
        }
    }

    /// Every tick: new 3D gains of each positioned voice (listener moved, tracked unit moved);
    /// ended voices leave the list.
    fn place_update(&mut self) {
        if self.placed.is_empty() {
            return;
        }
        let Some(f) = self.falloffs.clone() else { return };
        let mut placed = std::mem::take(&mut self.placed);
        let gains: Vec<(Option<[f32; 4]>, Option<Steer>, Option<f32>)> = placed
            .iter()
            .map(|p| match self.voice_matrix_at(&p.emit, &f, p.falloff, p.spread, p.channels) {
                _ if !self.spatial => (None, None, None), // live: 3D Positional Sound off, centred
                Ok((m, rel, g)) => (Some(m), self.steer(rel, g, &f, p.spread, p.channels), Some(rel[0] * rel[0] + rel[1] * rel[1])),
                Err(_) => (None, None, None),
            })
            .collect();
        if let Ok(mut m) = cost::lock(&self.mixer) {
            let mut k = 0;
            placed.retain(|p| {
                let (g, steer, dist2) = gains[k];
                k += 1;
                if !m.playing(p.voice) {
                    return false;
                }
                if let Some(d2) = dist2 {
                    m.set_distance(p.voice, d2);
                }
                m.set_matrix(p.voice, g) && m.set_steer(p.voice, steer)
            });
        }
        // A tracked unit that left the registry keeps its last position.
        for p in &mut placed {
            if let Emit::Unit(id, last) = &mut p.emit {
                if let Some(now) = self.unit_pos.get(id) {
                    *last = *now;
                }
            }
            // A voice whose record ended while other records hold it (compound joins) follows
            // the oldest remaining holder; with none it keeps its last position (a one-shot playing out).
            if let Emit::Missile(id, last) = &mut p.emit {
                if let Some(now) = self.missile_pos.get(id) {
                    *last = *now;
                } else if !self.travels.iter().any(|r| r.id == *id) {
                    if let Some(r) = self.travels.iter().find(|r| r.voice == Some(p.voice)) {
                        *id = r.id;
                    }
                }
            }
        }
        self.placed = placed;
    }

    /// monsounds.txt row of a monstats id (cached; one line per id).
    /// Use a superunique's superuniques.txt `MonSound` when present (Countess `countess`,
    /// Smith `smith`, Feature Creep `smithdemon`). Otherwise use monstats, including for
    /// avatars and summons without an id. `UMonSound` differs only for zombie1..5 and
    /// darkelder. Log it without applying it until the eligibility rules are known.
    fn unit_row(&mut self, id: Option<u64>, monstats: &str) -> Option<t::MonSounds> {
        let base = self.mon_row(monstats); // also reads the monster tables once
        match id.and_then(|i| self.unit_class.get(&i).copied()) {
            Some(units::UnitClass::SuperUnique(row)) => {
                if let Some(r) = self.su_row(row, monstats) {
                    return Some(r);
                }
            }
            Some(c @ (units::UnitClass::Unique | units::UnitClass::Champion | units::UnitClass::Minion)) => {
                let ums = self.mon_tables.as_ref().and_then(|t| t.as_ref()).and_then(|(ms, _)| {
                    let r = ms.rows.iter().find(|r| ms.get(r, "Id").eq_ignore_ascii_case(monstats))?;
                    let (u, m) = (ms.get(r, "UMonSound"), ms.get(r, "MonSound"));
                    (!u.is_empty() && !u.eq_ignore_ascii_case(m)).then(|| u.to_owned())
                });
                if let Some(u) = ums {
                    self.say_once(&format!("umonsound {monstats} {c:?}"), format!("906 sound bossaudio {c:?} {monstats}: monstats UMonSound {u} differs from MonSound; which unit flags select it is UNRESOLVED, so MonSound plays"));
                }
            }
            _ => {}
        }
        base
    }

    /// The monsounds row of superunique `row` on base `monstats` (None: the override is empty or
    /// unreadable; the caller uses the monstats row). Cached under "monstats|su<row>".
    fn su_row(&mut self, row: u32, monstats: &str) -> Option<t::MonSounds> {
        let key = format!("{monstats}|su{row}");
        if let Some(r) = self.mon_rows.get(&key) {
            return r.clone();
        }
        let _ = self.mon_row(monstats); // reads monstats / monsounds once
        if self.su_table.is_none() {
            self.su_table = Some(match (self.read)(t::SUPERUNIQUES_TXT).map(|b| Tsv::parse(&b)) {
                Ok(s) => Some(s),
                Err(e) => {
                    println!("906 sound bossaudio superuniques.txt unreadable ({e}): superuniques use their monstats MonSound");
                    None
                }
            });
        }
        let r = match (self.su_table.as_ref().and_then(|s| s.as_ref()), self.mon_tables.as_ref().and_then(|t| t.as_ref())) {
            (Some(su), Some((ms, snd))) => match t::superunique_monsound(su, row) {
                Ok((name, line, Some(m))) => match t::monster_sounds_as(ms, snd, monstats, Some(&m)) {
                    Ok(r) => {
                        println!("906 sound bossaudio superunique {name} (superuniques.txt line {line}) on {monstats}: MonSound {m} (monsounds.txt line {}) replaces the monstats row (SOURCE); HitSound {:?} DeathSound {:?} Attack1/2 {:?} Neutral {:?}", r.monsounds_line, r.hit, r.death, r.attack, r.neutral);
                        Some(r)
                    }
                    Err(e) => {
                        println!("906 sound bossaudio superunique {name} on {monstats}: MonSound {m}: {e}; the monstats row plays");
                        None
                    }
                },
                Ok((name, line, None)) => {
                    println!("906 sound bossaudio superunique {name} (superuniques.txt line {line}) on {monstats}: MonSound empty, the monstats row plays (SOURCE)");
                    None
                }
                Err(e) => {
                    println!("906 sound bossaudio superunique row {row} on {monstats}: {e}; the monstats row plays");
                    None
                }
            },
            _ => None,
        };
        self.mon_rows.insert(key, r.clone());
        r
    }

    fn mon_row(&mut self, monstats: &str) -> Option<t::MonSounds> {
        if let Some(r) = self.mon_rows.get(monstats) {
            return r.clone();
        }
        if self.mon_tables.is_none() {
            let a = (self.read)(t::MONSTATS_TXT).map(|b| Tsv::parse(&b));
            let b = (self.read)(t::MONSOUNDS_TXT).map(|b| Tsv::parse(&b));
            self.mon_tables = Some(match (a, b) {
                (Ok(a), Ok(b)) => Some((a, b)),
                (a, b) => {
                    println!("906 sound monster tables unreadable ({:?} / {:?}): monster sounds silent", a.err(), b.err());
                    None
                }
            });
        }
        let r = match self.mon_tables.as_ref().and_then(|t| t.as_ref()) {
            Some((ms, snd)) => match t::monster_sounds(ms, snd, monstats) {
                Ok(m) => {
                    println!(
                        "906 sound monster {} (monstats.txt line {}) MonSound {} (monsounds.txt line {}): Attack1/2 {:?} delay {:?} prob {:?}; Weapon1/2 {:?} vol {:?} legacy delay {:?} (HD timeline cue time used, legacy delay not added); HitSound {:?} delay {}; DeathSound {:?} delay {}; Footstep {:?} layer {:?} prob {}; Neutral {:?} NeuTime {}; not wired {:?}",
                        m.monstats,
                        m.monstats_line,
                        m.monsound,
                        m.monsounds_line,
                        m.attack,
                        m.attack_delay,
                        m.attack_prob,
                        m.weapon,
                        m.weapon_volume,
                        m.weapon_delay,
                        m.hit,
                        m.hit_delay,
                        m.death,
                        m.death_delay,
                        m.footstep,
                        m.footstep_layer,
                        m.fs_prob,
                        m.neutral,
                        m.neutral_time,
                        m.unwired
                    );
                    Some(m)
                }
                Err(e) => {
                    println!("906 sound monster {monstats}: {e} (silent)");
                    None
                }
            },
            None => None,
        };
        self.mon_rows.insert(monstats.to_owned(), r.clone());
        r
    }

    /// `data/hd/character/enemy/<hd_dir>/animation/combined.timelines`, else the town NPC folder
    /// `data/hd/character/npc/<hd_dir>/...` (the entity lives in one of the two, as in the monster catalog) (cached).
    fn mon_timeline(&mut self, hd_dir: &str) -> Option<Arc<serde_json::Value>> {
        if !self.mon_timelines.contains_key(hd_dir) {
            let mut errors = Vec::new();
            let mut v = None;
            for folder in ["enemy", "npc"] {
                let path = format!("data/hd/character/{folder}/{hd_dir}/animation/combined.timelines");
                match (self.read)(&path).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).map_err(|e| e.to_string())) {
                    Ok(t) => {
                        v = Some(Arc::new(t));
                        break;
                    }
                    Err(e) => errors.push(format!("{path}: {e}")),
                }
            }
            if v.is_none() {
                println!("906 sound {} (its animation sounds silent)", errors.join("; "));
            }
            self.mon_timelines.insert(hd_dir.to_owned(), v);
        }
        self.mon_timelines.get(hd_dir).cloned().flatten()
    }

    /// `data/hd/character/monsters.json`: monstats `Id` (lower case) -> HD entity directory (read once).
    fn hd_dir_of(&mut self, monstats: &str) -> Option<String> {
        if self.hd_dirs.is_none() {
            let map = (self.read)("data/hd/character/monsters.json")
                .ok()
                .and_then(|b| serde_json::from_slice::<HashMap<String, String>>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok())
                .map(|m| m.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect())
                .unwrap_or_else(|| {
                    println!("906 sound data/hd/character/monsters.json unreadable (server unit animation sounds silent)");
                    HashMap::new()
                });
            self.hd_dirs = Some(map);
        }
        self.hd_dirs.as_ref().and_then(|m| m.get(&monstats.to_ascii_lowercase()).cloned())
    }

    /// `prob` percent admission (monsounds `Att1Prb` / `FsPrb`). 100: always, no draw.
    /// HYPOTHESIS: one bounded draw of 100 on the sound generator (the unit's own seed is not
    /// reproduced). Treat zero or less as silent. The meaning of zero is uncertain.
    fn admit(&mut self, prob: i64) -> bool {
        if prob >= 100 {
            return true;
        }
        if prob <= 0 {
            return false;
        }
        self.sel.lcg.bounded(100) < prob
    }

    /// Monster sounds, every tick: registry events (hit, death, incoming missile
    /// hit), each unit's HD timeline cues (footsteps, weapon swing, attack voice, body fall), the
    /// neutral voice rule. `D2R_AUDIO_MONSTERS=0`: off (events still consumed).
    fn monsters(&mut self) {
        let events = units::take_unit_events(&mut self.unit_cursor);
        let clips = units::unit_clips();
        // The Bestiary ticks the registry before the connected world's audio tick. External
        // units are absent from this snapshot. Keep their positions so paused cleanup below
        // also keeps their clip cursors. Only host_unit_cues sees when they leave the world.
        self.unit_pos.retain(|id, _| d2r_render::map_external_units::external_key(*id).is_some());
        self.unit_pos.extend(clips.iter().map(|c| (c.id, c.world)));
        // Unit classes from the events (the spawn event carries it), kept while the unit has a clip
        // (a unit gone from the clips still gets this tick's events' row).
        let pos = &self.unit_pos;
        self.unit_class.retain(|id, _| pos.contains_key(id));
        for e in &events {
            if e.class != units::UnitClass::Normal {
                self.unit_class.insert(e.id, e.class);
            }
        }
        if self.world_paused {
            let counter = self.counter();
            self.units.retain(|id, _| pos.contains_key(id) || *id == crate::bestiary_view::PREVIEW_ID);
            for c in clips {
                let u = self.units.entry(c.id).or_default();
                u.clip = Some((c.clip, c.t));
                u.last_action = counter;
                u.last_neutral = counter;
                u.neutral_voice = None;
            }
            return;
        }
        if std::env::var("D2R_AUDIO_MONSTERS").is_ok_and(|v| v == "0") {
            if !events.is_empty() {
                self.say_once("monsters off", "906 sound monster sounds OFF (D2R_AUDIO_MONSTERS=0)".into());
            }
            return;
        }
        let now = self.time;
        let counter = self.counter();
        let b = self.cost.begin();
        for ev in events {
            let row = self.unit_row(Some(ev.id), &ev.monstats);
            let unit = self.units.entry(ev.id).or_insert_with(|| MonUnit { last_action: counter, last_neutral: counter, ..Default::default() });
            match ev.kind {
                // Monsounds Init at the unit when it is added (D2R_AUDIO_INIT=0 off).
                units::UnitEventKind::Spawned => {
                    self.init(ev.id, &ev.monstats, row.as_ref(), ev.world, counter);
                }
                units::UnitEventKind::AttackStarted { .. } => unit.last_action = counter,
                units::UnitEventKind::Hit { skill, missile } => {
                    unit.last_action = counter;
                    if !ev.get_hit && hit_mode_gate() {
                        // No get-hit mode, no dispatcher (Static Field, Fire Wall / Blaze / Meteor fire,
                        // hits under the get-hit threshold, hits on a frozen unit).
                        self.say_once(
                            &format!("soft {skill} {missile:?}"),
                            format!("906 sound unit hit by {skill} {missile:?} without get-hit (soft hit, frozen unit or under the get-hit threshold): no impact and no hurt voice; the missile HitSound stays (impact and hurt voices require death, get-hit or knockback; D2R_AUDIO_HIT_MODE_GATE=0: every hit plays them)"),
                        );
                    } else {
                        let class = self.impacts(ev.id, &skill, missile.as_deref(), ev.world, false, ev.hit_class);
                        if !t::impact_voice_allowed(class) {
                            self.say_once(&format!("novoice {class}"), format!("906 sound hit class {class:#x}: no hurt / death voice (high nibble 0xA0)"));
                        } else if let Some(r) = &row {
                            if let Some(h) = r.hit.clone() {
                                let what = format!("unit {} {} HitSound (HitDelay {})", ev.id, ev.monstats, r.hit_delay);
                                self.pending.push((now + r.hit_delay as f64 / COUNTER_HZ, Then::Place { what, name: h, emit: Some(Emit::Unit(ev.id, ev.world)), gain: 1.0, dedup: false }));
                            }
                        }
                    }
                    self.incoming(ev.id, &skill, missile, ev.world);
                    self.chill(ev.id, &skill, ev.world);
                }
                units::UnitEventKind::Died { skill, missile } => {
                    // Stop the monster's vocal group at death unless `D2R_AUDIO_DEATH_STOP=0`.
                    self.death_stop(ev.id, &ev.monstats);
                    let class = self.impacts(ev.id, &skill, missile.as_deref(), ev.world, true, ev.hit_class);
                    if !t::impact_voice_allowed(class) {
                        self.say_once(&format!("novoice {class}"), format!("906 sound hit class {class:#x}: no hurt / death voice (high nibble 0xA0)"));
                    } else if let Some(r) = &row {
                        if let Some(d) = r.death.clone() {
                            let what = format!("unit {} {} DeathSound (DeaDelay {})", ev.id, ev.monstats, r.death_delay);
                            self.pending.push((now + r.death_delay as f64 / COUNTER_HZ, Then::Place { what, name: d, emit: Some(Emit::Unit(ev.id, ev.world)), gain: 1.0, dedup: false }));
                        }
                    }
                    self.incoming(ev.id, &skill, missile, ev.world);
                }
                units::UnitEventKind::Removed => {
                    self.removed(ev.id);
                    self.units.remove(&ev.id);
                    self.unit_states.remove(&ev.id);
                }
                units::UnitEventKind::PlayerAttacked { melee, clip, target, .. } => {
                    self.player_attacked(ev.id, &ev.monstats, melee, &clip, target);
                }
                // Monster casts: skills.txt stsound at the start, dosound at the action.
                units::UnitEventKind::SkillStarted { skill, skill_id, .. } => {
                    unit.last_action = counter;
                    self.monster_cast_sound(ev.id, &ev.monstats, &skill, skill_id, ev.world, false);
                }
                units::UnitEventKind::SkillAction { skill, skill_id, .. } => {
                    self.monster_cast_sound(ev.id, &ev.monstats, &skill, skill_id, ev.world, true);
                }
                // resurrect: no table row names a sound for the raise itself; the raised unit's monsounds Skill1 plays
                // at its ResurrectMode S1 clip entry (`unit_timeline`), the shaman's skills.txt stsound / dosound above.
                units::UnitEventKind::Resurrected { .. } => {}
                // After a Fallen's one-in-twenty `sound17` roll, play `Flee` at the unit if at least
                // four 25 Hz ticks have passed since the last global cry. Additional random variation
                // and whether other sounds reset this timer remain unresolved.
                units::UnitEventKind::FleeStarted { sound17, .. } => {
                    let flee = row.as_ref().and_then(|r| r.unwired.iter().find(|(c, _)| c == "Flee").map(|(_, v)| v.clone()));
                    match flee {
                        _ if !sound17 => {}
                        None => self.say_once(&format!("noflee {}", ev.monstats), format!("906 sound unit {} {} flee: its monsounds row has no Flee column value (silent)", ev.id, ev.monstats)),
                        Some(_) if counter.wrapping_sub(self.flee_stamp) < 4 => {
                            if event_log() {
                                println!("906 sound unit {} {} flee cry skipped: counter {counter} is {} after the last cry (minimum 4)", ev.id, ev.monstats, counter.wrapping_sub(self.flee_stamp)); // Skip line, gated
                            }
                        }
                        Some(name) => {
                            self.flee_stamp = counter;
                            let what = format!("unit {} {} Flee (flee decision, sound17)", ev.id, ev.monstats);
                            self.pending.push((now, Then::Place { what, name, emit: Some(Emit::Unit(ev.id, ev.world)), gain: 1.0, dedup: false }));
                        }
                    }
                }
                // Play the effective monsounds `Taunt` immediately at the unit without a chance roll.
                // `unit_row` includes superunique overrides. Log a missing cue once and stay silent.
                units::UnitEventKind::Taunted => {
                    match row.as_ref().and_then(|r| r.unwired.iter().find(|(c, _)| c == "Taunt").map(|(_, v)| v.clone())) {
                        None => self.say_once(&format!("notaunt {}", ev.monstats), format!("906 sound unit {} {} taunt: its monsounds row has no Taunt column value (silent)", ev.id, ev.monstats)),
                        Some(name) => {
                            let what = format!("unit {} {} Taunt (AI pre-action)", ev.id, ev.monstats);
                            self.pending.push((now, Then::Place { what, name, emit: Some(Emit::Unit(ev.id, ev.world)), gain: 1.0, dedup: false }));
                        }
                    }
                }
                // `LevelCleared` carries no unit sound, so this unit dispatch stays silent
                // on purpose (no voice, no console line). The clear's one audible cue is the Den of Evil quest stinger:
                // monsters hands each quest level's clear off once per run (`cleared_handoff`) to
                // `music::level_cleared`, which queues the `den` stinger once for the music director. Playing anything
                // here as well would sound the clear twice.
                units::UnitEventKind::LevelCleared { .. } => {}
                // A unit event kind that is not wired yet stays silent (one console line) instead of breaking every
                // build; `unit_event_kinds_wired` lists the wired kinds and names a new one.
                #[allow(unreachable_patterns)]
                other => {
                    let name = format!("{other:?}").split([' ', '{', '(']).next().unwrap_or_default().to_string();
                    self.say_once(&format!("unwired event {name}"), format!("906 sound unit event {name} has no sound arm yet (silent; the CPU test unit_event_kinds_wired names it)"));
                }
            }
        }
        self.cost.add_nested(cost::S_MON_EVENTS, b);
        let b = self.cost.begin();
        self.state_edges(&clips);
        self.cost.add_nested(cost::S_MON_STATES, b);
        let b = self.cost.begin();
        for c in &clips {
            self.unit_timeline(c);
        }
        self.cost.add_nested(cost::S_MON_TIMELINE, b);
        let b = self.cost.begin();
        self.neutral(&clips, counter);
        self.cost.add_nested(cost::S_MON_NEUTRAL, b);
    }

    /// Play the states.txt `onsound` of `freeze` (Glacial Spike's
    /// freeze ring, Frozen Armor's freeze of a melee attacker) and `poison` when a live registry unit enters
    /// the state (monster `frozen_until` / `poisoned_until`). SOURCE: the tables (freeze
    /// `impact_bluemotize_1`, poison `impact_poison_1`; offsound empty). HYPOTHESIS: the client plays onsound
    /// when the state turns on; a refresh or a stronger poison while the state lasts is silent; a unit that
    /// dies frozen plays none. Apply freeze before checking get-hit mode. With the mode gate
    /// enabled, drop the freezing hit's pending impacts and hurt voice.
    /// Disable with `D2R_AUDIO_FREEZE_SOUND=0`,
    /// `D2R_AUDIO_POISON_SOUND=0`, both with `D2R_AUDIO_STATE_SOUND=0`.
    fn state_edges(&mut self, clips: &[units::UnitClip]) {
        let off = |v: &str| std::env::var(v).is_ok_and(|x| x == "0");
        let all_off = off("D2R_AUDIO_STATE_SOUND");
        let (freeze_on, poison_on) = (!all_off && !off("D2R_AUDIO_FREEZE_SOUND"), !all_off && !off("D2R_AUDIO_POISON_SOUND"));
        if !freeze_on && !poison_on {
            if !clips.is_empty() {
                self.say_once("state edges off", "906 sound freeze / poison state onsound OFF (D2R_AUDIO_STATE_SOUND / D2R_AUDIO_FREEZE_SOUND / D2R_AUDIO_POISON_SOUND=0)".into());
            }
            return;
        }
        let now_states: Vec<(u64, bool, bool, [f32; 3])> = units::with_units(|r| {
            clips
                .iter()
                .map(|c| {
                    let live = r.unit(c.id).is_some_and(|u| u.live());
                    (c.id, live && r.frozen_until(c.id).is_some(), live && r.poisoned_until(c.id).is_some(), c.world)
                })
                .collect()
        });
        let seen: std::collections::HashSet<u64> = now_states.iter().map(|s| s.0).collect();
        self.unit_states.retain(|id, _| seen.contains(id));
        for (id, frozen, poisoned, world) in now_states {
            let (was_frozen, was_poisoned) = self.unit_states.insert(id, (frozen, poisoned)).unwrap_or((false, false));
            if freeze_on && frozen && !was_frozen {
                if hit_mode_gate() {
                    let tag = format!("unit {id} ");
                    let before = self.pending.len();
                    self.pending.retain(|(_, th)| !matches!(th, Then::Place { what, .. } if what.starts_with(&tag) && (what.contains("get-hit impact") || what.contains("HitSound (HitDelay"))));
                    if self.pending.len() != before {
                        if event_log() {
                            println!("906 sound frame {} t {:.3}s unit {id} frozen by its hit: {} pending get-hit impact / hurt voice dropped (freeze before the get-hit test; D2R_AUDIO_HIT_MODE_GATE=0: kept)", self.ticks, self.time, before - self.pending.len()); // Skip line, gated
                        }
                    }
                }
                self.state_on(id, "freeze", world);
            }
            if poison_on && poisoned && !was_poisoned {
                self.state_on(id, "poison", world);
            }
        }
    }

    /// states.txt + difficultylevels.txt, read once (state onsounds, the cold divisor).
    fn load_state_tables(&mut self) {
        if self.state_tables.is_none() {
            let a = (self.read)(t::STATES_TXT).map(|b| Tsv::parse(&b));
            let b = (self.read)(t::DIFFICULTYLEVELS_TXT).map(|b| Tsv::parse(&b));
            self.state_tables = Some(match (a, b) {
                (Ok(a), Ok(b)) => Some((a, b)),
                (a, b) => {
                    println!("906 sound states / difficultylevels unreadable ({:?} / {:?}): state sounds silent", a.err(), b.err());
                    None
                }
            });
        }
    }

    /// The states.txt `onsound` of `state` at unit `id` (none in the row: one line, silent).
    fn state_on(&mut self, id: u64, state: &str, world: [f32; 3]) {
        self.load_state_tables();
        let Some(Some((states, _))) = &self.state_tables else { return };
        let sound = t::state_on_sound(states, state);
        self.say_once(
            &format!("state on {state}"),
            format!("906 sound unit enters states.txt {state}: onsound {sound:?} (SOURCE table; HYPOTHESIS: played when the state turns on, refresh silent; off D2R_AUDIO_{}_SOUND=0)", state.to_ascii_uppercase()),
        );
        if let Some(name) = sound {
            self.pending.push((self.time, Then::Place { what: format!("unit {id} {state} state onsound"), name, emit: Some(Emit::Unit(id, world)), gain: 1.0, dedup: false }));
        }
    }

    /// On get-hit or death, select the weapon impact with `hit_class & 0xF` and the elemental
    /// layer with `hit_class & 0xF0`. Use the melee packet's resolved class for direct Smite.
    /// Other receivers use the missile or skill table class. Return the dispatched class.
    fn impacts(&mut self, id: u64, skill: &str, missile: Option<&str>, world: [f32; 3], death: bool, hit_class: Option<u8>) -> i64 {
        // A missile hit: the missile's HitClass. A skill hit without a missile (Static Field, Telekinesis):
        // the skill's skills.txt HitClass (HYPOTHESIS: the class source; D2R_AUDIO_SKILL_HITCLASS=0: none).
        let class = match missile {
            Some(m) => self.missile_row(m).map_or(0, |r| r.hit_class),
            None if skill == "Smite" || skill == "Thorns" => i64::from(hit_class.unwrap_or(0)),
            None if std::env::var("D2R_AUDIO_SKILL_HITCLASS").is_ok_and(|v| v == "0") => 0,
            None => t::skill_hit_class(&self.skills, skill).unwrap_or(0),
        };
        // If the high nibble is empty, assume the skill's `EType` describes the damage that
        // landed. A zero base becomes 0xD. Static Field gives 0x4D and Blizzard shards give
        // 0x3D, selecting `impact_cold_1` like Frost Nova's 0x30.
        let class = if std::env::var("D2R_AUDIO_ELEMENT_HITCLASS").is_ok_and(|v| v == "0") {
            class
        } else {
            let e = t::skill_element(&self.skills, skill).map(|e| e.etype);
            let c = t::element_hit_class(class, e.as_deref());
            if c != class {
                self.say_once(&format!("element {skill} {missile:?}"), format!("906 sound unit hit by {skill} {missile:?}: hit class {class:#x} has no element -> {c:#x} (skills.txt EType {e:?}; element inferred from EType, mapping assumed; D2R_AUDIO_ELEMENT_HITCLASS=0: off)"));
            }
            c
        };
        let ids = t::impact_sounds(class, death);
        let names: Vec<(u32, Option<String>)> = ids.iter().flatten().map(|&i| (i, self.bank.row_indexed(i).map(|r| r.sound.clone()))).collect();
        let source = if matches!(skill, "Smite" | "Thorns") && missile.is_none() { "resolved melee event" } else { "HYPOTHESIS table class source" };
        self.say_once(
            &format!("impact {skill} {missile:?} {death}"),
            format!("906 sound unit hit by {skill} {missile:?}: hit class {class:#x} -> impact sounds {names:?} ({}; {source})", if death { "death" } else { "get-hit" }),
        );
        for (i, n) in names {
            match n {
                Some(n) => self.pending.push((self.time, Then::Place { what: format!("unit {id} {} impact (hit class {class:#x}, id {i})", if death { "death" } else { "get-hit" }), name: n, emit: Some(Emit::Unit(id, world)), gain: 1.0, dedup: false })),
                None => self.say_once(&format!("noimpact {i}"), format!("906 sound impact id {i}: no sounds.txt row with that *Index (silent)")),
            }
        }
        class
    }

    /// Play the cold state's `onsound` when a cold hit first chills a unit.
    /// Trigger (HYPOTHESIS): a registry Hit (not a kill) from a skill whose skills.txt `EType` is cold
    /// with `ELen` > 0 (level 1) starts the chill, length `ELen / MonsterColdDivisor` (Normal) frames;
    /// a repeated hit extends the chill silently. Assume states.txt `onsound` plays only on
    /// entry. Freeze and poison use the registry ([`Self::state_edges`]). Disable state sounds
    /// with `D2R_AUDIO_STATE_SOUND=0`.
    fn chill(&mut self, id: u64, skill: &str, world: [f32; 3]) {
        if std::env::var("D2R_AUDIO_STATE_SOUND").is_ok_and(|v| v == "0") {
            return;
        }
        let Some(e) = t::skill_element(&self.skills, skill) else { return };
        if e.etype != "cold" || e.len_frames <= 0 {
            return;
        }
        self.load_state_tables();
        let Some(Some((states, levels))) = &self.state_tables else { return };
        let sound = t::state_on_sound(states, "cold");
        let div = t::monster_cold_divisor(levels, "Normal").filter(|d| *d > 0).unwrap_or(1);
        let len = (e.len_frames / div).max(1) as f64 / COUNTER_HZ;
        let now = self.time;
        let Some(unit) = self.units.get_mut(&id) else { return };
        let fresh = unit.chill_until.is_none_or(|t| now >= t);
        unit.chill_until = Some(unit.chill_until.filter(|_| !fresh).map_or(now + len, |t| t.max(now + len)));
        self.say_once(
            &format!("chill {skill}"),
            format!("906 sound {skill} hit chills the unit: states.txt cold onsound {sound:?}, length ELen {} / MonsterColdDivisor {div} (Normal) frames = {len:.2} s; renewal while chilled: no sound (HYPOTHESIS trigger; D2R_AUDIO_STATE_SOUND=0: off)", e.len_frames),
        );
        if let (true, Some(name)) = (fresh, sound) {
            self.pending.push((now, Then::Place { what: format!("unit {id} cold state onsound ({skill})"), name, emit: Some(Emit::Unit(id, world)), gain: 1.0, dedup: false }));
        }
    }

    /// monstats2 `HitClass` of a monster (through monstats `MonStatsEx`; cached, one line per id).
    fn monster_hit_class(&mut self, monstats: &str) -> Option<i64> {
        if let Some(c) = self.hit_classes.get(monstats) {
            return *c;
        }
        let a = (self.read)(t::MONSTATS_TXT).map(|b| Tsv::parse(&b));
        let b = (self.read)(t::MONSTATS2_TXT).map(|b| Tsv::parse(&b));
        let c = match (a, b) {
            (Ok(a), Ok(b)) => t::monster_hit_class(&a, &b, monstats),
            (a, b) => Err(format!("tables unreadable ({:?} / {:?})", a.err(), b.err())),
        };
        let c = match c {
            Ok(c) => {
                println!("906 sound {monstats} melee hit class {c:#x} (monstats2.txt HitClass via MonStatsEx)");
                Some(c)
            }
            Err(e) => {
                println!("906 sound {monstats} melee hit class: {e} (player get-hit impact silent)");
                None
            }
        };
        self.hit_classes.insert(monstats.to_owned(), c);
        c
    }

    /// Assume each `PlayerAttacked` event enters get-hit mode. The viewer has no damage or
    /// hit recovery. For melee, assume the attacker's monstats2 `HitClass` selects the impact.
    /// Play the class hurt voice (`sorceress_hit_1`) two ticks later unless it is still playing.
    fn player_attacked(&mut self, id: u64, monstats: &str, melee: bool, clip: &str, target: [f32; 3]) {
        let class = if melee {
            self.monster_hit_class(monstats).unwrap_or(0)
        } else {
            self.say_once(&format!("pa ranged {monstats}"), format!("906 sound {monstats} ranged attack on the player: its hit class is the missile's (no missile in the event): impacts silent"));
            0
        };
        let ids = t::impact_sounds(class, false);
        let names: Vec<(u32, Option<String>)> = ids.iter().flatten().map(|&i| (i, self.bank.row_indexed(i).map(|r| r.sound.clone()))).collect();
        self.say_once(
            &format!("pa {monstats} {clip}"),
            format!("906 sound player attacked by unit {id} {monstats} {clip} (melee {melee}): hit class {class:#x} -> impacts {names:?}, then the class hurt voice (assuming every reach-hit is a get-hit)"),
        );
        let now = self.time;
        for (i, n) in names {
            if let Some(n) = n {
                self.pending.push((now, Then::Place { what: format!("player get-hit impact by unit {id} {monstats} (hit class {class:#x}, id {i})"), name: n, emit: Some(Emit::At(target)), gain: 1.0, dedup: false }));
            }
        }
        if !t::impact_voice_allowed(class) {
            return;
        }
        if self.anim_avatar == Some(AvatarId::Diablo) && diablo_steps_switch() {
            // The Diablo avatar is a monster
            // (monstats `diablo`), so his get-hit voice is his monsounds row's `HitSound` after `HitDelay`, as the
            // monster dispatcher plays it for a registry unit (SOURCE rows; HYPOTHESIS as above: every reach-hit is
            // a get-hit). Never the Sorceress class voice. `D2R_AUDIO_DIABLO_STEPS=0`: the old Sorceress voice.
            match self.mon_row(DIABLO_MONSTATS).and_then(|r| r.hit.clone().map(|h| (h, r.hit_delay))) {
                Some((h, d)) => self.pending.push((now + d as f64 / COUNTER_HZ, Then::Place { what: format!("Diablo avatar get-hit HitSound (HitDelay {d}) by unit {id}"), name: h, emit: Some(Emit::At(target)), gain: 1.0, dedup: false })),
                None => self.say_once("diablo nohit", format!("906 sound Diablo avatar get-hit: monsounds {DIABLO_MONSTATS} has no HitSound (silent)")),
            }
            return;
        }
        let Some([(hurt, delay), _]) = t::player_voice(PLAYER_CLASS) else { return };
        let busy = self.player_hurt.is_some_and(|v| cost::lock(&self.mixer).is_ok_and(|m| m.playing(v)));
        if busy || self.pending.iter().any(|(_, w)| matches!(w, Then::Hurt { .. })) {
            if event_log() {
                println!("906 sound frame {} t {now:.3}s player hurt voice skipped: the previous one is still playing (overlap rule assumed)", self.ticks); // Skip line, gated
            }
            return;
        }
        match self.bank.row_indexed(hurt).map(|r| r.sound.clone()) {
            Some(n) => self.pending.push((now + delay as f64 / COUNTER_HZ, Then::Hurt { what: format!("player hurt voice (class {PLAYER_CLASS}, delay {delay}) by unit {id}"), name: n, emit: Some(Emit::At(target)) })),
            None => self.say_once("nohurt", format!("906 sound player hurt voice id {hurt}: no sounds.txt row (silent)")),
        }
    }

    /// Play the missile row's `HitSound` at unit contact. Without a missile, stay silent.
    fn incoming(&mut self, id: u64, skill: &str, missile: Option<String>, world: [f32; 3]) {
        let Some(m) = missile else {
            self.say_once(&format!("nomis {skill}"), format!("906 sound unit hit by {skill} without a missile row: no incoming hit sound (none in the tables; no substitute)"));
            return;
        };
        match self.missile_row(&m).and_then(|r| r.hit) {
            Some(h) => self.pending.push((self.time, Then::Impact { what: format!("unit {id} hit by {skill} {m} HitSound"), name: h, emit: Some(Emit::At(world)), missile: m.clone(), side: Side::Registry })),
            None => self.say_once(&format!("nohit {m}"), format!("906 sound {skill} {m} unit contact: no HitSound in its row")),
        }
    }

    /// HD timeline sound cues of one unit's current clip passed since the last tick.
    fn unit_timeline(&mut self, c: &units::UnitClip) {
        let counter = self.counter();
        let unit = self.units.entry(c.id).or_insert_with(|| MonUnit { last_action: counter, last_neutral: counter, ..Default::default() });
        let mut windows: Vec<(f32, f32, bool)> = Vec::new();
        match &unit.clip {
            Some((k, prev)) if *k == c.clip && c.t >= *prev => {
                if c.t > *prev {
                    windows.push((*prev, c.t, false));
                }
            }
            Some((k, prev)) if *k == c.clip && c.looped => {
                windows.push((*prev, c.dur, false));
                windows.push((0.0, c.t, true));
            }
            _ => windows.push((0.0, c.t, true)),
        }
        unit.clip = Some((c.clip.clone(), c.t));
        if windows.is_empty() {
            return;
        }
        // A registry unit entering a skill clip (mode S1..S4) plays its monsounds Skill column.
        if windows.iter().any(|w| w.2 && w.0 == 0.0) {
            if self.scope == VoiceScope::Bestiary {
                self.preview_reaction(c);
            } else if self.scope == VoiceScope::Gameplay
                && c.clip == "death"
                && c.id & d2r_render::map_cows::companions::FRIENDLY_BIT != 0
                && c.monstats.eq_ignore_ascii_case("irongolem")
                && let Some(row) = self.unit_row(Some(c.id), &c.monstats)
                && let Some(name) = row.death
            {
                // Friendly clips are visible here; the monster event reader only drains the world registry.
                let due = self.time + (row.death_delay as f64 / COUNTER_HZ - f64::from(c.t)).max(0.0);
                self.pending.push((due, Then::Place {
                    what: format!("unit {} {} DeathSound (DeaDelay {})", c.id, c.monstats, row.death_delay),
                    name,
                    emit: Some(Emit::Unit(c.id, c.world)),
                    gain: 1.0,
                    dedup: false,
                }));
            }
            if let Some(n) = c.clip.strip_prefix("skill").filter(|d| matches!(*d, "1" | "2" | "3" | "4")) {
                self.mode_skill_sound(Some(c.id), &c.monstats, &format!("S{n}"), &format!("unit {} {}", c.id, c.monstats), Some(c.world));
            }
        }
        let Some(tl) = self.mon_timeline(&c.hd_dir) else { return };
        // cost (PF2): the events are read from the shared timeline (an Arc held here), not cloned per unit and
        // tick; the same events in the same order.
        #[cfg(test)]
        let cloned_test: Vec<serde_json::Value>;
        let events: &[serde_json::Value] = match &tl["timelines"][c.clip.as_str()] {
            #[cfg(test)]
            v if v.is_object() && self.timeline_clone_test => {
                cloned_test = v["animationEvents"].as_array().cloned().unwrap_or_default(); // the old per-tick clone (A/B)
                &cloned_test
            }
            v if v.is_object() => v["animationEvents"].as_array().map(|a| a.as_slice()).unwrap_or(&[]),
            _ => {
                self.say_once(
                    &format!("montl {} {}", c.hd_dir, c.clip),
                    format!("906 sound {} clip {}: no timeline entry (its animation sounds silent; hurt/death voices come from monsounds)", c.hd_dir, c.clip),
                );
                return;
            }
        };
        for e in events {
            let ts = e["eventTimestamp"].as_f64().unwrap_or(-1.0) as f32;
            if !windows.iter().any(|&(a, b, incl)| (ts > a || (incl && ts >= a)) && ts <= b) {
                continue;
            }
            let param = |n: &str| e["eventParams"].as_array().into_iter().flatten().find(|p| p["parameterName"] == n).map(|p| p["value"].clone());
            if let Some(v) = param("volume").and_then(|v| v.as_i64()).filter(|v| *v != -1) {
                self.say_once(&format!("monvol {} {}", c.hd_dir, c.clip), format!("906 sound {} clip {}: event volume {v} (unit UNRESOLVED, selected volume kept)", c.hd_dir, c.clip));
            }
            let what = format!("unit {} {} {} {ts:.3}s", c.id, c.monstats, c.clip);
            match e["type"].as_str().unwrap_or("") {
                "PlaySoundById" => {
                    if let Some(id) = param("id").and_then(|v| v.as_str().map(str::to_owned)) {
                        self.play_with(&format!("{what} id"), &id, None, Some(Emit::Unit(c.id, c.world)), 1.0);
                    }
                }
                "PlaySoundByCategory" => {
                    let cat = param("category").and_then(|v| v.as_i64()).unwrap_or(-1);
                    self.cue(Some(c.id), &c.monstats, &c.clip, c.world, cat, &what);
                }
                _ => {}
            }
        }
    }

    /// Map HD cue categories to monsounds columns (1 footstep, 2 weapon, 3 attack voice).
    /// `id`: the registry unit (placed at it); None: the active avatar (Diablo; centred like the player's sounds).
    fn cue(&mut self, id: Option<u64>, monstats: &str, clip: &str, world: [f32; 3], cat: i64, what: &str) {
        let Some(r) = self.unit_row(id, monstats) else { return };
        let emit = id.map(|i| Emit::Unit(i, world));
        let idx = usize::from(clip == "attack2");
        match cat {
            1 => {
                let Some(f) = r.footstep.clone() else { return };
                if !self.admit(r.fs_prob) {
                    return;
                }
                // Assume monsounds `Footstep` supplies the base step id. Mode 15 (RN) uses the run
                // sound. The classic terrain adjustment is uncertain, so fall back to class 0.
                let base = self.bank.row_named(&f).map(|row| row.index);
                let surface = base.and_then(|b| self.surface(monstats, b, clip == "run", world));
                let classic = match (&surface, base) {
                    (None, Some(b)) if self.surface_classic => self.classic_step(monstats, b, clip == "run", world),
                    _ => None,
                };
                match (surface, classic) {
                    (Some(n), _) => {
                        self.play_with(&format!("{what} footstep surface (cat 1, base {f})"), &n, None, emit, 1.0);
                    }
                    (None, Some(n)) => {
                        self.play_with(&format!("{what} footstep classic (cat 1, base {f})"), &n, None, emit, 1.0);
                    }
                    (None, None) => {
                        self.say_once(
                            &format!("monfs {monstats}"),
                            format!("906 sound {} footstep: no HD surface step here; monsounds Footstep {f} played as written (no layer map here, or the classic step is off; FootstepLayer {:?})", monstats, r.footstep_layer),
                        );
                        self.play_with(&format!("{what} footstep (cat 1)"), &f, None, emit, 1.0);
                    }
                }
            }
            2 | 3 if !clip.starts_with("attack") => {
                self.say_once(&format!("moncat {cat} {clip}"), format!("906 sound {monstats} clip {clip}: category {cat} outside an attack clip (no monsounds column; silent)"));
            }
            2 => {
                let Some(w) = r.weapon[idx].clone() else { return };
                let vol = r.weapon_volume[idx];
                let gain = if vol > 0 { vol as f32 / 255.0 } else { 1.0 };
                self.play_with(&format!("{what} weapon (cat 2, Wea{}Vol {vol})", idx + 1), &w, None, emit, gain);
            }
            3 => {
                let Some(a) = r.attack[idx].clone() else { return };
                // Fade the neutral voice before starting the attack vocal.
                if let Some(v) = id.and_then(|i| self.units.get_mut(&i)).and_then(|u| u.neutral_voice.take()) {
                    if let Ok(mut m) = cost::lock(&self.mixer) {
                        m.stop(v);
                    }
                }
                if self.admit(r.attack_prob[idx]) {
                    self.play_with(&format!("{what} attack voice (cat 3, Att{}Prb {})", idx + 1, r.attack_prob[idx]), &a, None, emit, 1.0);
                }
            }
            k => self.say_once(&format!("moncat {k}"), format!("906 sound {monstats} sound category {k} not wired (silent)")),
        }
    }

    /// Outside towns, check eligible monster modes after the global delay. Require a quiet
    /// neutral channel, `NeuTime` since the last action and vocal, and an in-range unit.
    /// A one-in-fifteen draw starts a voice and sets the next delay to 30..90 ticks.
    /// Assume the sound generator runs this check on 25 Hz ticks and the distance limit
    /// is 3.5 times the falloff minimum.
    fn neutral(&mut self, clips: &[units::UnitClip], counter: u32) {
        if self.neutral_checked == Some(counter) {
            return;
        }
        self.neutral_checked = Some(counter);
        if counter < self.neutral_next {
            return;
        }
        if let Some(a) = &self.area {
            if NEUTRAL_EXCLUDED_LEVELS.contains(&a.level) {
                return;
            }
        }
        let Some(f) = self.falloffs.clone() else { return };
        for c in clips {
            // Modes NU / WL / RN and the two class exceptions (D2R_AUDIO_NEUTRAL=0: neutral / walk).
            if !music::neutral_mode(&c.clip, || self.neutral_base(&c.monstats)) {
                continue;
            }
            let Some(r) = self.unit_row(Some(c.id), &c.monstats) else { continue };
            let Some(name) = r.neutral.clone() else { continue };
            let Some(u) = self.units.get(&c.id) else { continue };
            let gap = r.neutral_time.max(0) as u32;
            if counter.saturating_sub(u.last_action) < gap || counter.saturating_sub(u.last_neutral) < gap {
                continue;
            }
            // Only the unit's own neutral voice holds it (D2R_AUDIO_NEUTRAL=0: any unit's ends the pass).
            match self.neutral_busy(c.id) {
                music::NeutralBusy::Free => {}
                music::NeutralBusy::Unit => continue,
                music::NeutralBusy::Pass => return,
            }
            let Ok(res) = self.bank.resolve(&name) else { continue };
            let falloff = self.bank.rows[res.base].falloff;
            let near = match (f.min_for(falloff), t::voice_matrix_hd(c.world, self.listener, &f, falloff, 0, 1)) {
                (Some(min), Ok((_, rel, _))) => d2r_audio::spatial::within_distance(rel, min),
                _ => false,
            };
            if !near {
                continue;
            }
            if self.sel.lcg.bounded(15) != 0 {
                continue;
            }
            let v = self.play_with(&format!("unit {} {} neutral (NeuTime {})", c.id, c.monstats, r.neutral_time), &name, None, Some(Emit::Unit(c.id, c.world)), 1.0);
            if let Some(u) = self.units.get_mut(&c.id) {
                u.last_neutral = counter;
                u.neutral_voice = v;
            }
            self.neutral_next = counter + self.sel.lcg.bounded(61) as u32 + 30;
            return;
        }
    }

    /// Resolve summoned monsters through monstats `MonSound` at cast start. Assume S1..S4
    /// play `Skill1`..`Skill4` on the first frame. Use HD timeline cues for footsteps, weapons
    /// and attacks, and `DeathSound` with `DeaDelay` at death. Hydra heads stay in place.
    /// `D2R_AUDIO_MONSTERS=0`: off.
    fn summons(&mut self) {
        use d2r_render::map_particles::castapi as api;
        let list = api::take_summon_events();
        if list.is_empty() {
            return;
        }
        if std::env::var("D2R_AUDIO_MONSTERS").is_ok_and(|v| v == "0") {
            self.say_once("summons off", "906 sound summoned monster sounds OFF (D2R_AUDIO_MONSTERS=0)".into());
            return;
        }
        let now = self.time;
        for s in list {
            let Some(r) = self.mon_row(&s.monstats) else { continue };
            let emit = Some(Emit::At(s.world));
            let tl = self.mon_timeline(&s.hd_dir);
            // `Flee` plays on FleeStarted, `Taunt` on Taunted; the other columns have no known trigger.
            let unw: Vec<&(String, String)> = r.unwired.iter().filter(|(c, _)| c != "Flee" && c != "Taunt").collect();
            if !unw.is_empty() {
                self.say_once(&format!("sumunw {}", s.monstats), format!("906 sound summon {} monsounds {}: {:?} not played (triggers not known: UNRESOLVED)", s.monstats, r.monsound, unw));
            }
            let mut plan: Vec<(f64, String, String, f32)> = Vec::new();
            for (k, (clip, start)) in s.clips.iter().enumerate() {
                let at = now + *start as f64;
                let until = s.clips.get(k + 1).map(|c| now + c.1 as f64);
                if let Some(n) = clip.strip_prefix("skill").and_then(|d| d.parse::<usize>().ok()).filter(|n| (1..=4).contains(n)) {
                    if let Some(name) = r.skill[n - 1].clone() {
                        plan.push((at, format!("summon {} mode S{n} Skill{n} (mode entry)", s.monstats), name, 1.0));
                    }
                }
                if clip == "death" {
                    if let Some(d) = r.death.clone() {
                        plan.push((at + r.death_delay as f64 / COUNTER_HZ, format!("summon {} DeathSound (DeaDelay {})", s.monstats, r.death_delay), d, 1.0));
                    }
                }
                let events: Vec<serde_json::Value> = tl.as_ref().and_then(|t| t["timelines"][clip.as_str()]["animationEvents"].as_array().cloned()).unwrap_or_default();
                for e in events {
                    let ts = e["eventTimestamp"].as_f64().unwrap_or(-1.0);
                    if ts < 0.0 || until.is_some_and(|u| at + ts >= u) {
                        continue;
                    }
                    let param = |n: &str| e["eventParams"].as_array().into_iter().flatten().find(|p| p["parameterName"] == n).map(|p| p["value"].clone());
                    let what = format!("summon {} {clip} {ts:.3}s", s.monstats);
                    let idx = usize::from(clip == "attack2");
                    match e["type"].as_str().unwrap_or("") {
                        "PlaySoundById" => {
                            if let Some(id) = param("id").and_then(|v| v.as_str().map(str::to_owned)) {
                                plan.push((at + ts, format!("{what} id"), id, 1.0));
                            }
                        }
                        "PlaySoundByCategory" => {
                            let cat = param("category").and_then(|v| v.as_i64()).unwrap_or(-1);
                            let (col, name, gain, prob) = match cat {
                                1 => ("Footstep", r.footstep.clone(), 1.0, r.fs_prob),
                                2 => ("Weapon", r.weapon[idx].clone(), if r.weapon_volume[idx] > 0 { r.weapon_volume[idx] as f32 / 255.0 } else { 1.0 }, 100),
                                3 => ("Attack", r.attack[idx].clone(), 1.0, r.attack_prob[idx]),
                                _ => ("?", None, 1.0, 0),
                            };
                            match name {
                                Some(n) if self.admit(prob) => plan.push((at + ts, format!("{what} cat {cat} ({col})"), n, gain)),
                                Some(_) => {}
                                None => self.say_once(
                                    &format!("sumcat {} {clip} {cat}", s.monstats),
                                    format!("906 sound summon {} {clip} category {cat} cue: monsounds {} has no {col} column value (silent, as the table says)", s.monstats, r.monsound),
                                ),
                            }
                        }
                        _ => {}
                    }
                }
            }
            println!(
                "906 sound summon {} (skill {}) at {:?}: clips {:?} -> {} sound(s): {}",
                s.monstats,
                s.skill,
                s.world,
                s.clips.iter().map(|(c, t)| format!("{c}@{t:.2}")).collect::<Vec<_>>(),
                plan.len(),
                plan.iter().map(|(t, _, n, _)| format!("{n}@{:.2}", t - now)).collect::<Vec<_>>().join(" ")
            );
            for (at, what, name, gain) in plan {
                self.pending.push((at, Then::Place { what, name, emit: emit.clone(), gain, dedup: false }));
            }
        }
    }

    /// Every TravelSound voice and every voice with a
    /// scheduled stop gets that stop now (its Fade Out, as at a lifecycle End); queued starts (cast dosound, travel,
    /// hit, monster, hurt) are dropped. Ambience, music, footsteps and UI sounds stay. Returns (stopped, dropped).
    fn reset(&mut self) -> (usize, usize) {
        let mut stop: Vec<u64> = self.travels.drain(..).filter_map(|t| t.voice).collect();
        let mut dropped = 0;
        for (_, th) in std::mem::take(&mut self.pending) {
            match th {
                Then::Stop { voice, .. } => stop.push(voice),
                _ => dropped += 1,
            }
        }
        stop.sort_unstable();
        stop.dedup();
        self.player_hurt = None;
        let stopped = cost::lock(&self.mixer).map_or(0, |mut m| stop.iter().filter(|&&v| {
            let p = m.playing(v);
            m.stop(v);
            p
        }).count());
        println!("906 sound reset key (AUTHORED test feature) frame {} t {:.3}s: {stopped} cast voice(s) stopped (Fade Out), {dropped} queued start(s) dropped", self.ticks, self.time);
        (stopped, dropped)
    }
    /// (TravelSound records, queued starts and stops) left (audit after the reset key).
    fn cast_voices(&self) -> (usize, usize) {
        (self.travels.len(), self.pending.len())
    }

    /// castapi lifecycle End events (collide: a unit hit ends a missile before its Range): each End
    /// releases that missile from its TravelSound record. Ends at Range coincide with the scheduled stop.
    /// Only records present before the batch may accept an End without a matching Spawn.
    fn missile_ends(&mut self, unbound_through: u64) {
        use d2r_render::map_particles::castapi as api;
        let now = self.time;
        for ev in api::take_missile_events() {
            if ev.kind == api::MissileEventKind::Spawn && !ev.missile.is_empty() {
                // The unit's live id joins the oldest record of its row that still lacks units.
                if let Some(t) = self.travels.iter_mut().find(|t| t.missile == ev.missile && !t.cancelled && t.table.is_none() && t.serials.len() < t.units) {
                    t.serials.push(ev.id);
                }
                continue;
            }
            if ev.kind != api::MissileEventKind::End || ev.missile.is_empty() {
                continue;
            }
            let eligible = |t: &Travel| t.missile == ev.missile && t.units > 0 && !t.cancelled && t.table.is_none();
            let matched = self.travels.iter().position(|t| eligible(t) && t.serials.contains(&ev.id));
            let Some(i) = matched.or_else(|| self.travels.iter().position(|t| {
                t.id <= unbound_through && eligible(t) && t.serials.len() < t.units
            })) else { continue };
            let travel = &mut self.travels[i];
            travel.serials.retain(|&id| id != ev.id);
            travel.units -= 1;
            if self.travels[i].units > 0 {
                continue;
            }
            match self.travels[i].voice {
                Some(v) => {
                    let t = self.travels.remove(i);
                    // The End is the voice's stop: its scheduled stop (the start life or the Range) is dropped.
                    self.pending.retain(|(_, th)| !matches!(th, Then::Stop { voice, travel, .. } if *voice == v && (travel.is_none() || *travel == Some(t.id))));
                    if self.travels.iter().any(|r| r.voice == Some(v)) {
                        continue; // Other units still hold the sound.
                    }
                    self.end(v, &t.what);
                    if !self.end_stops(Some(v), None) {
                        self.say_once(&format!("playout {}", t.what), format!("906 sound {} voice {v}: unit's lifecycle End {} -> the one-shot plays to its end (oneshot: a unit end stops only a looping row; later ends of this sound are not logged; D2R_AUDIO_ONESHOT_PLAYOUT=0 off)", t.what, ev.id));
                        continue;
                    }
                    let playing = cost::lock(&self.mixer).map(|mut m| {
                        let p = m.playing(v);
                        m.stop(v);
                        p
                    });
                    if playing.unwrap_or(false) {
                        if event_log() {
                            println!("906 sound stop frame {} t {now:.3}s {} voice {v} at the unit's lifecycle End {} at {:?} (Fade Out)", self.ticks, t.what, ev.id, ev.world); // Per-event line, gated like the perf ones
                        }
                    }
                }
                None => self.travels[i].cancelled = true,
            }
        }
    }

    /// live: apply the options rows Sound On, 3D Positional Sound and Sound Compressor when they changed.
    fn live(&mut self) {
        let (on, sp, comp) = (enabled(), spatial(), compressor());
        let Ok(mut m) = cost::lock(&self.mixer) else { return };
        if m.mute == on || m.bypass_compressors == comp {
            m.mute = !on;
            m.bypass_compressors = !comp;
            if self.ticks > 1 || !on || !comp {
                println!("906 sound live frame {}: Sound On {} (all voices {}), Sound Compressor {} (channel compressors {})", self.ticks, if on { "on" } else { "OFF" }, if on { "heard" } else { "silent, playing on" }, if comp { "on" } else { "OFF" }, if comp { "run" } else { "bypassed" });
            }
        }
        drop(m);
        self.compressor = comp;
        if self.spatial != sp {
            self.spatial = sp;
            println!(
                "906 sound live frame {}: 3D Positional Sound {} ({} {} playing positioned voices)",
                self.ticks,
                if sp { "on" } else { "OFF" },
                if sp { "panned and attenuated again:" } else { "centred at full level:" },
                self.placed.len()
            );
        }
    }

    /// gains: apply the Advanced audio sliders that changed (channel multipliers value / 100).
    fn gains(&mut self) {
        let Ok(mut m) = cost::lock(&self.mixer) else { return };
        for c in Category::ALL {
            let v = category_volume(c);
            let k = c.index();
            if self.categories[k] == v {
                continue;
            }
            let built: Vec<&str> = c.channels().iter().copied().filter(|ch| m.set_channel_multiplier(ch, v as f32 / 100.0)).collect();
            if self.categories[k] != 255 || v != 100 {
                println!(
                    "906 sound gains frame {}: Advanced {} {v} -> channels {} x {:.2} (value / 100 as the channel volume multiplier; buses built now: {})",
                    self.ticks,
                    c.name(),
                    c.channels().join(", "),
                    v as f32 / 100.0,
                    if built.is_empty() { "none yet, applied when built".to_string() } else { built.join(", ") }
                );
            }
            self.categories[k] = v;
        }
    }

    fn cancel_scope(&mut self, scope: VoiceScope) {
        if let Ok(mut m) = cost::lock(&self.mixer) {
            m.cancel_scope(scope);
            if let Some(loader) = &mut self.load {
                for requests in loader.waiting.values_mut() {
                    requests.retain(|w| m.pending(w.id));
                }
            }
        }
    }

    /// Refill streamed voices (level music, ambience beds) on the host's mixer.
    /// Off: `D2R_HOST_STREAM_PUMP=0`.
    fn host_pump(&mut self) {
        if !matches!(self.sink, Sink::Host) || env_off("D2R_HOST_STREAM_PUMP") {
            return;
        }
        if let Ok(mut m) = cost::lock(&self.mixer) {
            if let Err(e) = m.pump() {
                println!("906 sound host stream error {e}");
            }
        }
    }

    /// Run the HD map emitters and EnvEffect object loops on the connected host.
    /// Leaving the world (`in_world == false`) publishes an empty list so all emitter voices stop cleanly.
    /// Off: `D2R_HOST_EMITTERS=0`.
    fn host_emitters(&mut self, in_world: bool) {
        if !host_emitters_on() {
            return;
        }
        if !in_world {
            host_emitters_reset();
        }
        self.emitters_tick();
        self.object_loops_tick();
    }

    /// Connected client skill missile `TravelSound` and `HitSound` (Immolation Arrow 27, Lightning Fury 35,
    /// Fire Blast 251, etc.) driven directly from `castapi` life/hit/end events on the host mixer. Skills whose
    /// `TravelSound` is already played on the client net thread (Double Throw 140, War Cry 154) are skipped so they
    /// never double-play. Off: `D2R_HOST_MISSILE_AUDIO=0`.
    fn host_cast_missiles(&mut self, in_world: bool) {
        use d2r_render::map_particles::castapi as api;
        if env_off("D2R_HOST_MISSILE_AUDIO") || env_off("D2R_AUDIO_MISSILES") {
            return;
        }
        if !in_world {
            // stop every still-playing travel voice (including Loop=1 lightning/cold missile loops)
            // before dropping `self.travels` so leaving a world or changing acts never leaks a looping voice.
            if let Ok(mut m) = cost::lock(&self.mixer) {
                for t in &self.travels {
                    if let Some(v) = t.voice {
                        m.stop(v);
                    }
                }
            }
            self.pending.clear();
            self.travels.clear();
            self.missile_pos.clear();
            drop(api::take_life_events());
            drop(api::take_hit_events());
            drop(api::take_missile_events());
            return;
        }
        self.press_tick();
        let previous_travel = self.travel_seq;
        let lives = api::take_life_events();
        let hits = api::take_hit_events();
        let now = self.time;
        let mut voices: std::collections::HashSet<(String, i64)> = Default::default();
        let mut shared: HashMap<(String, i64), u64> = HashMap::new();
        let mut parents_cache: HashMap<u32, HashMap<String, Vec<String>>> = HashMap::new();
        for l in &lives {
            // Skip skills whose TravelSound is already explicitly queued on the client net thread
            // (Double Throw 140, War Cry 154) so they never double-play.
            // Lightning Strike 34, Fire Blast 251, Shock Web 256, and Blade Fury 266 now flow cleanly
            // through this unified 3D missile audio lane (compound + exact life_s stop_after, zero voice leaks!).
            if matches!(l.skill, 140 | 154) {
                continue;
            }
            let row = if l.missile.is_empty() { None } else { self.missile_row(&l.missile) };
            let travel = row.as_ref().and_then(|r| r.travel.clone());
            let at = now + l.after_cast_s.max(0.0) as f64;
            if let Some(travel) = travel {
                let key = (travel.clone(), (at * 25.0).round() as i64);
                if voices.insert(key.clone()) {
                    self.travel_seq += 1;
                    let id = self.travel_seq;
                    let what = format!("skill {} {} TravelSound", l.skill, l.missile);
                    self.travels.push(Travel { id, missile: l.missile.clone(), units: 1, voice: None, what: what.clone(), cancelled: false, table: None, anchor: l.world, serials: Vec::new() });
                    shared.insert(key, id);
                    let stop = self.travel_stop(l, row.as_ref());
                    self.pending.push((at, Then::Start { what, name: travel, stop_after: Some(stop), travel: Some(id) }));
                } else if let Some(t) = shared.get(&key).and_then(|id| self.travels.iter_mut().find(|t| t.id == *id)) {
                    t.units += 1;
                }
            }
            // Meteor `meteorcenter` (pCltDoFunc 9) plays its `missiles.txt` `ProgSound` (`sorceress_meteor_impact`)
            // once at impact when the `meteorexplode` cluster starts at `after_cast_s = impact_s`.
            if l.missile == "meteorexplode"
                && !env_off("D2R_AUDIO_PROGSOUND")
                && let Some(root_m) = self.skill_row(l.skill).and_then(|s| s.missile)
                && let Some(root_row) = self.missile_row(&root_m)
                && root_row.clt_do_func == 9
                && let Some(prog) = root_row.prog
                && voices.insert((prog.clone(), (at * 25.0).round() as i64))
            {
                let what = format!("skill {} {root_m} ProgSound", l.skill);
                self.pending.push((at, Then::Place { what, name: prog, emit: Some(Emit::At(l.world)), gain: 1.0, dedup: true }));
            }
            // Parent missile HitSound when an explosion/hit sub-missile spawns (e.g. immolationarrow -> immolationfire).
            let parents = parents_cache.entry(l.skill).or_insert_with(|| {
                self.skill_row(l.skill)
                    .and_then(|s| s.missile)
                    .map(|m| t::missile_chain(&self.missiles, &m).1)
                    .unwrap_or_default()
            });
            for parent in parents.get(&l.missile).cloned().unwrap_or_default() {
                let Some(hit) = self.missile_row(&parent).and_then(|r| r.hit) else { continue };
                if voices.insert((hit.clone(), (at * 25.0).round() as i64)) {
                    let what = format!("skill {} {parent} HitSound (creates {})", l.skill, l.missile);
                    if self.impact {
                        self.pending.push((at, Then::Impact { what, name: hit, emit: Some(Emit::At(l.world)), missile: parent.clone(), side: Side::Created }));
                    } else {
                        self.pending.push((at, Then::Start { what, name: hit, stop_after: None, travel: None }));
                    }
                }
            }
        }
        for h in hits {
            if let Some(name) = h.hit_sound {
                let at = now + h.after_cast_s.max(0.0) as f64;
                if self.impact || voices.insert((name.clone(), (at * 25.0).round() as i64)) {
                    let emit = Some(Emit::At(h.world));
                    let side = if h.wall { Side::Wall } else { Side::Contact };
                    self.pending.push((at, Then::Impact { what: format!("{} {} HitSound ({})", h.skill, h.missile, if h.wall { "wall" } else { "unit" }), name, emit, missile: h.missile.clone(), side }));
                }
            }
        }
        // A life and its Spawn (even its End) can arrive in one host tick. Bind the
        // serials after creating their records, before starting any due voices.
        self.missile_ends(previous_travel);
        self.run_due();
        self.travel_positions();
    }

    /// bug 3: the connected client's area sound, per frame: the level ambience bed and its
    /// events (including indoor `AudioEnvironmentOverrideComponent` boxes), level music, map emitters, EnvEffect
    /// loops, connected skill missile sounds, 3D voice placement updates (`place_update`), and stream pumping.
    /// The host owns the clock (`dt`); a connected game is never paused by a menu, so the paused Bestiary half
    /// does not hold these voices.
    ///
    /// `host_area_tick` polls `load` (so async ambience beds & ambient
    /// events leave `Source::Pending` once decoded) and pumps `self.mixer` (so streamed town music like
    /// `town1_hd.flac` / `town2_hd.flac` and streamed ambience beds keep decoding past `STREAM_AHEAD_S = 1s`).
    fn host_area_tick(&mut self, at: [f32; 3], dt: f32, level: Option<i64>) {
        self.host_area = Some(level);
        self.ticks += 1;
        self.time += f64::from(dt.max(0.0));
        self.listener = at;
        self.area_play = true;
        let scope = std::mem::replace(&mut self.scope, VoiceScope::Gameplay);
        self.poll_loads();
        while self.recent.front().is_some_and(|(_, t)| *t < self.time - 1.0) {
            self.recent.pop_front();
        }
        // While Bestiary Cinematic View is active (`self.cinematic.act`),
        // suspend gameplay level ambience so Rogue Encampment rain/wind never plays on top of Acts I–V Cinematic View
        // ambience; gameplay ambience resumes cleanly on the first frame after Bestiary closes.
        // Off switch: `D2R_CINEMATIC_MUTE_WORLD_AMBIENCE=0`.
        let mute_world_for_cinematic = self.cinematic.act.is_some()
            && std::env::var("D2R_CINEMATIC_MUTE_WORLD_AMBIENCE").map_or(true, |v| v.trim() != "0");
        if mute_world_for_cinematic {
            if self.area.take().is_some() {
                self.cancel_scope(VoiceScope::Gameplay);
                self.sched = AmbientSchedule::default();
            }
        } else {
            self.ambience(at);
        }
        self.music_tick(at);
        self.host_emitters(level.is_some());
        self.host_cast_missiles(level.is_some());
        self.host_unit_cues(level.is_some());
        self.place_update();
        self.scope = scope;
        self.area_play = false;
        if let Ok(mut m) = cost::lock(&self.mixer) {
            if let Err(e) = m.pump() {
                println!("906 sound host_area_tick stream error {e}");
            }
        }
    }

    /// Server units (monsters, town NPCs, hirelings) in the connected client: the HD timeline cues of their walk
    /// and run clips (category 1 footsteps through monsounds `Footstep` / `FsPrb`, and the clip's `PlaySoundById`
    /// foley such as `npc_leather_footstep_foley1`), positioned at the unit. Only locomotion: the attack, skill,
    /// get-hit and death voices of these units come from the server's mode packets, so their clips stay out of here.
    /// Client-side critters and shapeshift bodies (their own spawn keys) are skipped. A unit's position also feeds
    /// `unit_pos`, so its voices follow it. `D2R_AUDIO_HOST_UNIT_CUES=0`: off.
    fn host_unit_cues(&mut self, in_world: bool) {
        use d2r_render::map_external_units as ext;
        use d2r_render::world_host::ambient_critters::CRITTER_SPAWN;
        self.shape_events(in_world);
        if !in_world || env_off("D2R_AUDIO_HOST_UNIT_CUES") {
            self.units.retain(|id, _| ext::external_key(*id).is_none());
            self.unit_pos.retain(|id, _| ext::external_key(*id).is_none());
            return;
        }
        let snapshot: Vec<(u64, String, units::UnitMode, f32, [f32; 3])> = ext::render_units(|u, id, _| (id, u.monstats.clone(), u.mode, u.clip_t, u.pos))
            .into_iter()
            .filter(|(id, ..)| {
                ext::external_key(*id)
                    .and_then(d2r_render::world_frame::server_unit)
                    .is_some_and(|(_, spawn)| spawn < CRITTER_SPAWN)
            })
            .collect();
        let live: std::collections::HashSet<u64> = snapshot.iter().map(|s| s.0).collect();
        self.units.retain(|id, _| ext::external_key(*id).is_none() || live.contains(id));
        self.unit_pos.retain(|id, _| ext::external_key(*id).is_none() || live.contains(id));
        for (id, monstats, mode, clip_t, pos) in snapshot {
            self.unit_pos.insert(id, pos);
            let locomotion = matches!(mode, units::UnitMode::Walk | units::UnitMode::Run);
            let tl = if locomotion { self.hd_dir_of(&monstats).and_then(|d| self.mon_timeline(&d).map(|tl| (d, tl))) } else { None };
            let Some((hd_dir, tl)) = tl else {
                if let Some(u) = self.units.get_mut(&id) {
                    u.clip = None;
                }
                continue;
            };
            let clip = match mode {
                units::UnitMode::Run if tl["timelines"]["run"].is_object() => "run",
                _ => "walk",
            };
            let dur = tl["timelines"][clip]["duration"].as_f64().unwrap_or(0.0) as f32;
            if dur <= 1e-4 {
                continue;
            }
            let c = units::UnitClip { id, monstats, hd_dir, clip: clip.to_owned(), t: clip_t.max(0.0).rem_euclid(dur), dur, looped: true, world: pos };
            self.unit_timeline(&c);
        }
    }

    /// For a player in wolf or bear form, use the player's weapon hit class for category 2
    /// events on the form's clips. Footsteps and attack vocals remain unresolved and silent.
    fn shape_events(&mut self, in_world: bool) {
        use d2r_render::map_external_units as ext;
        if !in_world || self.world_paused {
            self.shape_clips.clear();
            return;
        }
        let shapes: Vec<(u64, u32, String, units::UnitMode, f32, [f32; 3])> = ext::render_units(|u, id, _| (id, u.monstats.clone(), u.mode, u.clip_t, u.pos))
            .into_iter()
            .filter_map(|(id, monstats, mode, t, pos)| {
                let (player, spawn) = ext::external_key(id).and_then(d2r_render::world_frame::server_unit)?;
                (spawn == d2r_render::shapeshift::SHAPE_SPAWN).then_some((id, player, monstats, mode, t, pos))
            })
            .collect();
        self.shape_clips.retain(|id, _| shapes.iter().any(|s| s.0 == *id));
        let local_id = HIT_CLASSES.lock().ok().and_then(|h| h.as_ref().and_then(|h| h.local_id));
        for (id, player, monstats, mode, t, pos) in shapes {
            let clip = mode.clip();
            let Some(hd_dir) = self.hd_dir_of(&monstats) else { continue };
            let Some(tl) = self.mon_timeline(&hd_dir) else { continue };
            let Some(events) = tl["timelines"][clip]["animationEvents"].as_array().cloned() else {
                self.shape_clips.insert(id, (clip.to_owned(), t));
                continue;
            };
            let windows = match self.shape_clips.get(&id) {
                Some((k, prev)) if k == clip && t >= *prev => {
                    if t > *prev { vec![(*prev, t, false)] } else { Vec::new() }
                }
                _ => vec![(0.0, t, true)],
            };
            self.shape_clips.insert(id, (clip.to_owned(), t));
            let peer = (local_id != Some(player)).then_some(player);
            let entity = format!("{hd_dir} (shape-shifted player {player})");
            for e in &events {
                let ts = e["eventTimestamp"].as_f64().unwrap_or(-1.0) as f32;
                let weapon = e["type"] == "PlaySoundByCategory"
                    && e["eventParams"].as_array().into_iter().flatten().any(|p| p["parameterName"] == "category" && p["value"] == 2);
                if weapon && windows.iter().any(|&(a, b, incl)| (ts > a || (incl && ts >= a)) && ts <= b) {
                    let hero = std::mem::replace(&mut self.hero, peer.is_none());
                    self.weapon_event(peer, &entity, clip, ts, &windows, pos);
                    self.hero = hero;
                }
            }
        }
    }

    fn pause_gameplay(&mut self, paused: bool) {
        if self.world_paused == paused {
            return;
        }
        self.world_paused = paused;
        // In the hosted connected client (`host`), opening the
        // Esc menu or Bestiary page does NOT pause live connected gameplay; cancelling `VoiceScope::Gameplay` and
        // wiping `self.area` killed town ambience whenever Bestiary was opened once in a session. Bestiary music
        // ducking (`set_music_ducked`) still runs normally.
        if hosted() {
            return;
        }
        // A scene may publish events after the last paused audio tick. Drop those at the edge too,
        // before the overlay releases the next frame's gameplay input.
        drop(units::take_unit_events(&mut self.unit_cursor));
        if self.host_area.is_none() {
            Self::discard_gameplay_cues();
        }
        if !paused {
            return;
        }
        self.cancel_diablo_intro();
        self.cancel_scope(VoiceScope::Gameplay);
        self.pending.clear();
        self.casts_now.clear();
        self.travels.clear();
        self.insts.clear();
        self.act.clear();
        self.pair.clear();
        self.mon_travels.clear();
        self.missile_pos.clear();
        self.placed.clear();
        self.recent.clear();
        self.player_hurt = None;
        self.area = None;
        self.stop_ambient_events();
        self.emitters.clear();
        self.emitters_gen = 0;
        self.oloops.clear();
        self.oloop_compound.clear();
    }

    fn discard_gameplay_cues() {
        use d2r_render::map_particles::castapi as api;
        drop(api::take_life_events());
        drop(api::take_missile_events());
        drop(api::take_hit_events());
        drop(api::take_summon_events());
        drop(api::state::shatter::take_audio_shatters());
        drop(d2r_render::map_monster_missile::take_audio_launches());
    }

    fn close_bestiary(&mut self) {
        self.cancel_scope(VoiceScope::Bestiary);
        if bestiary_skill_mixer_proof() && let Ok(mixer) = cost::lock(&self.mixer) {
            let voices = &self.preview.skill.voices;
            let remaining = voices.iter().filter(|&&id| mixer.playing(id) || mixer.pending(id)).count();
            println!("906 sound Bestiary skill mixer close frame={} tracked={} remaining={remaining}", self.ticks, voices.len());
        }
        self.preview = PreviewPlayback::default();
        self.units.remove(&crate::bestiary_view::PREVIEW_ID);
    }

    fn play_bestiary_block(&mut self, event: &str) -> Option<u64> {
        let files = d2r_assets::gamefiles::active();
        let pool = self.block_pool.get_or_insert_with(|| {
            let members = shield_block_pool(&self.bank, |path| {
                self.clips.contains_key(path) || files.map_or_else(|| (self.read)(path).is_ok(), |files| files.contains(path))
            });
            println!("906 sound Bestiary shield block pool: {} playable variants {:?}", members.len(),
                members.iter().map(|&index| &self.bank.rows[index].sound).collect::<Vec<_>>());
            members
        });
        if pool.is_empty() {
            return None;
        }
        let row = pool[self.block_selector.lcg.bounded(pool.len() as i64) as usize];
        let choice = self.block_selector.select_member(&self.bank.rows[row]);
        // A late decoded impact would land on the wrong frame. The short one-shot loads
        // synchronously on a cache miss and uses the ordinary preview mixer thereafter.
        self.play_choice(event, choice, None, None, 1.0, None, false)
    }

    /// Reconcile the visible preview before this tick can pump the mixer.
    fn bestiary_audio_frame(&mut self) -> Option<BestiarySoundFrame> {
        let frame = PREVIEW_UNIT.lock().ok().and_then(|unit| unit.clone());
        let key = frame.as_ref().map(|f| (f.serial, f.clip.monstats.clone(), f.clip.hd_dir.clone(), f.clip.clip.clone()));
        let changed = self.preview.unit != key;
        let selection_changed = self.preview.unit.as_ref().map(|u| u.0) != key.as_ref().map(|u| u.0);
        if let Ok(mut mixer) = cost::lock(&self.mixer) {
            self.preview.animation_voices.retain(|&id| {
                if selection_changed {
                    if bestiary_skill_mixer_proof() {
                        println!("906 sound Bestiary animation cancel voice={id} sample={}", mixer.clock);
                    }
                    mixer.stop(id);
                    false
                } else {
                    mixer.playing(id)
                }
            });
        }
        if changed {
            self.units.remove(&crate::bestiary_view::PREVIEW_ID);
            self.preview.delayed.clear();
            self.preview.block_event = None;
            self.preview.unit = key;
        }
        let block = frame.as_ref().and_then(|f| f.block);
        if (changed || self.preview.block_event != block) && let Ok(mut mixer) = cost::lock(&self.mixer) {
            self.preview.block_voices.retain(|&id| {
                if changed || block.is_none() {
                    mixer.stop(id);
                    false
                } else {
                    mixer.playing(id)
                }
            });
        }
        frame
    }

    /// Consume preview edges before polling the async file loader so a loop whose missile
    /// already contacted the stage cannot start when its file arrives on this tick.
    fn bestiary_skill_tick(&mut self) {
        let (revision, cues) = BESTIARY_AUDIO.lock().map(|mut ui| (ui.skill_revision, std::mem::take(&mut ui.skills))).unwrap_or_default();
        if !self.world_paused {
            return;
        }
        self.scope = VoiceScope::Bestiary;
        if self.preview.skill.revision != revision {
            if bestiary_skill_mixer_proof() {
                let sample = cost::lock(&self.mixer).ok().map(|m| m.clock);
                println!("906 sound Bestiary skill mixer frame={} revision {} -> {revision} sample={sample:?}", self.ticks, self.preview.skill.revision);
            }
            self.bestiary_skill_cue(BestiarySkillSound::CancelSkill);
            self.preview.skill = PreviewSkillVoices { revision, ..Default::default() };
        }
        if let Ok(mixer) = cost::lock(&self.mixer) {
            self.preview.skill.voices.retain(|id| mixer.playing(*id));
        }
        for cue in cues {
            self.bestiary_skill_cue(cue);
        }
        self.scope = VoiceScope::Gameplay;
    }

    // Mirror Nova::load's installed lifetime. The producer packs (cloud, tick) with
    // frames + 1 as the stride, independently of the order different clouds emit in.
    fn nova_stride(&mut self) -> Option<u64> {
        if let Some(stride) = self.preview.skill.nova_stride {
            return Some(stride);
        }
        let m = &self.missiles;
        let cloud = m.rows.iter().find(|r| m.get(r, "Missile") == "primepoisoncloud")?;
        let range = m.int(cloud, "Range");
        let delta = m.int(cloud, "SubStop").checked_sub(m.int(cloud, "SubStart"))?;
        let frames = if delta == 0 {
            range
        } else {
            let actor = self.preview.unit.as_ref()?.1.clone();
            let _ = self.mon_row(&actor); // populate the shared monster tables once
            let (ms, _) = self.mon_tables.as_ref()?.as_ref()?;
            let owner = ms.rows.iter().find(|r| ms.get(r, "Id") == actor)?;
            let rank = ms.int(owner, "Sk3lvl");
            if rank <= 0 { return None; }
            range.checked_add((rank - 1).checked_mul(delta)?)?
        };
        if frames <= 0 { return None; }
        let stride = u64::from(u32::try_from(frames).ok()?) + 1;
        self.preview.skill.nova_stride = Some(stride);
        Some(stride)
    }

    fn bestiary_skill_cue(&mut self, cue: BestiarySkillSound) {
        match cue {
            BestiarySkillSound::StartTravel { token, name, world } => {
                let poison = name == POISON_LOOP;
                let child = poison && token & PUFF_BIT != 0;
                if child {
                    let Some(stride) = self.nova_stride() else { return };
                    let packed = token & !PUFF_BIT;
                    let tick = packed % stride;
                    // EndTravel and CancelSkill remove the parent, including its watermark.
                    // Keep the record even when the mixer refused the parent's own voice.
                    let Some(last) = self.preview.skill.travel.get_mut(&(packed / stride))
                        .and_then(|cloud| cloud.puff_tick.as_mut()) else { return };
                    if tick <= *last { return; }
                    *last = tick;
                } else {
                    if self.preview.skill.last_token.is_some_and(|last| token <= last) {
                        return;
                    }
                    self.preview.skill.last_token = Some(token);
                }
                let voice = self.play("Bestiary skill audio travel", &name);
                self.preview.skill.travel.insert(token, SkillTravel {
                    voice, world, puff_tick: (poison && !child).then_some(0),
                });
                self.preview.skill.voices.extend(voice);
            }
            BestiarySkillSound::MoveTravel { token, world } => {
                if let Some(travel) = self.preview.skill.travel.get_mut(&token) {
                    travel.world = world;
                }
            }
            BestiarySkillSound::EndTravel { token } => {
                if let Some(travel) = self.preview.skill.travel.remove(&token)
                    && let Some(id) = travel.voice
                    && self.end_stops(Some(id), None)
                    && let Ok(mut mixer) = cost::lock(&self.mixer)
                {
                    mixer.stop(id);
                    println!("906 sound Bestiary skill audio contact token {token} at {:?}: stop voice {id}", travel.world);
                    if bestiary_skill_mixer_proof() {
                        println!("906 sound Bestiary skill mixer contact frame={} voice={id} pending={} joinable={} tail={}", self.ticks, mixer.pending(id), mixer.joinable(id), mixer.playing(id));
                    }
                }
            }
            BestiarySkillSound::OneShot { name, world: _ } => {
                let voice = self.play("Bestiary skill audio cue", &name);
                self.preview.skill.voices.extend(voice);
            }
            BestiarySkillSound::CancelSkill => {
                let skill = &mut self.preview.skill;
                skill.travel.clear();
                if let Ok(mut mixer) = cost::lock(&self.mixer) {
                    for id in skill.voices.drain() {
                        mixer.stop(id);
                        if bestiary_skill_mixer_proof() {
                            println!("906 sound Bestiary skill mixer cancel frame={} voice={id} pending={} joinable={} tail={}", self.ticks, mixer.pending(id), mixer.joinable(id), mixer.playing(id));
                        }
                    }
                }
            }
        }
    }

    fn bestiary_tick(&mut self, step: f64, frame: Option<&BestiarySoundFrame>) {
        let (open, audition) = BESTIARY_AUDIO.lock().map(|mut ui| (ui.open, ui.audition.take())).unwrap_or_default();
        if !self.world_paused || !open {
            return;
        }

        self.scope = VoiceScope::Bestiary;
        self.preview.time += step;
        if let Some(name) = audition {
            if let Some(previous) = self.preview.audition_voice.take()
                && let Ok(mut mixer) = cost::lock(&self.mixer)
            {
                mixer.cancel(previous);
            }
            self.preview.audition_voice = self.play("Bestiary audition", &name);
        }

        if let Some(frame) = frame {
            self.unit_timeline(&frame.clip);
            if self.preview.block_event != frame.block {
                self.preview.block_event = frame.block;
                if let Some(cycle) = frame.block
                    && let Some(id) = self.play_bestiary_block(&format!("Bestiary shield block {} cycle {cycle}", frame.clip.monstats))
                {
                    self.preview.block_voices.push(id);
                }
            }
        }
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.preview.delayed).into_iter()
            .partition(|(at, _)| *at <= self.preview.time);
        self.preview.delayed = later;
        for (_, name) in due {
            let voice = self.play("Bestiary animation reaction", &name);
            self.preview.animation_voices.extend(voice);
        }
        self.scope = VoiceScope::Gameplay;
    }

    /// The get-hit and death voices are linked from monsounds rather than from the HD timeline.
    /// A preview cycle supplies the mode entry and its own elapsed time for HitDelay / DeaDelay.
    fn preview_reaction(&mut self, c: &units::UnitClip) {
        if !matches!(c.clip.as_str(), "gethit" | "death") {
            return;
        }
        let Some(row) = self.unit_row(Some(c.id), &c.monstats) else { return };
        let (name, delay) = if c.clip == "death" { (row.death, row.death_delay) } else { (row.hit, row.hit_delay) };
        if let Some(name) = name {
            let at = self.preview.time + delay.max(0) as f64 / COUNTER_HZ - c.t as f64;
            self.preview.delayed.push((at, name));
        }
    }

    fn tick(&mut self, at: [f32; 3], dt: f32) {
        use cost as c;
        let wall_now = std::time::Instant::now();
        let tick_start = wall_now;
        let mut mark = wall_now;
        self.cost.begin_tick();
        let wall_dt = self.wall.replace(wall_now).map(|t| wall_now.duration_since(t).as_secs_f64());
        let step = dt.max(0.0) as f64;
        let paused = d2r_audio::music::paused();
        self.pause_gameplay(paused);
        let wanted = rec::audio_wanted();
        // Paused window frames give the game zero dt. Audio still has a frame/sample clock.
        let playback_step = if paused && step == 0.0 {
            if wanted == Some(true) {
                arg_value("--record-fps").and_then(|fps| fps.parse::<f64>().ok()).filter(|fps| *fps > 0.0)
                    .map_or(1.0 / 60.0, |fps| fps.recip())
            } else {
                wall_dt.unwrap_or_default()
            }
        } else {
            step
        };
        let hosted = hosted(); // The host owns its mixer's options and the level music
        if !hosted {
            self.live();
            self.gains();
        }
        mark = self.cost.add(c::S_OPTIONS, mark);
        self.ticks += 1;
        if !paused && self.host_area.is_none() {
            self.time += step;
        }
        self.listener = at;
        self.sync_cinematic_audio(cinematic::requested_act(paused));
        let preview_frame = paused.then(|| self.bestiary_audio_frame()).flatten();
        self.bestiary_skill_tick();
        mark = self.cost.add(c::S_CINEMATIC, mark);
        self.poll_loads(); // load: voices whose files arrived start before this tick's events
        self.preload(); // preload: queue the level's sounds that became known (no file work here)
        while self.recent.front().is_some_and(|(_, t)| *t < self.time - 1.0) {
            self.recent.pop_front();
        }
        mark = self.cost.add(c::S_LOADS, mark);
        self.monsters();
        mark = self.cost.add(c::S_MONSTERS, mark);
        let ui: Vec<String> = UI_SOUNDS.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
        self.scope = VoiceScope::Menu;
        for name in ui {
            self.play("ui sound (ui)", &name);
        }
        self.scope = VoiceScope::Gameplay;
        mark = self.cost.add(c::S_UI, mark);
        if paused {
            if self.host_area.is_none() {
                Self::discard_gameplay_cues();
            }
            mark = self.cost.add(c::S_PAUSED, mark);
        } else {
            mark = self.gameplay_tick(at, mark);
        }
        if !hosted {
            self.music_tick(at);
        }
        mark = self.cost.add(c::S_MUSIC, mark);
        self.bestiary_tick(playback_step, preview_frame.as_ref());
        mark = self.cost.add(c::S_BESTIARY, mark);
        self.cinematic_audio_tick(playback_step);
        mark = self.cost.add(c::S_CINEMATIC_MIX, mark);
        self.place_update();
        mark = self.cost.add(c::S_PLACE, mark);
        self.steam_check();
        mark = self.cost.add(c::S_STEAM_CHECK, mark);
        self.pump(wanted, playback_step, wall_dt);
        self.cost.add(c::S_PUMP, mark);
        if self.cost.on {
            let voices = cost::lock(&self.mixer).map(|m| m.active()).unwrap_or(0);
            if let Some(line) = self.cost.tick_done(tick_start, voices, self.ticks) {
                println!("{line}");
            }
        }
    }

    fn gameplay_tick(&mut self, at: [f32; 3], mark: std::time::Instant) -> std::time::Instant {
        use cost as c;
        self.press_tick();
        let mark = self.cost.add(c::S_PRESSURE, mark);
        self.missile_ends(self.travel_seq);
        let mark = self.cost.add(c::S_MISSILE_ENDS, mark);
        self.run_due();
        let mark = self.cost.add(c::S_DUE, mark);
        self.diablo_intro_tick();
        let mark = self.cost.add(c::S_INTRO, mark);
        if self.host_area.is_none() {
            self.ambience(at); // bug 3: a connected host ticks the area itself (host_area_tick)
        }
        let mark = self.cost.add(c::S_AMBIENCE, mark);
        self.emitters_tick(); // emitters: HD map AudioEmitterComponents
        let mark = self.cost.add(c::S_EMITTERS, mark);
        self.object_loops_tick(); // Object mode loops (bonfire brazier, torches)
        let mark = self.cost.add(c::S_OBJECT_LOOPS, mark);
        self.travel_positions();
        let mark = self.cost.add(c::S_TRAVEL_POS, mark);
        self.monster_travel(); // Monster missile TravelSound (path launches)
        let mark = self.cost.add(c::S_MONSTER_TRAVEL, mark);
        self.shatter_sounds(); // shatter: TravelSound of the ice shatter missiles (sorccold seam)
        self.cost.add(c::S_SHATTER, mark)
    }

    fn run_due(&mut self) {
        let now = self.time;
        let due: Vec<Then> = {
            let (ready, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending).into_iter().partition(|(at, _)| *at <= now);
            self.pending = keep;
            ready.into_iter().map(|(_, t)| t).collect()
        };
        for th in due {
            match th {
                Then::Start { what, name, stop_after, travel } => {
                    let rec = travel.and_then(|t| self.travels.iter().position(|r| r.id == t));
                    // A travel voice sounds at its missile (sounds.txt Tracking rows follow it).
                    let emit = rec.filter(|_| self.travel3d).map(|i| Emit::Missile(self.travels[i].id, self.missile_pos.get(&self.travels[i].id).copied().unwrap_or(self.travels[i].anchor)));
                    if rec.is_some_and(|i| self.travels[i].cancelled) && !self.end_stops(None, Some(&name)) {
                        // A short-lived unit can still share an active one-shot. It has
                        // already ended, so it must not acquire a stop or another owner.
                        if self.join(&name, now).is_none() {
                            self.play_with(&what, &name, None, emit, 1.0);
                        }
                        self.travels.retain(|r| Some(r.id) != travel);
                        continue;
                    }
                    if rec.is_some_and(|i| self.travels[i].cancelled) {
                        if event_log() {
                            println!("906 sound skip frame {} t {now:.3}s {what} {name}: its units ended before the start (lifecycle End)", self.ticks);
                        }
                        self.travels.retain(|r| Some(r.id) != travel);
                        continue;
                    }
                    if let Some(v) = rec.and_then(|_| self.join(&name, now)) {
                        self.say_once(&format!("join {what}"), format!("906 sound frame {} t {now:.3}s {what} {name}: joins the live voice {v} (compound: the row's Compound lets a unit join a live instance of its sound; later joins of this sound are not logged, the voice's end line counts them; D2R_AUDIO_COMPOUND=0 off)", self.ticks));
                        if let Some(after) = stop_after {
                            self.pending.push((now + after, Then::Stop { voice: v, what: format!("{what} {name}"), travel }));
                        }
                        if let Some(i) = rec {
                            self.travels[i].voice = Some(v);
                        }
                        continue;
                    }
                    if let Some(id) = self.play_with(&what, &name, None, emit, 1.0) {
                        if rec.is_some() {
                            self.instance(&name, id, now);
                        }
                        if let Some(after) = stop_after {
                            self.pending.push((now + after, Then::Stop { voice: id, what: format!("{what} {name}"), travel }));
                        }
                        if let Some(i) = rec {
                            self.travels[i].voice = Some(id);
                        }
                    } else {
                        self.travels.retain(|r| Some(r.id) != travel);
                    }
                }
                Then::Place { what, name, emit, gain, dedup } => {
                    if dedup && self.recent.iter().any(|(n, t)| *n == name && (now - *t).abs() < 1.0 / COUNTER_HZ) {
                        if event_log() {
                            println!("906 sound skip frame {} t {now:.3}s {what} {name}: the same sound started within one 25 Hz frame (one contact, two reports)", self.ticks);
                        }
                    } else {
                        self.play_with(&what, &name, None, emit, gain);
                    }
                }
                Then::Impact { what, name, emit, missile, side } => self.impact(now, what, name, emit, missile, side),
                Then::Hurt { what, name, emit } => {
                    self.player_hurt = self.play_with(&what, &name, None, emit, 1.0);
                }
                Then::Stop { voice, what, travel } => {
                    match travel {
                        Some(t) => self.travels.retain(|r| r.id != t),
                        None => self.travels.retain(|r| r.voice != Some(voice)),
                    }
                    if self.travels.iter().any(|r| r.voice == Some(voice)) {
                        continue;
                    }
                    self.end(voice, &what);
                    if !self.end_stops(Some(voice), None) {
                        self.say_once(&format!("playout {what}"), format!("906 sound {what} voice {voice}: the missile's end -> the one-shot plays to its end (oneshot: a unit end stops only a looping row; later ends of this sound are not logged; D2R_AUDIO_ONESHOT_PLAYOUT=0 off)"));
                        continue;
                    }
                    let playing = cost::lock(&self.mixer).map(|mut m| {
                        let p = m.playing(voice);
                        m.stop(voice);
                        p
                    });
                    if event_log() {
                        println!("906 sound stop frame {} t {now:.3}s {what} voice {voice} at the missile's end ({})", self.ticks, if playing.unwrap_or(false) { "Fade Out" } else { "already ended" });
                    }
                }
            }
        }
    }

    fn pump(&mut self, wanted: Option<bool>, step: f64, wall_dt: Option<f64>) {
        // One puller: offline (capture sink, or a recorder in fixed-step mode) pulls dt*rate frames
        // per tick; otherwise the device callback pulls and this thread only keeps streams fed.
        let capture = matches!(self.sink, Sink::Capture(..) | Sink::Pull);
        let mut m = match cost::lock(&self.mixer) {
            Ok(m) => m,
            Err(_) => return,
        };
        if !capture {
            m.held = wanted == Some(true);
        }
        // The recorder's LIVE clock is the wall clock (video: a hidden LIVE --record gave 2.67 s
        // of audio against 5.8 s of video when this pulled 1/60 s of sim time per 36 ms frame). So a
        // device-free pull follows the wall clock when the recorder runs LIVE (and on the Pull sink
        // before the recorder starts); OFFLINE (`--record-fps`) and a plain capture follow sim time.
        let live = wanted == Some(false) || (matches!(self.sink, Sink::Pull) && wanted.is_none());
        let pumped = if capture || wanted == Some(true) {
            let step = if live { wall_dt.unwrap_or(step) } else { step };
            let n = self.offline.frames_for(step, m.rate);
            m.pull(n).map(|_| ())
        } else {
            m.pump()
        };
        if let Err(e) = pumped {
            println!("906 sound stream error {e}");
        }
        match (wanted.is_some(), self.rec.is_some()) {
            (true, false) => {
                self.rec = Some(m.tap(REC_TAP_BLOCKS));
                println!("906 sound recorder tap open at sample {} ({} Hz, {})", m.clock, m.rate, if wanted == Some(true) { "offline fixed step" } else { "live device clock" });
            }
            (false, true) => {
                self.rec = None;
                println!("906 sound recorder tap closed at sample {} (tap drops {})", m.clock, m.stats.tap_dropped);
            }
            _ => {}
        }
        if let Some(rx) = &self.rec {
            for b in rx.try_iter() {
                if b.channels == 2 {
                    rec::push_audio(b.first_frame, &b.samples);
                } else {
                    let st: Vec<f32> = b.samples.chunks_exact(b.channels.max(1) as usize).flat_map(|f| [f[0], *f.get(1).unwrap_or(&f[0])]).collect();
                    rec::push_audio(b.first_frame, &st);
                }
            }
        }
        if let Sink::Capture(c, wav) = &mut self.sink {
            for b in wav.try_iter() {
                if let Err(e) = c.write(&b) {
                    println!("906 sound capture error {e}");
                }
            }
            while self.logged_seconds < c.seconds.len() {
                let (peak, rms) = c.seconds[self.logged_seconds];
                println!("906 sound capture second {} peak {peak:.4} rms {rms:.4} voices {} stats {:?}", self.logged_seconds, m.active(), m.stats);
                self.logged_seconds += 1;
            }
        }
        if self.ticks % 60 == 0 {
            let clips: usize = self.clips.values().map(|c| c.bytes()).sum();
            let frames = if let Sink::Capture(c, _) = &self.sink { c.frames } else { 0 };
            println!(
                "906 sound memory: {} one-shot clips {:.2} MB, streamed {:.2} MB, sample clock {}, capture frames {frames}, gap frames {}",
                self.clips.len(),
                clips as f64 / 1048576.0,
                m.resident_bytes() as f64 / 1048576.0,
                m.clock,
                if let Sink::Capture(c, _) = &self.sink { c.gap_frames } else { 0 }
            );
        }
    }
}

fn with(f: impl FnOnce(&mut Audio)) {
    AUDIO.with(|s| {
        let mut s = s.borrow_mut();
        // In `d2r-client realm`, Character Select opens MIXER_1,
        // Game 1 opens MIXER_2, Leave drops MIXER_2 + its WASAPI output, and Game 2 opens MIXER_3. Rebind the
        // hosted `Audio` whenever `HOST` switches to a different `Arc<Mutex<Mixer>>` so town music and
        // ambience never stay stranded on a dropped/unpulled mixer while item/waypoint sounds play on the live one.
        let host_mixer_changed = matches!(&*s, State::On(a) if matches!(a.sink, Sink::Host)
            && HOST.lock().ok().and_then(|h| h.0.then(|| h.1.as_ref().map(|m| !Arc::ptr_eq(&a.mixer, m)))).flatten().unwrap_or(false));
        if host_mixer_changed {
            println!("906 sound host mixer changed: rebinding hosted Audio to new live mixer");
            *s = State::Unstarted;
        }
        if matches!(*s, State::Unstarted) || (matches!(*s, State::Disabled) && enabled()) {
            *s = start();
        }
        if let State::On(a) = &mut *s {
            f(a);
        }
    });
}

/// Stop audio permanently on the main thread before process exit.
/// Why: `AUDIO` is a thread-local. Without this, its destructor runs inside ExitProcess, after
/// Windows has already ended every other thread. The device stream (cpal 0.18.2
/// `wasapi::Stream::drop`) then joins its dead WASAPI thread, std panics ("threads should not
/// terminate unexpectedly"), the second panic hits destroyed TLS (AccessError), and the process
/// aborts with 0xC0000409 instead of the viewer's exit code.
pub fn shutdown() {
    let _ = AUDIO.try_with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        if let State::On(a) = std::mem::replace(&mut *s, State::Off) {
            let device = matches!(a.sink, Sink::Device(_));
            drop(a);
            if device {
                println!("906 sound device stream stopped before exit (its thread joined while alive)");
            }
        }
    });
}

#[cfg(test)]
mod exit_tests {
    #[test]
    fn shutdown_leaves_sound_off_for_good() {
        super::shutdown();
        super::AUDIO.with(|s| assert!(matches!(*s.borrow(), super::State::Off)));
        // A tick after shutdown must not start the sound again (no device opened at exit).
        super::with(|_| panic!("sound started after shutdown"));
        super::shutdown(); // idempotent
    }
}

/// Declares the mix to the recorder before a `--record` session starts (record adds the audio
/// track only when the source is declared at session start). Thread-agnostic and idempotent: it
/// only probes the rate the mixer will run at; the mixer itself starts on the first tick.
#[allow(dead_code)] // called by the record hook before start_if_asked
pub fn declare() {
    let rate = match kind() {
        Ok(Kind::Capture(_) | Kind::Pull) => CAPTURE_RATE,
        Ok(Kind::Device) => match d2r_audio::mix::Output::probe() {
            Ok((_, config, _)) => config.sample_rate,
            Err(e) => {
                println!("906 sound declare: no device ({e})");
                return;
            }
        },
        Ok(Kind::Host(mixer)) => match mixer.lock() {
            Ok(m) => m.rate,
            Err(_) => return,
        },
        Err(_) => return,
    };
    rec::audio_source(rate, 2);
}

/// Keep prepared window `key`'s terrain layer
/// map for the surface footstep (u5 of its terrain ring t36). The biome is the one its composite
/// used (generated window producer rule), else act1_outdoors (pinned region-5 windows).
/// `D2R_AUDIO=0` or `D2R_AUDIO_SURFACE=0`: nothing is kept.
pub fn note_window_layers(key: &str, bounds: [f32; 4], src: &d2r_map::renderer_prep::RendererPrepared) {
    if let Some(stage) = prepare_window_layers(key, bounds, src) {
        admit_window_layers(key, stage);
    }
}

pub struct PreparedWindowLayers {
    map: Result<footstep::LayerMap, String>,
    why: &'static str,
    decode_ms: f64,
}

pub fn prepare_window_layers(key: &str, bounds: [f32; 4], src: &d2r_map::renderer_prep::RendererPrepared) -> Option<PreparedWindowLayers> {
    if !enabled() || std::env::var("D2R_AUDIO_SURFACE").is_ok_and(|x| x == "0") {
        return None;
    }
    let t = std::time::Instant::now();
    let (biome, why) = match crate::generated::window_biome(key) {
        Some(b) => (b, "window producer rule"),
        None => (footstep::BASE_BIOME.to_owned(), "no runtime producer window: act1_outdoors"),
    };
    let map = footstep::decode_window(bounds, biome, src);
    Some(PreparedWindowLayers { map, why, decode_ms: t.elapsed().as_secs_f64() * 1e3 })
}

pub fn admit_window_layers(key: &str, stage: PreparedWindowLayers) {
    let PreparedWindowLayers { map, why, decode_ms } = stage;
    match map {
        Ok(map) => {
            let (bounds, biome) = (map.bounds, map.biome.clone());
            let (runs, bytes) = footstep::admit_window(key, map);
            let (n, all) = footstep::stats();
            println!(
                "906 sound footstep layers window {key} bounds {bounds:?} biome {biome} ({why}): {runs} runs, {:.1} KiB in {decode_ms:.0} ms; {n} windows {:.2} MiB",
                bytes as f64 / 1024.0,
                all as f64 / (1u64 << 20) as f64
            );
        }
        Err(e) => println!("906 sound footstep layers window {key}: {e} (its surface steps silent)"),
    }
}

/// Drop its
/// footstep layer map.
pub fn forget_window_layers(key: &str) {
    if let Some(b) = footstep::remove(key) {
        let (n, all) = footstep::stats();
        println!("906 sound footstep layers window {key} dropped ({:.1} KiB); {n} windows {:.2} MiB", b as f64 / 1024.0, all as f64 / (1u64 << 20) as f64);
    }
}

/// The viewer calls this at the accepted switch boundary, before another frame or audio tick.
pub(crate) fn avatar_changed(avatar: AvatarId) {
    AUDIO.with(|state| {
        if let State::On(audio) = &mut *state.borrow_mut() {
            audio.diablo_appears(avatar, d2r_render::camera::shake::diablo_appears_delay_ms());
        }
    });
}

/// After the actor advanced this tick (scene `set_player`): animation sound events of the
/// active avatar's drawn clip (footsteps).
pub fn steps(avatars: &Avatars) {
    with(|a| a.steps(avatars, None));
}

/// Call this instead of [`steps`] with the run clip, time and length to keep footsteps
/// on the running clock during an upper-body cast.
#[allow(dead_code)]
pub fn steps_layer(avatars: &Avatars, layer: Option<(String, f32, f32)>) {
    with(|a| a.steps(avatars, layer));
}

/// The class timelines of a player entity. The installed hero entities sit at the player root
/// (`data/hd/character/player/druid.json`) and their clips in the class folder
/// (`data/hd/character/player/druid/animation/combined.timelines`).
fn player_timeline_path(entity_path: &str) -> Option<String> {
    let stem = entity_path.strip_suffix(".json").unwrap_or(entity_path);
    let (dir, class) = stem.rsplit_once('/')?;
    if class.is_empty() {
        return None;
    }
    // A class folder entity (`.../druid/druid.json`) names the same folder.
    let folder = if dir.rsplit('/').next().is_some_and(|d| d.eq_ignore_ascii_case(class)) { dir.to_owned() } else { format!("{dir}/{class}") };
    Some(format!("{folder}/animation/combined.timelines"))
}

#[cfg(test)]
mod player_timeline_tests {
    use super::player_timeline_path;

    #[test]
    fn hero_entities_resolve_their_class_folder() {
        let p = |e: &str| player_timeline_path(e);
        assert_eq!(p("data/hd/character/player/druid.json").as_deref(), Some("data/hd/character/player/druid/animation/combined.timelines"));
        assert_eq!(p("data/hd/character/player/sorceress.json").as_deref(), Some(super::cast::SORC_TIMELINES));
        assert_eq!(p("data/hd/character/player/druid/druid.json").as_deref(), Some("data/hd/character/player/druid/animation/combined.timelines"));
        assert_eq!(p(""), None);
    }

    /// The installed Druid timelines carry the clips the connected Druid draws (shape-shift and cast).
    #[test]
    fn installed_druid_timelines_have_the_drawn_clips() {
        let game = d2r_assets::gamefiles::require();
        let path = player_timeline_path("data/hd/character/player/druid.json").unwrap();
        let bytes = game.read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(&bytes);
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let clips = v["timelines"].as_object().unwrap_or_else(|| panic!("{path}: no timelines"));
        let drawn: Vec<_> = ["hth_transformation", "1hs_skill1", "1hs_neutral", "1hs_run"].into_iter().filter(|c| clips.contains_key(*c)).collect();
        println!("TIMELINES {path}: {} clips, drawn clips present {drawn:?}", clips.len());
        assert!(!drawn.is_empty(), "{path}: none of the drawn clips");
    }
}

/// UI sounds requested since the last tick (sounds.txt names), bounded.
static UI_SOUNDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
const UI_SOUNDS_MAX: usize = 32;

#[derive(Clone)]
pub struct BestiarySoundFrame {
    pub serial: u64,
    pub clip: units::UnitClip,
    /// The visible shield-block cycle, on the same clock as the drawn pose.
    pub block: Option<u64>,
}

/// Bestiary renderer seam: the drawn clip and its local animation time. None means nothing is drawn.
pub static PREVIEW_UNIT: Mutex<Option<BestiarySoundFrame>> = Mutex::new(None);

struct BestiaryRequests {
    open: bool,
    serial: u64,
    audition: Option<String>,
    skill_selection: Option<u64>,
    skill_revision: u64,
    nova_puffs: bool,
    skills: Vec<BestiarySkillSound>,
}

static BESTIARY_AUDIO: Mutex<BestiaryRequests> = Mutex::new(BestiaryRequests { open: false, serial: 0, audition: None, skill_selection: None, skill_revision: 0, nova_puffs: false, skills: Vec::new() });

/// UI main-thread seam, before gameplay input and before audition requests for the current frame.
pub fn overlay_audio(paused: bool, bestiary_open: bool, bestiary_serial: u64) {
    let open = paused && bestiary_open;
    let (changed, open_changed) = BESTIARY_AUDIO.lock().map(|mut ui| {
        let open_changed = ui.open != open;
        let changed = open_changed || ui.serial != bestiary_serial;
        if changed {
            ui.open = open;
            ui.serial = bestiary_serial;
            ui.audition = None;
            ui.skill_selection = None;
            ui.skill_revision = ui.skill_revision.wrapping_add(1);
            ui.nova_puffs = false;
            ui.skills.clear();
        }
        (changed, open_changed)
    }).unwrap_or_default();
    if changed {
        if let Ok(mut clip) = PREVIEW_UNIT.lock() {
            *clip = None;
        }
    }
    if open_changed && !open {
        cinematic_scene(None);
    }
    AUDIO.with(|state| {
        if let State::On(a) = &mut *state.borrow_mut() {
            if open_changed {
                if open {
                    bestiary_volume::apply(a, bestiary_volumes());
                } else {
                    a.sync_cinematic_audio(None);
                }
                if let Ok(mut mixer) = a.mixer.lock() {
                    mixer.set_music_ducked(open);
                    let (sample, rate) = (mixer.clock, mixer.rate);
                    drop(mixer);
                    println!("906 Bestiary music fade open={open} sample={sample} rate={rate}");
                }
            }
            a.pause_gameplay(paused);
            if changed {
                a.close_bestiary();
            }
        }
    });
}

/// A Sounds dropdown audition uses the original sound row and the current Bestiary lifetime.
pub fn bestiary_audition(name: &str) {
    if let Ok(mut ui) = BESTIARY_AUDIO.lock() {
        if ui.open {
            ui.audition = Some(name.to_owned());
        }
    }
}

/// Bestiary skill audio uses a centered listener. Positions are the isolated stage positions.
/// Travel tokens increase within each selection, except Nova puff ticks which increase per cloud.
pub enum BestiarySkillSound {
    StartTravel { token: u64, name: String, world: [f32; 3] },
    MoveTravel { token: u64, world: [f32; 3] },
    EndTravel { token: u64 },
    OneShot { name: String, world: [f32; 3] },
    CancelSkill,
}

fn bestiary_skill_mixer_proof() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("D2R_BESTIARY_SKILL_AUDIO_PROOF").as_deref() == Ok("1"))
}

/// Publish the visible skill selection before queuing its cues. This serial belongs to View;
/// the overlay's separate page epoch still controls entry and exit. A stage restart can publish
/// None and the same selection before the mixer ticks. The revision preserves that cancellation.
pub fn bestiary_skill_frame(selection: Option<u64>) {
    if let Ok(mut ui) = BESTIARY_AUDIO.lock()
        && ui.open && ui.skill_selection != selection
    {
        ui.skill_selection = selection;
        ui.skill_revision = ui.skill_revision.wrapping_add(1);
        ui.nova_puffs = false;
        ui.skills.clear();
    }
}

// A single late presentation can cross every callback of a group. Budget both edges
// of 16 parents and at most one child per parent per installed tick, plus normal moves.
const NOVA_QUEUE_MAX: usize = UI_SOUNDS_MAX + 2 * 16 * (1 + 114);

pub fn bestiary_skill_sound(serial: u64, cue: BestiarySkillSound) {
    use BestiarySkillSound as Cue;
    if let Ok(mut ui) = BESTIARY_AUDIO.lock()
        && ui.open && ui.skill_selection == Some(serial)
    {
        if matches!(cue, Cue::CancelSkill) {
            ui.nova_puffs = false;
            ui.skills.clear();
        }
        let poison_start = matches!(&cue, Cue::StartTravel { name, .. } if name == POISON_LOOP);
        if poison_start && matches!(cue, Cue::StartTravel { token, .. } if token & PUFF_BIT != 0) {
            ui.nova_puffs = true;
        }
        let edge = ui.nova_puffs && (poison_start || matches!(cue, Cue::EndTravel { .. }));
        if let Cue::MoveTravel { token, world } = cue
            && let Some(at) = ui.skills.iter_mut().rev().find(|e| matches!(e, Cue::MoveTravel { token: t, .. } if *t == token))
        {
            *at = Cue::MoveTravel { token, world };
        } else if ui.skills.len() < UI_SOUNDS_MAX || (edge && ui.skills.len() < NOVA_QUEUE_MAX) {
            ui.skills.push(cue);
        } else if edge {
            // Never strand a loop by dropping just its stop if the audio tick stalls.
            println!("906 Bestiary poison audio serial={serial} queue full, cancelling {} requests", ui.skills.len() + 1);
            ui.nova_puffs = false;
            ui.skills.clear();
            ui.skills.push(Cue::CancelSkill);
        }
    }
}

/// Ordinary overlay sounds keep the row's channel, volume and pitch. `D2R_AUDIO_UI=0` disables them.
/// The recording start and stop cue plays the installed UI sound
/// `cursor_lobby_gem_hd` (sounds.txt row, its channel and volume, the Sound option) on the playback device only.
/// The mixer adds it after the recorder tap (`Mixer::monitor_cue`), so no recording contains it: not the one
/// it starts or stops, not a rapid start / stop, not a later session. Nothing else changes. Main thread (the
/// caller owns the key).
pub fn recording_toggle_cue() {
    if !enabled() {
        return;
    }
    with(|a| a.recording_cue());
}

/// The sounds.txt row of the recording cue.
const RECORDING_CUE: &str = "cursor_lobby_gem_hd";

impl Audio {
    fn recording_cue(&mut self) {
        let event = "recording cue (reccue)";
        let c = match self.sel.select(&self.bank, RECORDING_CUE) {
            Ok(c) => c,
            Err(e) => {
                println!("906 sound {event} {RECORDING_CUE}: {e} (silent)");
                return;
            }
        };
        let row = self.bank.rows[c.row].clone();
        let gain = match self.bank.channel_gain(&row.channel) {
            Ok((g, _)) => g * c.volume as f64 / 255.0,
            Err(e) => {
                println!("906 sound {event} {} : {e} (silent)", row.sound);
                return;
            }
        };
        let clip = match row.paths().into_iter().find_map(|p| self.clips.get(&p).cloned()) {
            Some(clip) => clip,
            None => match self.load_now(event, RECORDING_CUE, &row) {
                Some((_, Source::Clip(clip))) => clip,
                Some(_) => {
                    println!("906 sound {event} {}: a streamed row cannot be a device-only cue (silent)", row.sound);
                    return;
                }
                None => return,
            },
        };
        let bus = self.bus_for(&row.channel);
        if let Ok(mut m) = cost::lock(&self.mixer) {
            m.monitor_cue(clip.clone(), gain as f32, c.pitch_percent, bus);
        }
        self.say_once(
            "reccue",
            format!(
                "906 sound {event}: {} -> {} file {} channel {} gain {gain:.4} on the playback device only (added after the recorder tap: never in recorded audio; later cues are not logged)",
                c.chain.join(" -> "),
                row.sound,
                clip.path,
                row.channel
            ),
        );
    }
}

pub fn ui_sound(name: &str) {
    if !enabled() || std::env::var("D2R_AUDIO_UI").is_ok_and(|v| v == "0") {
        return;
    }
    if let Ok(mut q) = UI_SOUNDS.lock() {
        if q.len() < UI_SOUNDS_MAX {
            q.push(name.to_owned());
        } else {
            println!("906 sound ui sound {name}: dropped ({UI_SOUNDS_MAX} requests since the last sound tick)");
        }
    }
}

/// emitters: one HD map `AudioEmitterComponent` of a resident piece, in viewer HD world coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct MapEmitter {
    /// `<piece>:<entity index>:<component index>`: stable while the piece stays resident.
    pub key: String,
    pub audio_id: String,
    /// Lower and upper bounds of `randomDelay`, in ascending order.
    pub delay: [f32; 2],
    pub force_no_random: bool,
    pub position: [f32; 3],
}

/// emitters state of one emitter on the sound thread.
struct Emitter {
    e: MapEmitter,
    /// Scheduled start in sound seconds, or `None` when unscheduled.
    deadline: Option<f64>,
    voice: Option<u64>,
    /// Player-relative audio-plane distance (px) of this tick.
    dist: f32,
    /// pool: the emitter pool slot of the voice.
    slot: Option<usize>,
    /// Cached rejection distance; `Some(None)` means the row never sounds.
    reject_px: Option<Option<f32>>,
}

fn emitter_far(emitter: [f32; 3], listener: [f32; 3], reject_px: f32) -> bool {
    t::relative_plane_hd(emitter, listener).is_ok_and(|[x, y, z]| (x * x + y * y + z * z).sqrt() > reject_px)
}

/// Rank emitters by sounds.txt `Priority`, minimum falloff distance in pixels and
/// `Volume Max` scaled by the channel chain.
#[derive(Clone, Debug, PartialEq)]
struct PoolRow {
    priority: i64,
    min: f32,
    volume: f32,
    channel: String,
}

/// Number of dedicated emitter slots.
const EMITTER_SLOTS: usize = 12;

/// Emitter loudness after applying the channel gain and distance attenuation is
/// volume x attenuation / 255, attenuation 1 within the minimum, else min / ((d - min) x rolloff + min).
fn pool_loud(r: &PoolRow, d: f32, rolloff: f32) -> f32 {
    let att = if d <= r.min || d <= 0.0 {
        1.0
    } else if rolloff == 1.0 {
        r.min / d
    } else {
        r.min / ((d - r.min) * rolloff + r.min)
    };
    r.volume * att / 255.0
}

/// A playing `b` gives way to `a` if `b` is quieter than 0.5 and either `a` is at least 0.2
/// louder, or (`flag`, or `b` quieter than 0.1) and `a` has the higher `Priority` (equal: `a` is louder).
fn pool_beats(a: &PoolRow, da: f32, b: &PoolRow, db: f32, flag: bool, rolloff: f32) -> bool {
    let (la, lb) = (pool_loud(a, da, rolloff), pool_loud(b, db, rolloff));
    lb < 0.5 && (((la - lb).abs() >= 0.2 && la > lb) || ((flag || lb < 0.1) && if a.priority != b.priority { a.priority > b.priority } else { la > lb }))
}

/// Take the first free slot. Otherwise compare candidates in slot order, replacing the
/// current pick with each voice it beats. Return `None` if the new sound loses.
fn pool_pick(slots: &[Option<(PoolRow, f32)>], new: &PoolRow, d: f32, rolloff: f32) -> Option<usize> {
    let (mut pick, mut pr, mut pd) = (None, new.clone(), d);
    for (i, s) in slots.iter().enumerate() {
        let Some((r, sd)) = s else { return Some(i) };
        if pool_beats(&pr, pd, r, *sd, pick.is_some(), rolloff) {
            (pick, pr, pd) = (Some(i), r.clone(), *sd);
        }
    }
    pick
}

/// One monster missile TravelSound voice and its flight (path `Launch`).
struct MonTravel {
    /// The voice's missile position id (`MON_TRAVEL_BIT` | flight serial).
    id: u64,
    voice: Option<u64>,
    origin: [f32; 3],
    dir: [f32; 3],
    speed: f32,
    life_s: f32,
    /// Sound time of the start.
    start: f64,
    shared: Arc<d2r_render::map_monster_missile::FlightShared>,
    looped: bool,
}

/// Id space of monster flights among the travel3d missile positions (castapi ids stay below).
const MON_TRAVEL_BIT: u64 = 1 << 62;

/// HOST POLICY: retry of a start that the emitter pool (or a missing file) refused.
const EMITTER_RETRY_S: f64 = 1.0;
/// pool: mixer priority of emitter voices: outside the 2D / 3D voice caps (their own pool decides).
const EMITTER_PRIORITY: i64 = d2r_audio::mix::PRIORITY_EMITTER_POOL;
/// Viewer seed for drawing emitter deadlines.
const EMITTER_SEED: u32 = 0x1258_0001;

/// emitters: the published emitter list (generation, list), read by the sound tick.
static EMITTERS: Mutex<Option<(u64, Arc<Vec<MapEmitter>>)>> = Mutex::new(None);
/// emitters: frame-thread cache, emitters per resident piece.
static EMITTER_PIECES: Mutex<Option<std::collections::BTreeMap<i64, Vec<MapEmitter>>>> = Mutex::new(None);
/// emitters: the plan's preset-object emitters (the Rogue bonfire, Charsi's forge), built once per plan.
static EMITTER_OBJECTS: Mutex<Option<Vec<MapEmitter>>> = Mutex::new(None);

/// indoor-sound / ord19: one placed HD `AudioEnvironmentOverrideComponent` box in viewer world coordinates,
/// with exact oriented local-space containment (OBB) and volume-priority selection when boxes nest.
#[derive(Clone, Debug)]
struct EnvOverrideBox {
    env_handle: String,
    world_min: [f32; 3],
    world_max: [f32; 3],
    local_min: [f32; 3],
    local_max: [f32; 3],
    /// Inverse of the entity's affine world matrix (3x3 linear inverse + translation), or None for axis-aligned AABB.
    inv_linear: Option<[[f32; 3]; 3]>,
    origin: [f32; 3],
    volume: f32,
}

impl EnvOverrideBox {
    #[cfg(test)]
    fn aabb(env_handle: impl Into<String>, min: [f32; 3], max: [f32; 3]) -> Self {
        let world_min = [min[0].min(max[0]), min[1].min(max[1]), min[2].min(max[2])];
        let world_max = [min[0].max(max[0]), min[1].max(max[1]), min[2].max(max[2])];
        let volume = ((world_max[0] - world_min[0]).max(0.01)
            * (world_max[1] - world_min[1]).max(0.01)
            * (world_max[2] - world_min[2]).max(0.01))
            .max(0.0);
        Self {
            env_handle: env_handle.into(),
            world_min,
            world_max,
            local_min: world_min,
            local_max: world_max,
            inv_linear: None,
            origin: [0.0; 3],
            volume,
        }
    }

    fn contains(&self, at: [f32; 3]) -> bool {
        if at[0] < self.world_min[0]
            || at[0] > self.world_max[0]
            || at[2] < self.world_min[2]
            || at[2] > self.world_max[2]
            || at[1] < self.world_min[1] - 5.0
            || at[1] > self.world_max[1] + 5.0
        {
            return false;
        }
        let Some(inv) = self.inv_linear else {
            return true;
        };
        let dx = at[0] - self.origin[0];
        let dy = at[1] - self.origin[1];
        let dz = at[2] - self.origin[2];
        let lx = dx * inv[0][0] + dy * inv[1][0] + dz * inv[2][0];
        let ly = dx * inv[0][1] + dy * inv[1][1] + dz * inv[2][1];
        let lz = dx * inv[0][2] + dy * inv[1][2] + dz * inv[2][2];
        lx >= self.local_min[0]
            && lx <= self.local_max[0]
            && lz >= self.local_min[2]
            && lz <= self.local_max[2]
            && ly >= self.local_min[1] - 5.0
            && ly <= self.local_max[1] + 5.0
    }
}

fn invert_3x3_row_major(m: [[f64; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let a = m[0][0];
    let b = m[0][1];
    let c = m[0][2];
    let d = m[1][0];
    let e = m[1][1];
    let f = m[1][2];
    let g = m[2][0];
    let h = m[2][1];
    let i = m[2][2];
    let c00 = e * i - f * h;
    let c01 = -(d * i - f * g);
    let c02 = d * h - e * g;
    let det = a * c00 + b * c01 + c * c02;
    if det.abs() < 1e-9 {
        return None;
    }
    let inv_det = 1.0 / det;
    let c10 = -(b * i - c * h);
    let c11 = a * i - c * g;
    let c12 = -(a * h - b * g);
    let c20 = b * f - c * e;
    let c21 = -(a * f - c * d);
    let c22 = a * e - b * d;
    Some([
        [(c00 * inv_det) as f32, (c10 * inv_det) as f32, (c20 * inv_det) as f32],
        [(c01 * inv_det) as f32, (c11 * inv_det) as f32, (c21 * inv_det) as f32],
        [(c02 * inv_det) as f32, (c12 * inv_det) as f32, (c22 * inv_det) as f32],
    ])
}

/// Frame-thread cache of `AudioEnvironmentOverrideComponent` boxes per resident piece.
static ENV_OVERRIDES_PIECES: Mutex<Option<std::collections::BTreeMap<i64, Vec<EnvOverrideBox>>>> = Mutex::new(None);
/// Active world-space `AudioEnvironmentOverrideComponent` boxes for the resident pieces.
static ENV_OVERRIDES: Mutex<Vec<EnvOverrideBox>> = Mutex::new(Vec::new());

fn env_override_at(at: [f32; 3]) -> Option<String> {
    if env_off("D2R_AUDIO_ENV_OVERRIDE") {
        return None;
    }
    let guard = ENV_OVERRIDES.lock().ok()?;
    guard
        .iter()
        .filter(|b| b.contains(at))
        .min_by(|a, b| a.volume.total_cmp(&b.volume))
        .map(|b| b.env_handle.clone())
}

fn piece_env_overrides(piece: i64, a: &d2r_map::generation::assembled::AssembledPiece, anchor: [f64; 3]) -> Result<Vec<EnvOverrideBox>, String> {
    let mut rows = Vec::new();
    let mut specs: Vec<(String, [f64; 3], [f64; 3])> = Vec::new();
    for e in &a.entities {
        for c in e.row.components.iter().filter(|c| c["type"] == "AudioEnvironmentOverrideComponent") {
            let handle = c["overrideEnvironment"].as_str().unwrap_or("");
            if handle.is_empty() {
                continue;
            }
            let min = [
                c["min"]["x"].as_f64().unwrap_or(0.0),
                c["min"]["y"].as_f64().unwrap_or(0.0),
                c["min"]["z"].as_f64().unwrap_or(0.0),
            ];
            let max = [
                c["max"]["x"].as_f64().unwrap_or(0.0),
                c["max"]["y"].as_f64().unwrap_or(0.0),
                c["max"]["z"].as_f64().unwrap_or(0.0),
            ];
            let mut v = e.to_value();
            v["components"] = serde_json::json!([{"type": "VfxDefinitionComponent", "filename": "envoverride.particles"}]);
            rows.push(v);
            specs.push((handle.to_owned(), min, max));
        }
    }
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let placed = d2r_map::map_vfx::decode_assembly(&serde_json::json!({ "entities": rows }), anchor)
        .map_err(|e| format!("piece {piece} audio env override transforms: {e}"))?;
    let mut out = Vec::with_capacity(specs.len());
    for (p, (env_handle, mn_raw, mx_raw)) in placed.iter().zip(specs) {
        let mn = [mn_raw[0].min(mx_raw[0]), mn_raw[1].min(mx_raw[1]), mn_raw[2].min(mx_raw[2])];
        let mx = [mn_raw[0].max(mx_raw[0]), mn_raw[1].max(mx_raw[1]), mn_raw[2].max(mx_raw[2])];
        let w = p.world;
        let mut wmin = [f32::INFINITY; 3];
        let mut wmax = [f32::NEG_INFINITY; 3];
        for &x in &[mn[0], mx[0]] {
            for &y in &[mn[1], mx[1]] {
                for &z in &[mn[2], mx[2]] {
                    let pt = [
                        (x * w[0][0] + y * w[1][0] + z * w[2][0] + w[3][0]) as f32,
                        (x * w[0][1] + y * w[1][1] + z * w[2][1] + w[3][1]) as f32,
                        (x * w[0][2] + y * w[1][2] + z * w[2][2] + w[3][2]) as f32,
                    ];
                    for k in 0..3 {
                        wmin[k] = wmin[k].min(pt[k]);
                        wmax[k] = wmax[k].max(pt[k]);
                    }
                }
            }
        }
        let lin = [
            [w[0][0], w[0][1], w[0][2]],
            [w[1][0], w[1][1], w[1][2]],
            [w[2][0], w[2][1], w[2][2]],
        ];
        let sx = (w[0][0] * w[0][0] + w[0][1] * w[0][1] + w[0][2] * w[0][2]).sqrt().max(0.01);
        let sy = (w[1][0] * w[1][0] + w[1][1] * w[1][1] + w[1][2] * w[1][2]).sqrt().max(0.01);
        let sz = (w[2][0] * w[2][0] + w[2][1] * w[2][1] + w[2][2] * w[2][2]).sqrt().max(0.01);
        let volume = (((mx[0] - mn[0]).max(0.01) * sx)
            * ((mx[1] - mn[1]).max(0.01) * sy)
            * ((mx[2] - mn[2]).max(0.01) * sz)) as f32;
        out.push(EnvOverrideBox {
            env_handle,
            world_min: wmin,
            world_max: wmax,
            local_min: [mn[0] as f32, mn[1] as f32, mn[2] as f32],
            local_max: [mx[0] as f32, mx[1] as f32, mx[2] as f32],
            inv_linear: invert_3x3_row_major(lin),
            origin: [w[3][0] as f32, w[3][1] as f32, w[3][2] as f32],
            volume,
        });
    }
    Ok(out)
}

/// emitters: objects.json record order -> (key, asset_path) (the same line parse as camp's object keys).
fn object_keys(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim_start)
        .filter(|t| t.starts_with('"') && t.contains("asset_path"))
        .map(|t| (t[1..].split('"').next().unwrap_or("").to_string(), t.split("\"asset_path\"").nth(1).and_then(|r| r.split('"').nth(1)).unwrap_or("").to_string()))
        .collect()
}

/// Rotate `v` by the unit quaternion `q` (x, y, z, w).
fn rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let (u, w) = ([q[0], q[1], q[2]], q[3]);
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|x| 2.0 * x);
    let c = cross(u, t);
    [v[0] + w * t[0] + c[0], v[1] + w * t[1] + c[1], v[2] + w * t[2] + c[2]]
}

/// emitters: `AudioEmitterComponent`s of the plan's preset objects (unit type 2) from their HD object
/// definitions (`data/hd/objects/<asset>/<key>.json`), placed like camp's object effects: the unit's HD
/// position plus the entity's local position rotated by the root `rotationOverride` (HYPOTHESIS there: y 0).
/// Returns the emitters and one line per object kind with emitters. HYPOTHESIS: an object emitter plays in
/// every object state. Bonfire state transitions are uncertain.
fn object_emitters(units: &[d2r_map::placement::PresetUnit], read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> (Vec<MapEmitter>, Vec<String>) {
    let mut out = Vec::new();
    let mut lines = Vec::new();
    let keys = match read("data/hd/objects/objects.json") {
        Ok(b) => object_keys(&String::from_utf8_lossy(&b)),
        Err(e) => return (out, vec![format!("906 sound emitters object emitters WITHHELD (objects.json: {e})")]),
    };
    let mut defs: std::collections::BTreeMap<String, Option<serde_json::Value>> = Default::default();
    let mut kinds: std::collections::BTreeMap<String, (usize, std::collections::BTreeSet<String>)> = Default::default();
    for (i, u) in units.iter().enumerate().filter(|(_, u)| u.unit_type == 2) {
        let Some((key, asset)) = u.objects_record.and_then(|r| keys.get(r as usize)) else { continue };
        let path = format!("data/hd/objects/{asset}/{key}.json");
        let Some(def) = defs.entry(path.clone()).or_insert_with(|| read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok())).clone() else { continue };
        let ents: Vec<&serde_json::Value> = def["entities"].as_array().into_iter().flatten().collect();
        let mut q = [0.0, 0.0, 0.0, 1.0];
        for c in ents.iter().flat_map(|e| e["components"].as_array().into_iter().flatten()) {
            if c["type"] == "UnitRootComponent" && c["rotationOverride"].is_object() {
                let r = &c["rotationOverride"];
                q = [r["x"].as_f64().unwrap_or(0.), r["y"].as_f64().unwrap_or(0.), r["z"].as_f64().unwrap_or(0.), r["w"].as_f64().unwrap_or(1.)];
            }
        }
        for (n, e) in ents.iter().enumerate() {
            let comps: Vec<&serde_json::Value> = e["components"].as_array().into_iter().flatten().collect();
            let local = comps.iter().find(|c| c["type"] == "TransformDefinitionComponent").map(|c| [0, 1, 2].map(|k| c["position"][["x", "y", "z"][k]].as_f64().unwrap_or(0.))).unwrap_or([0.; 3]);
            for (j, c) in comps.iter().enumerate().filter(|(_, c)| c["type"] == "AudioEmitterComponent") {
                let id = c["audioId"].as_str().unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                let off = rotate(q, local);
                let d = &c["randomDelay"];
                let (x, y) = (d["x"].as_f64().unwrap_or(0.0) as f32, d["y"].as_f64().unwrap_or(0.0) as f32);
                out.push(MapEmitter {
                    key: format!("obj{i}:{n}:{j}"),
                    audio_id: id.to_owned(),
                    delay: [x.min(y).max(0.0), x.max(y).max(0.0)],
                    force_no_random: c["forceNoRandom"].as_bool().unwrap_or(false),
                    position: [(u.hd[0] as f64 + off[0]) as f32, off[1] as f32, (u.hd[1] as f64 + off[2]) as f32],
                });
                let k = kinds.entry(key.clone()).or_default();
                k.0 += 1;
                k.1.insert(id.to_owned());
            }
        }
    }
    for (key, (n, ids)) in kinds {
        lines.push(format!("906 sound emitters object {key}: {n} emitters {ids:?} (first at {:?})", out.iter().find(|e| ids.contains(&e.audio_id)).map(|e| e.position)));
    }
    (out, lines)
}

/// emitters: replace the published emitter list (the next sound tick keeps the voices of unchanged keys).
fn publish_emitters(list: Vec<MapEmitter>) {
    if let Ok(mut g) = EMITTERS.lock() {
        let generation = g.as_ref().map_or(0, |(n, _)| *n) + 1;
        *g = Some((generation, Arc::new(list)));
    }
}

/// Map each objects.txt `*ID` to one or two fire loops and their modes. Mode 8 matches
/// every mode. The sounds.txt rows are 2574 (brazier), 2575 (hell brazier), 2576 (house)
/// and 2578. The Lut Gholein Brazier2 and DesertBrazier use the torch loop.
/// D2R parity for the remaining rows is unverified. These entries have no one-shots.
/// The reference table is MIT-licensed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ObjectLoopRow {
    id: i32,
    a: (&'static str, u32),
    b: Option<(&'static str, u32)>,
}

/// Matches every object mode.
const OBJECT_EVERY_MODE: u32 = 8;

/// Every fire row of the table (sounds.txt names; the HD redirect applies at the start). Rows gated on a
/// mode (RogueBonfire, the burning bodies) wait for that object's reported mode.
static OBJECT_LOOP_ROWS: &[ObjectLoopRow] = &[
    ObjectLoopRow { id: 29, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // Brazier
    ObjectLoopRow { id: 37, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TikiTorch1
    ObjectLoopRow { id: 38, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // WallTorch1
    ObjectLoopRow { id: 39, a: ("object_fire_loop_brazier", 1), b: Some(("object_fire_loop_brazier", 2)) }, // RogueBonfire
    ObjectLoopRow { id: 48, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // RogueTorch1
    ObjectLoopRow { id: 49, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // RogueTorch2
    ObjectLoopRow { id: 101, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Brazier3
    ObjectLoopRow { id: 102, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // FloorBrazier
    ObjectLoopRow { id: 117, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // JungleBrazier
    ObjectLoopRow { id: 160, a: ("object_fire_loop_house", OBJECT_EVERY_MODE), b: None }, // FireSmall
    ObjectLoopRow { id: 161, a: ("object_fire_loop_house", OBJECT_EVERY_MODE), b: None }, // FireMedium
    ObjectLoopRow { id: 162, a: ("object_fire_loop_house", OBJECT_EVERY_MODE), b: None }, // FireLarge
    ObjectLoopRow { id: 239, a: ("object_fire_loop_brazier", 2), b: None }, // BurnedBody1Act1
    ObjectLoopRow { id: 245, a: ("object_fire_loop_brazier", 0), b: None }, // BurningBody2Act1
    ObjectLoopRow { id: 273, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Flame1
    ObjectLoopRow { id: 283, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TorchAct2
    ObjectLoopRow { id: 285, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Brazier2
    ObjectLoopRow { id: 286, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // DesertBrazierTall
    ObjectLoopRow { id: 287, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // DesertBrazierShort
    ObjectLoopRow { id: 296, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TombWallTorchLeft
    ObjectLoopRow { id: 297, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TombWallTorchRight
    ObjectLoopRow { id: 327, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // SewerTorch
    ObjectLoopRow { id: 328, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // KurastTorch
    ObjectLoopRow { id: 345, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // Hellfire1
    ObjectLoopRow { id: 346, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // Hellfire2
    ObjectLoopRow { id: 347, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // Hellfire3
    ObjectLoopRow { id: 358, a: ("object_fire_loop_hellbrazier", OBJECT_EVERY_MODE), b: None }, // HellBrazier1
    ObjectLoopRow { id: 359, a: ("object_fire_loop_hellbrazier", OBJECT_EVERY_MODE), b: None }, // HellBrazier2
    ObjectLoopRow { id: 370, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // JungleTorch2
    ObjectLoopRow { id: 400, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // HellBrazier3
    ObjectLoopRow { id: 403, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // HellBrazier4
    ObjectLoopRow { id: 408, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // PandemoniumBrazier1
    ObjectLoopRow { id: 409, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // PandemoniumBrazier2
    ObjectLoopRow { id: 411, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TownTorch
    ObjectLoopRow { id: 412, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // BurningPit
    ObjectLoopRow { id: 434, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // ETorch1
    ObjectLoopRow { id: 435, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Ecfra
    ObjectLoopRow { id: 436, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // ETownTorch
    ObjectLoopRow { id: 437, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // ETorchB
    ObjectLoopRow { id: 438, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // EBurningBodies1
    ObjectLoopRow { id: 439, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // EBurningPit
    ObjectLoopRow { id: 480, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // IceCaveTorch1
    ObjectLoopRow { id: 481, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // IceCaveTorch2
    ObjectLoopRow { id: 482, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TikiTorch2
    ObjectLoopRow { id: 489, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // BaalTorch1
    ObjectLoopRow { id: 490, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // BaalTorch2
    ObjectLoopRow { id: 514, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Torch1Temple
    ObjectLoopRow { id: 515, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Torch2Temple
    ObjectLoopRow { id: 527, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Bubbles1
    ObjectLoopRow { id: 528, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // Bubbles2
    ObjectLoopRow { id: 536, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TorchBaal1
    ObjectLoopRow { id: 537, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // TorchBaal2
    ObjectLoopRow { id: 552, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // SummitTorch
    ObjectLoopRow { id: 553, a: ("object_fire_loop_brazier", OBJECT_EVERY_MODE), b: None }, // FuneralPyre
    ObjectLoopRow { id: 554, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // BurningLogs
    ObjectLoopRow { id: 559, a: ("object_fire_loop_torch", OBJECT_EVERY_MODE), b: None }, // BBQ
    ObjectLoopRow { id: 560, a: ("object_fire_loop_house", OBJECT_EVERY_MODE), b: None }, // BaalTorch
];

impl ObjectLoopRow {
    /// Return the first loop matching the requested mode or all modes, trying A before B.
    fn loop_for(&self, mode: u32) -> Option<&'static str> {
        let fits = |(s, m): (&'static str, u32)| (m == mode || m == OBJECT_EVERY_MODE).then_some(s);
        fits(self.a).or_else(|| self.b.and_then(fits))
    }
    /// Every loop of the row plays in every mode (the object's mode does not matter).
    fn every_mode(&self) -> bool {
        self.a.1 == OBJECT_EVERY_MODE && self.b.map_or(true, |b| b.1 == OBJECT_EVERY_MODE)
    }
}

/// One preset object with a supported loop row.
#[derive(Clone, Debug, PartialEq)]
struct ObjectLoop {
    key: String,
    piece: i64,
    id: i32,
    /// objects.txt `Class` (campfire reports modes by it).
    class: String,
    /// The unit's HD position (HYPOTHESIS: the unit's sub-tile position, projected like the emitters).
    position: [f32; 3],
}

/// Track the first update and previous mode of each object on the sound thread.
#[derive(Default)]
struct ObjectLoopState {
    mode: Option<u32>,
    voice: Option<u64>,
    sound: Option<&'static str>,
}

/// Collect preset objects with supported loops once per plan.
static OBJECT_LOOPS: Mutex<Option<Arc<Vec<ObjectLoop>>>> = Mutex::new(None);
/// The resident plan pieces (published with the emitters).
static OBJECT_RESIDENT: Mutex<std::collections::BTreeSet<i64>> = Mutex::new(std::collections::BTreeSet::new());
/// Object modes by objects.txt `Class`, from campfire (scene hook).
static OBJECT_MODES: Mutex<std::collections::BTreeMap<String, u32>> = Mutex::new(std::collections::BTreeMap::new());

/// Preset objects (unit type 2) with a matching objects.txt loop entry.
fn object_loops(units: &[d2r_map::placement::PresetUnit]) -> Vec<ObjectLoop> {
    units
        .iter()
        .enumerate()
        .filter(|(_, u)| u.unit_type == 2)
        .filter_map(|(i, u)| {
            let id = u.objects_record?;
            OBJECT_LOOP_ROWS.iter().any(|r| r.id == id).then(|| ObjectLoop {
                key: format!("oloop{i}"),
                piece: u.piece as i64,
                id,
                class: u.class.clone().or_else(|| u.name.clone()).unwrap_or_default(),
                position: [u.hd[0] as f32, 0.0, u.hd[1] as f32],
            })
        })
        .collect()
}

/// Build the plan's object loop list once and publish the resident pieces (called from the emitter
/// hook, independent of `D2R_AUDIO_EMITTERS`).
fn object_loops_sync(resident: &[i64]) {
    if let Ok(mut g) = OBJECT_LOOPS.lock() {
        if g.is_none() {
            let units = crate::generated::plan_preset_units();
            if !units.is_empty() {
                let loops = object_loops(&units);
                println!("906 sound oloop: {} preset objects with an object mode loop ({} bonfires, {} torches)", loops.len(), loops.iter().filter(|l| l.id == 39).count(), loops.iter().filter(|l| l.id != 39).count());
                *g = Some(Arc::new(loops));
            }
        }
    }
    if let Ok(mut r) = OBJECT_RESIDENT.lock() {
        if r.len() != resident.len() || !resident.iter().all(|p| r.contains(p)) {
            *r = resident.iter().copied().collect();
        }
    }
}

/// The current mode of the EnvEffect object class `class` (objects.txt
/// `Class`, e.g. RogueBonfire). Called every frame; the sound routine acts only on a change.
#[allow(dead_code)] // called by the scene owner's hook
pub fn object_mode(class: &str, mode: u32) {
    if let Ok(mut g) = OBJECT_MODES.lock() {
        if g.get(class) != Some(&mode) {
            g.insert(class.to_owned(), mode);
        }
    }
}

/// emitters: `AudioEmitterComponent`s of one piece assembly with their world positions (the same
/// composition as the map VFX placements and camp's lights: transform chain, offset, preset anchor).
/// Returns (emitters with an audioId, components with an empty audioId).
fn piece_emitters(piece: i64, a: &d2r_map::generation::assembled::AssembledPiece, anchor: [f64; 3]) -> Result<(Vec<MapEmitter>, usize), String> {
    let mut rows = Vec::new();
    let mut out = Vec::new();
    let mut empty = 0usize;
    for (i, e) in a.entities.iter().enumerate() {
        for (j, c) in e.row.components.iter().enumerate().filter(|(_, c)| c["type"] == "AudioEmitterComponent") {
            let id = c["audioId"].as_str().unwrap_or("");
            if id.is_empty() {
                empty += 1;
                continue;
            }
            let mut v = e.to_value();
            v["components"] = serde_json::json!([{"type": "VfxDefinitionComponent", "filename": "emitters.particles"}]);
            rows.push(v);
            let d = &c["randomDelay"];
            let (x, y) = (d["x"].as_f64().unwrap_or(0.0) as f32, d["y"].as_f64().unwrap_or(0.0) as f32);
            out.push(MapEmitter {
                key: format!("{piece}:{i}:{j}"),
                audio_id: id.to_owned(),
                delay: [x.min(y).max(0.0), x.max(y).max(0.0)],
                force_no_random: c["forceNoRandom"].as_bool().unwrap_or(false),
                position: [0.0; 3],
            });
        }
    }
    if rows.is_empty() {
        return Ok((out, empty));
    }
    let placed = d2r_map::map_vfx::decode_assembly(&serde_json::json!({ "entities": rows }), anchor).map_err(|e| format!("piece {piece} emitter transforms: {e}"))?;
    if placed.len() != out.len() {
        return Err(format!("piece {piece}: {} emitter transforms for {} components", placed.len(), out.len()));
    }
    for (p, e) in placed.iter().zip(out.iter_mut()) {
        e.position = p.position().map(|x| x as f32);
    }
    Ok((out, empty))
}

/// emitters seam (frame thread, scene owner HOOK next to `camp.sync`): the HD map
/// `AudioEmitterComponent`s of the resident generated pieces. Cheap when the resident set did not change;
/// a changed set decodes the new pieces once and publishes the list to the sound tick. `anchor`: the preset
/// anchor of the map VFX path (`map_particles::assembly_anchor`). `D2R_AUDIO_EMITTERS=0`: off.
#[allow(dead_code)] // called by the scene owner's hook
pub fn emitters(resident: &[i64], assembly: &dyn Fn(i64) -> Result<Option<Arc<d2r_map::generation::assembled::AssembledPiece>>, String>, anchor: [f64; 3]) {
    if !enabled() {
        return;
    }
    object_loops_sync(resident);
    if env_off("D2R_AUDIO_EMITTERS") {
        return;
    }
    let objects_new = {
        let Ok(mut o) = EMITTER_OBJECTS.lock() else { return };
        if o.is_none() {
            let units = crate::generated::plan_preset_units();
            if !units.is_empty() {
                let (list, lines) = object_emitters(&units, &*reader());
                for l in lines {
                    println!("{l}");
                }
                println!("906 sound emitters: {} object emitters from {} preset objects (HYPOTHESIS: every object state)", list.len(), units.iter().filter(|u| u.unit_type == 2).count());
                *o = Some(list);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    let Ok(mut g) = EMITTER_PIECES.lock() else { return };
    let pieces = g.get_or_insert_with(Default::default);
    let mut ov_guard = ENV_OVERRIDES_PIECES.lock().ok();
    let mut ov_pieces = ov_guard.as_deref_mut().map(|o| o.get_or_insert_with(Default::default));
    let want: std::collections::BTreeSet<i64> = resident.iter().copied().collect();
    if !objects_new && want.len() == pieces.len() && want.iter().all(|p| pieces.contains_key(p)) {
        return;
    }
    pieces.retain(|p, _| want.contains(p));
    if let Some(op) = ov_pieces.as_deref_mut() {
        op.retain(|p, _| want.contains(p));
    }
    for &p in want.iter() {
        if pieces.contains_key(&p) {
            continue;
        }
        let (list, ovs) = match assembly(p) {
            Ok(Some(a)) => {
                let list = match piece_emitters(p, &a, anchor) {
                    Ok((list, empty)) => {
                        if !list.is_empty() || empty > 0 {
                            let mut ids: Vec<&str> = list.iter().map(|e| e.audio_id.as_str()).collect();
                            ids.sort_unstable();
                            ids.dedup();
                            println!("906 sound emitters piece {p}: {} emitters {ids:?}; {empty} with an empty audioId (UNRESOLVED, silent)", list.len());
                        }
                        list
                    }
                    Err(e) => {
                        println!("906 sound emitters piece {p} WITHHELD ({e})");
                        vec![]
                    }
                };
                let ovs = match piece_env_overrides(p, &a, anchor) {
                    Ok(v) => v,
                    Err(e) => {
                        println!("906 sound env override piece {p} WITHHELD ({e})");
                        vec![]
                    }
                };
                (list, ovs)
            }
            Ok(None) => (vec![], vec![]),
            Err(e) => {
                println!("906 sound emitters piece {p} WITHHELD (assembly: {e})");
                (vec![], vec![])
            }
        };
        pieces.insert(p, list);
        if let Some(op) = ov_pieces.as_deref_mut() {
            op.insert(p, ovs);
        }
    }
    if let (Some(op), Ok(mut dst)) = (ov_pieces.as_deref(), ENV_OVERRIDES.lock()) {
        *dst = op.values().flatten().cloned().collect();
    }
    let objects = EMITTER_OBJECTS.lock().ok().and_then(|o| o.clone()).unwrap_or_default();
    publish_emitters(pieces.values().flatten().cloned().chain(objects).collect());
}

/// Map emitters on the connected host (default on; `D2R_HOST_EMITTERS=0` off).
fn host_emitters_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !env_off("D2R_HOST_EMITTERS"))
}

/// Forget the per-plan emitter and indoor override caches and publish an empty list
/// if one is live, so the host's next tick stops their voices.
fn host_emitters_reset() {
    if let Ok(mut g) = EMITTER_PIECES.lock() {
        *g = None;
    }
    if let Ok(mut g) = EMITTER_OBJECTS.lock() {
        *g = None;
    }
    if let Ok(mut g) = ENV_OVERRIDES_PIECES.lock() {
        *g = None;
    }
    if let Ok(mut g) = ENV_OVERRIDES.lock() {
        g.clear();
    }
    if let Ok(mut g) = OBJECT_LOOPS.lock() {
        *g = None;
    }
    if let Ok(mut g) = OBJECT_RESIDENT.lock() {
        g.clear();
    }
    if EMITTERS.lock().ok().is_some_and(|g| g.as_ref().is_some_and(|(_, l)| !l.is_empty())) {
        publish_emitters(vec![]);
    }
}

/// The connected client's emitter sink (`scene_hooks::hostless_emitters`,
/// frame thread). The client opens one plan per level, and piece ids repeat across plans, so a new plan (or none)
/// drops the previous plan's caches before [`emitters`] runs. Off: `D2R_HOST_EMITTERS=0`.
#[allow(dead_code)] // registered by the connected client
pub fn emitters_host(resident: &[i64], assembly: &dyn Fn(i64) -> Result<Option<Arc<d2r_map::generation::assembled::AssembledPiece>>, String>, anchor: [f64; 3]) {
    if !host_emitters_on() {
        return;
    }
    static PLAN: Mutex<Option<(usize, [u64; 3])>> = Mutex::new(None);
    let key = (crate::generated::plan_id(), anchor.map(f64::to_bits));
    if let Ok(mut p) = PLAN.lock() {
        if *p != Some(key) {
            if p.is_some() {
                println!("906 sound host emitters: new plan, the previous plan's map emitters dropped");
            }
            *p = Some(key);
            host_emitters_reset();
        }
    }
    emitters(resident, assembly, anchor)
}

/// Cast voices stop now, queued starts are dropped
/// (`Audio::reset`). Returns (voices stopped, starts dropped); (0, 0) with the sound off.
pub fn reset() -> (usize, usize) {
    let mut r = (0, 0);
    with(|a| r = a.reset());
    r
}

/// (TravelSound records, queued starts and stops) left (audit after the reset key).
pub fn cast_voices() -> (usize, usize) {
    let mut r = (0, 0);
    with(|a| r = a.cast_voices());
    r
}

/// The connected client calls this once per frame for level ambience and music
/// with the server's level (levels.txt Id) once its mixer is hosted (`host(Some(..))`); before that it does
/// nothing, so the sound never starts without the host's mixer. Off in the client: `D2R_CLIENT_AREA_SOUND=0`.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn host_area_tick(at: [f32; 3], dt: f32, level: Option<i64>) {
    if HOST.lock().is_ok_and(|h| h.0 && h.1.is_some()) {
        with(|a| a.host_area_tick(at, dt, level));
    }
}

/// switch Day/Night phase on the connected host audio engine (clean 12-tick bed cross-fade & event swap).
#[allow(dead_code)]
pub fn host_set_phase(phase: Phase) {
    if HOST.lock().is_ok_and(|h| h.0 && h.1.is_some()) {
        with(|a| a.phase = phase);
    }
}

/// The confirmed weapon hit classes (hitclass.txt row of the equipped weapon's weapons.txt `hit class`;
/// 1 = hth when unarmed) of the local hero and of the other players by unit id, published by the connected client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeroHitClasses {
    /// The local player's unit id (its shape-shifted body plays as the local hero).
    pub local_id: Option<u32>,
    pub local: Option<u8>,
    pub peers: HashMap<u32, u8>,
}

static HIT_CLASSES: Mutex<Option<HeroHitClasses>> = Mutex::new(None);

/// (peer, clip, event time, sounds.txt row) of each weapon event that resolved a sound.
#[cfg(test)]
pub(crate) static WEAPON_EVENTS: Mutex<Vec<(Option<u32>, String, f32, String)>> = Mutex::new(Vec::new());

/// Replace the published weapon hit classes (the client calls it when its confirmed items change).
pub fn set_hero_hit_classes(classes: HeroHitClasses) {
    if let Ok(mut h) = HIT_CLASSES.lock() {
        *h = Some(classes);
    }
}

/// The published weapon hit class of the local hero (`peer` None) or of another player.
pub fn hero_hit_class(peer: Option<u32>) -> Option<u8> {
    let h = HIT_CLASSES.lock().ok()?;
    let h = h.as_ref()?;
    match peer {
        None => h.local,
        // Default to the unarmed player hit class (1, hth).
        Some(id) => Some(h.peers.get(&id).copied().unwrap_or(1)),
    }
}

/// The log note of a clip absent from its class's own timelines `class_src` (also absent from the
/// Sorceress fallback): it names the class file, not the fallback.
fn missing_clip_note(class_src: &str) -> String {
    if class_src.eq_ignore_ascii_case(cast::SORC_TIMELINES) {
        format!("absent from {class_src}")
    } else {
        format!("absent from {class_src} (and from the Sorceress fallback)")
    }
}

/// Another player's animation sound sink (`scene_hooks::hostless_peer_steps`, window thread):
/// the weapon events of its drawn clips, 3D at its position, on the hosted client mixer.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn peer_steps(player: u32, actor: &d2r_render::map_actor::PlayerActor, layer: Option<(String, f32, f32)>) {
    if HOST.lock().is_ok_and(|h| h.0 && h.1.is_some()) {
        with(|a| {
            let prev_area = a.area_play;
            let scope = std::mem::replace(&mut a.scope, VoiceScope::Gameplay);
            a.area_play = true;
            a.steps_unit(AvatarId::Sorceress, Some(player), actor, layer);
            a.scope = scope;
            a.area_play = prev_area;
        });
    }
}

/// connected-client hero footstep sink (`scene_hooks::hostless_steps`, window thread).
/// Runs the active hero's class `combined.timelines` category-1 footstep events (with surface `footstep` u5 layer
/// lookup + `soundenviron.txt` `HD Material 1` classic fallback) on the hosted client mixer for ALL 8 hero classes.
#[allow(dead_code)] // called by hosts, not by the viewer
pub fn steps_host(actor: &d2r_render::map_actor::PlayerActor, layer: Option<(String, f32, f32)>) {
    if HOST.lock().is_ok_and(|h| h.0 && h.1.is_some()) {
        with(|a| {
            let prev_area = a.area_play;
            let scope = std::mem::replace(&mut a.scope, VoiceScope::Gameplay);
            a.area_play = true;
            a.steps_actor(AvatarId::Sorceress, actor, layer);
            a.host_pump();
            a.scope = scope;
            a.area_play = prev_area;
        });
    }
}

/// Per player tick (scene `set_player`): advance the sound clock, switch level ambience.
pub fn tick(at: [f32; 3], dt: f32) {
    LAST_TICK.with(|c| c.set(Some((at, std::time::Instant::now()))));
    with(|a| a.tick(at, dt));
}

thread_local! {
    /// idle: the listener position and wall time of the last sound tick (the scene's or an idle one).
    static LAST_TICK: std::cell::Cell<Option<([f32; 3], std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

/// idle: the shortest wall time between two idle sound ticks (one 60 Hz frame) and the longest step one idle
/// tick takes (HOST POLICY, the scene's own dt is not stepped here).
const IDLE_STEP: f32 = 1.0 / 60.0;
const IDLE_MAX_DT: f32 = 0.1;

/// idle: whether an idle sound tick is due `since` the last tick, and its dt (clamped to `IDLE_MAX_DT`).
fn idle_due(since: std::time::Duration) -> Option<f32> {
    let dt = since.as_secs_f32();
    (dt >= IDLE_STEP).then(|| dt.min(IDLE_MAX_DT))
}

/// Tick audio while a minimised or occluded window prevents scene updates.
/// It runs the sound tick at the last listener position at most once per 60 Hz frame, so music and other streams
/// keep being fed and the ambience and map emitters keep their schedule. Focus loss alone needs nothing: the scene
/// keeps ticking and no viewer code mutes on focus. Off: `D2R_AUDIO_BACKGROUND=0` (the old behaviour: streams starve
/// and the ambience pauses while minimised). No sound before the first scene tick (no listener position yet).
/// The installed strings provide no background-sound option, so the panel has no such row.
pub fn tick_idle() {
    if std::env::var("D2R_AUDIO_BACKGROUND").is_ok_and(|v| v == "0") {
        return;
    }
    let Some((at, last)) = LAST_TICK.with(|c| c.get()) else { return };
    let Some(dt) = idle_due(last.elapsed()) else { return };
    tick(at, dt);
}

/// The equipped one-handed swing delays the installed Smite start sound.
pub fn smite_start(cue: d2r_render::classfx::paladin_might::SmiteStartSound) {
    with(|a| a.smite_start(cue));
}

/// Starts the table-driven audio for a cast taken from the avatars.
pub fn cast(avatars: &Avatars, c: &PendingCast) {
    with(|a| {
        if !a.world_paused && !d2r_audio::music::paused() {
            a.cast(avatars, c);
        }
    });
}

pub fn sacrifice_start(cue: d2r_render::classfx::paladin_might::MeleeStartSound) {
    with(|audio| audio.sacrifice_start(cue));
}

impl Audio {
    fn sacrifice_start(&mut self, cue: d2r_render::classfx::paladin_might::MeleeStartSound) {
        if self.world_paused || d2r_audio::music::paused() { return; }
        let (due, name) = cue.into_scheduled(self.time);
        self.pending.push((due, Then::Place {
            what: "skill 96 stsound".into(), name, emit: Some(Emit::Player), gain: 1.0, dedup: false,
        }));
    }
}

#[cfg(test)]
#[path = "audio/paladin_sacrifice_test.rs"]
mod paladin_sacrifice_test;

/// After this tick's casts were started (scene, after cast `attach`): missile TravelSound per
/// unit and wall HitSound (castapi queues), table route for casts without units.
pub fn cast_units() {
    with(|a| {
        if !a.world_paused && !d2r_audio::music::paused() {
            a.cast_units();
        }
    });
}

/// sound_mon headless capture: the unit registry is driven directly (no GPU, no window, no
/// device): cow A walks 10 sub-tiles screen right of the player, attacks, is hit by a Fire Bolt and
/// killed by a second one; cow B idles 20 sub-tiles screen left (neutral rule, NeuTime 150). The mix
/// goes to `D2R_AUDIO_TEST_WAV` (default: the system temp dir). Fails without an installed game.
#[cfg(test)]
#[path = "audio/paladin_smite_test.rs"]
mod paladin_smite_test;

#[cfg(test)]
#[path = "audio/impact_test.rs"]
mod impact_test;
#[path = "audio/cost.rs"]
mod cost;
// The Audio page option "NPC Speech" (Text Only keeps NPC conversation voice lines from starting).
#[path = "audio/npc_speech.rs"]
mod npc_speech;
#[allow(unused_imports)] // the setter and the text query are for ui's glue / a future conversation panel
pub use npc_speech::{npc_speech, set_npc_speech, text_shown, NpcSpeech};
#[cfg(test)]
#[path = "audio/npc_speech_test.rs"]
mod npc_speech_test;
#[cfg(test)]
#[path = "audio/cost_test.rs"]
mod cost_test;

#[cfg(test)]
pub(crate) mod monster_tests {
    use super::*;
    use d2r_render::map_units::{with_units, UnitKind, UnitMode};

    /// (sim time, event, sounds.txt row, [left, right] voice gains when positioned).
    pub(crate) static HISTORY: Mutex<Vec<(f64, String, String, Option<[f32; 2]>)>> = Mutex::new(Vec::new());
    /// audio-followups: (event, sounds.txt row, channel, priority, positioned) per start.
    pub(crate) static STARTS: Mutex<Vec<(String, String, String, i64, bool)>> = Mutex::new(Vec::new());
    /// (sim time, requested sound name, voice or None = refused by the voice cap) per start.
    pub(crate) static OUTCOMES: Mutex<Vec<(f64, String, Option<u64>)>> = Mutex::new(Vec::new());

    /// Test isolation is required because HISTORY, the unit registry
    /// (`with_units`, whose event ring a new `Audio` reads from sequence 0) and the castapi
    /// queues are process globals, so these tests run one at a time even when the viewer bin tests
    /// run in parallel, and each starts from the process-start state: HISTORY empty, a new registry,
    /// the castapi queues drained. Each test holds the guard for its whole body. A failed
    /// (poisoned) test does not block the others. Test-only: no viewer behaviour changes.
    // Pub(super) so the music capture test runs serially with these.
    pub(super) fn serial() -> std::sync::MutexGuard<'static, ()> {
        use d2r_render::map_particles::castapi as api;
        static LOCK: Mutex<()> = Mutex::new(());
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clear();
        with_units(|r| *r = d2r_render::map_units::UnitRegistry::new());
        let _ = (api::take_missile_events(), api::take_hit_events(), api::take_life_events(), api::take_summon_events());
        g
    }

    #[test]
    #[ignore = "requires installed Paladin character and sounds (D2R_GAME_FILES)"]
    fn paladin_aura_installed_onsets() {
        use d2r_render::{classes::{hero_classes, load_hero}, classfx};

        let _guard = serial();
        let game = d2r_assets::gamefiles::require();
        let mut audio = Audio::open(Kind::Pull).unwrap();
        let mut source = d2r_assets::source::ExtractedFolder::new(game.mirror()).unwrap();
        let paladin = hero_classes(&mut source).unwrap().into_iter().find(|c| c.code == "pal").unwrap();
        let mut hero = load_hero(&mut source, &paladin).unwrap();
        let mut avatars = Avatars::load(&mut source).unwrap();
        avatars.switch(AvatarId::Sorceress);
        avatars.swap_hero(&mut hero);
        classfx::class_plans(&|p| (audio.read)(p), true);
        let mut count = 0;
        let mut pcm = vec![0.; CAPTURE_RATE as usize * 2];
        for skill in avatars.skills(AvatarId::Sorceress).to_vec() {
            let Some(cue) = classfx::paladin_aura_sound(skill.id) else { continue };
            let mut rows = Vec::new();
            for _ in 0..2 {
                avatars.start_aura(skill.id);
                let casts = avatars.take_casts();
                assert_eq!(casts.len(), 1);
                audio.cast(&avatars, &casts[0]);
                assert!(avatars.take_casts().is_empty());
                let history = std::mem::take(&mut *HISTORY.lock().unwrap());
                assert_eq!(history.len(), 1, "{cue}");
                let (_, event, row, _) = &history[0];
                assert_eq!(event, &format!("Paladin aura {} states.txt onsound", skill.id));
                assert_eq!(row, &format!("{cue}_hd"));
                assert!(!audio.bank.row_named(row).unwrap().looped);
                let mut heard = false;
                let mut mix = audio.mixer.lock().unwrap();
                for _ in 0..12 {
                    mix.render(&mut pcm, 2);
                    heard |= pcm.iter().any(|v| v.abs() > 1e-6);
                    if mix.active() == 0 { break; }
                }
                assert!(heard && mix.active() == 0, "{cue} should play once and finish");
                assert!(HISTORY.lock().unwrap().is_empty());
                rows.push(row.clone());
            }
            println!("Paladin aura {} {} entry and re-entry {rows:?}", skill.id, skill.name);
            count += 1;
        }
        assert_eq!(count, 20);
    }

    // The lib test target leaves the renderer out. Bind the audio inputs to the installed slot
    // and missile rows, then replay its Start/Follow/Contact edges on the device-free mixer.
    mod mephisto_slot3 {
        use super::*;
        use BestiarySkillSound as Cue;

        const ACTORS: [&str; 2] = ["mephisto", "ubermephisto"];
        const SOUND: &str = "object_poison_loop";
        const FRAMES: u64 = 114;

        struct Close;
        impl Drop for Close {
            fn drop(&mut self) {
                overlay_audio(false, false, 0);
            }
        }

        fn installed() -> (Audio, Close) {
            d2r_assets::gamefiles::require();
            let mut a = Audio::open(Kind::Pull).unwrap();
            let monsters = Tsv::parse(&(a.read)(t::MONSTATS_TXT).unwrap());
            let skill = a.skills.rows.iter().find(|r| a.skills.get(r, "*Id") == "192").unwrap();
            assert_eq!(a.skills.get(skill, "skill"), "PrimePoisonNova");
            let parent = a.skills.get(skill, "cltmissilea");
            assert_eq!(parent, "primepoisoncloud");
            let m = &a.missiles;
            let cloud = m.rows.iter().find(|r| m.get(r, "Missile") == parent).unwrap();
            let child = m.get(cloud, "CltSubMissile1");
            assert_eq!(child, "poisonpuff");
            assert_eq!(m.get(cloud, "TravelSound"), SOUND);
            let puff = t::missile_sounds(m, child).unwrap();
            assert_eq!(puff.travel.as_deref(), Some(SOUND));
            assert_eq!(puff.range_frames, Some(25));
            for actor in ACTORS {
                let row = monsters.rows.iter().find(|r| monsters.get(r, "Id") == actor).unwrap();
                assert_eq!(monsters.get(row, "Skill3"), "PrimePoisonNova");
                assert_eq!(monsters.get(row, "Sk3mode"), "A2");
                let rank = monsters.int(row, "Sk3lvl");
                assert!(rank > 0);
                let frames = m.int(cloud, "Range") + (rank - 1) * (m.int(cloud, "SubStop") - m.int(cloud, "SubStart"));
                assert_eq!(frames, FRAMES as i64, "{actor}");
            }
            overlay_audio(true, true, 1);
            a.pause_gameplay(true);
            a.mixer.lock().unwrap().set_bestiary_volumes(100, 100);
            (a, Close)
        }

        fn pose(a: &mut Audio, actor: &str, serial: u64, clip: &str) {
            *PREVIEW_UNIT.lock().unwrap() = Some(BestiarySoundFrame {
                serial, block: None,
                clip: units::UnitClip {
                    id: crate::bestiary_view::PREVIEW_ID, monstats: actor.into(),
                    hd_dir: "mephisto".into(), clip: clip.into(), t: 0., dur: 1., looped: true, world: [0.; 3],
                },
            });
            a.bestiary_audio_frame().unwrap();
        }

        fn puff(cloud: u64, tick: u64) -> u64 {
            (1 << 63) | (cloud * (FRAMES + 1) + tick)
        }

        fn start(token: u64) -> Cue {
            Cue::StartTravel { token, name: SOUND.into(), world: [0.; 3] }
        }

        fn mix(a: &Audio) -> bool {
            let mut pcm = vec![0.; CAPTURE_RATE as usize / 5 * 2];
            a.mixer.lock().unwrap().render(&mut pcm, 2);
            assert!(pcm.iter().all(|v| v.is_finite()));
            pcm.iter().any(|v| v.abs() > 1e-6)
        }

        fn drain(a: &mut Audio) {
            for _ in 0..50 {
                if a.mixer.lock().unwrap().active() == 0 { break; }
                mix(a);
            }
            assert_eq!(a.mixer.lock().unwrap().active(), 0);
            assert!(!mix(a));
            assert!(a.preview.skill.travel.is_empty());
        }

        #[test]
        fn simultaneous_casts_cancel_independently_and_reenter() {
            let _guard = serial();
            let (mut a, _close) = installed();
            // The UI publishes one selection at a time. Give each actor its own preview state,
            // sharing the real voice pool, sound bank and clip cache. Both use identical tokens.
            a.scope = VoiceScope::Bestiary;
            for order in [[0, 1], [1, 0]] {
                let mut other = PreviewPlayback::default();
                let mut ids = Vec::new();
                for i in order {
                    pose(&mut a, ACTORS[i], i as u64 + 1, "attack2");
                    a.bestiary_skill_cue(start(0));
                    a.bestiary_skill_cue(start(puff(0, 1)));
                    let voices = a.preview.skill.voices.clone();
                    assert_eq!(voices.len(), 2, "{}", ACTORS[i]);
                    pose(&mut a, ACTORS[i], i as u64 + 1, "neutral");
                    assert_eq!(a.preview.skill.voices, voices);
                    ids.push(voices);
                    std::mem::swap(&mut a.preview, &mut other);
                }
                assert!(ids[0].is_disjoint(&ids[1]));
                assert!(mix(&a));
                a.bestiary_skill_cue(Cue::CancelSkill);
                assert!(a.preview.skill.voices.is_empty() && a.preview.skill.travel.is_empty());
                {
                    let m = a.mixer.lock().unwrap();
                    assert!(ids[0].iter().all(|&id| !m.pending(id) && !m.joinable(id)));
                    assert!(ids[1].iter().all(|&id| m.joinable(id)));
                }
                std::mem::swap(&mut a.preview, &mut other);
                assert!(mix(&a));
                for token in [0, puff(0, 1)] {
                    a.bestiary_skill_cue(Cue::EndTravel { token });
                }
                drain(&mut a);
                a.close_bestiary();
            }
        }

        fn attempts(a: &Audio) -> u64 {
            let m = a.mixer.lock().unwrap();
            m.stats.started + m.stats.rejected
        }

        #[test]
        fn installed_cloud_and_puff_queue_drains_at_voice_cap() {
            use d2r_render::map_units::D2Seed;
            let _guard = serial();
            let (mut a, _close) = installed();
            let row = a.missiles.rows.iter().find(|r| a.missiles.get(r, "Missile") == "primepoisoncloud").unwrap();
            let odds = a.missiles.int(row, "CltParam1") as i32;
            let radius = a.missiles.int(row, "CltParam3") as i32;
            assert!(odds > 0 && radius > 0);
            // 3D ambient loops are bounded by the 3D voice cap, stealing fading tails before refusing
            // new starts. Count live loops, bounded fade tails, and exact voice accounting against the cap.
            let group = a.bank.resolve(SOUND).unwrap();
            let fade = u64::try_from(a.bank.rows[group.base].fade_out).unwrap();
            assert!(fade > 0);
            for i in group.base..group.base + group.count {
                let row = &a.bank.rows[i];
                assert!(row.looped && row.fade_out == fade as i64);
                let channel = row.channel.clone();
                let bus = a.bus_for(&channel);
                assert!(a.mixer.lock().unwrap().is_ambient_bus(bus));
            }
            let mut pcm = vec![0.; CAPTURE_RATE as usize / 25 * 2];
            for (serial, actor) in [(1, ACTORS[0]), (2, ACTORS[1])] {
                bestiary_skill_frame(Some(serial));
                let send = |cue| bestiary_skill_sound(serial, cue);
                let follow = |token| send(Cue::MoveTravel { token, world: [0.; 3] });
                for base in [0, 16] {
                    pose(&mut a, actor, serial, "attack2");
                    let before = attempts(&a);
                    let mut seeds = (base..base + 16).map(|id| D2Seed::for_unit(192, id)).collect::<Vec<_>>();
                    let mut children = Vec::new();
                    let mut tails = Vec::new();
                    let mut starts = 16;
                    let mut audible = false;
                    for token in base..base + 16 { send(start(token)); }
                    // Nova::clouds and Playback::advance at one presentation per classic tick.
                    // Child starts precede their follows and contacts, then parent contacts run last.
                    for tick in 0..=FRAMES + 25 + fade {
                        if tick <= FRAMES {
                            for (lane, seed) in seeds.iter_mut().enumerate() {
                                let cloud = base + lane as u64;
                                if tick > 0 && (tick == FRAMES || seed.roll_limited(odds) == 0) {
                                    for _ in 0..2 { seed.roll_limited(2 * radius); } // aim offsets
                                    let token = puff(cloud, tick);
                                    send(start(token));
                                    children.push((token, tick + 25));
                                    starts += 1;
                                }
                                if tick < FRAMES { follow(cloud); }
                            }
                        }
                        let mut contact = |token| {
                            if let Some(id) = a.preview.skill.travel[&token].voice {
                                tails.push((id, tick));
                            }
                            send(Cue::EndTravel { token });
                        };
                        children.retain(|&(token, end)| {
                            follow(token);
                            if tick == end { contact(token); }
                            tick < end
                        });
                        if tick == FRAMES {
                            for token in base..base + 16 {
                                follow(token);
                                contact(token);
                            }
                            let queued = BESTIARY_AUDIO.lock().unwrap().skills.len();
                            assert!(queued > UI_SOUNDS_MAX && queued <= NOVA_QUEUE_MAX);
                        }
                        a.bestiary_skill_tick();
                        assert_eq!(attempts(&a) - before, starts, "{actor} base {base} tick {tick}");
                        let travel = &a.preview.skill.travel;
                        assert_eq!(travel.len(), children.len() + if tick < FRAMES { 16 } else { 0 });
                        assert!(children.iter().all(|(token, _)| travel.contains_key(token)));
                        let live_voices = travel.values().filter_map(|v| v.voice).count();
                        let mut m = a.mixer.lock().unwrap();
                        m.render(&mut pcm, 2);
                        assert!(pcm.iter().all(|v| v.is_finite()));
                        audible |= pcm.iter().any(|v| v.abs() > 1e-6);
                        assert!(travel.values().filter_map(|v| v.voice).all(|id| m.joinable(id)));
                        tails.retain(|&(id, end)| {
                            let age = tick - end + 1; // contact precedes this tick's render
                            assert!(!m.joinable(id), "{actor} base {base} tick {tick} voice {id}");
                            let playing = m.playing(id);
                            // The f32 envelope can cross zero on either side of the final sample,
                            // and a full 3D voice cap may steal a fading tail early.
                            if age > fade {
                                assert!(!playing, "voice {id} outlived fade age {age} > {fade}");
                            } else if age < fade && !playing {
                                assert!(m.stats.stolen > 0, "voice {id} ended early at fade age {age} without voice-cap steal");
                            }
                            playing
                        });
                        assert_eq!(m.active(), live_voices + tails.len(), "{actor} base {base} tick {tick}");
                        assert!(m.active() <= m.caps[1], "{actor} base {base} tick {tick}: active {} > 3D cap {}", m.active(), m.caps[1]);
                    }
                    assert!(audible && starts > 32);
                    drain(&mut a);
                    a.bestiary_skill_tick();
                    assert!(a.preview.skill.voices.is_empty());
                    let m = a.mixer.lock().unwrap();
                    assert_eq!(m.stats.started, m.stats.finished);
                    assert_eq!(m.stats.rejected, a.refused.total);
                    assert_eq!(m.stats.underrun_frames, 0);
                    println!("{actor} slot 3 base={base} starts requested={starts} caps={:?} cumulative={:?}", m.caps, m.stats);
                }
            }
        }

        #[test]
        fn queue_overflow_cancels_loops_and_keeps_normal_limit() {
            let _guard = serial();
            let _close = Close;
            overlay_audio(true, true, 1);
            bestiary_skill_frame(Some(1));
            let send = |cue| bestiary_skill_sound(1, cue);
            for _ in 0..=NOVA_QUEUE_MAX { send(start(puff(0, 1))); }
            let queued = || std::mem::take(&mut BESTIARY_AUDIO.lock().unwrap().skills);
            assert!(matches!(queued().as_slice(), [Cue::CancelSkill]));
            for _ in 0..=UI_SOUNDS_MAX { send(Cue::OneShot { name: "test".into(), world: [0.; 3] }); }
            assert_eq!(queued().len(), UI_SOUNDS_MAX);
            send(start(puff(0, 2)));
            send(Cue::CancelSkill);
            assert!(matches!(queued().as_slice(), [Cue::CancelSkill]));
            for token in 0..=UI_SOUNDS_MAX as u64 { send(Cue::EndTravel { token }); }
            assert_eq!(queued().len(), UI_SOUNDS_MAX);
        }

        #[test]
        fn repeated_clouds_and_interleaved_puffs_reject_stale_edges() {
            let _guard = serial();
            let (mut a, _close) = installed();
            for (serial, actor) in [(1, ACTORS[0]), (2, ACTORS[1])] {
                let send = |cue| bestiary_skill_sound(serial, cue);
                bestiary_skill_frame(Some(serial));
                for base in [0, 16] {
                    pose(&mut a, actor, serial, "attack2");
                    let before = attempts(&a);
                    for token in base..base + 16 { send(start(token)); }
                    a.bestiary_skill_tick();
                    assert_eq!(a.preview.skill.travel.len(), 16, "{actor} cloud base {base}");
                    assert_eq!(attempts(&a) - before, 16);
                    assert!(mix(&a));
                    pose(&mut a, actor, serial, "neutral"); // same selection, clouds still live
                    let first = puff(base + 1, 1);
                    let second = puff(base, 2); // later tick, lower token
                    for token in [first, second, first, second, puff(base, 1), puff(base, 0), puff(base + 16, 1), u64::MAX] {
                        send(start(token));
                    }
                    a.bestiary_skill_tick();
                    assert_eq!(a.preview.skill.nova_stride, Some(FRAMES + 1));
                    assert_eq!(attempts(&a) - before, 18);
                    assert!(a.preview.skill.travel.contains_key(&first) && a.preview.skill.travel.contains_key(&second));
                    send(Cue::EndTravel { token: second });
                    send(start(second)); // retired child cannot restart
                    send(start(puff(base, FRAMES)));
                    for token in base..base + 16 { send(Cue::EndTravel { token }); }
                    send(start(base)); // retired parent
                    send(start(puff(base + 1, 2))); // late puff after its parent's end
                    a.bestiary_skill_tick();
                    assert_eq!(attempts(&a) - before, 19);
                    assert_eq!(a.preview.skill.travel.len(), 2);
                    for token in [first, puff(base, FRAMES)] { send(Cue::EndTravel { token }); }
                    a.bestiary_skill_tick();
                    drain(&mut a);
                    a.bestiary_skill_tick();
                    assert!(a.preview.skill.voices.is_empty());
                }
                send(start(32));
                a.bestiary_skill_tick();
                send(start(puff(32, 1)));
                send(Cue::CancelSkill); // drops queued child and retires its live parent
                send(start(puff(32, 2)));
                let before = attempts(&a);
                a.bestiary_skill_tick();
                assert_eq!(attempts(&a), before);
                drain(&mut a);

                bestiary_skill_frame(None); // explicit Neutral selection
                bestiary_skill_frame(Some(serial));
                send(start(0));
                bestiary_skill_sound(serial - 1, start(puff(0, 1)));
                a.bestiary_skill_tick();
                assert_eq!(attempts(&a) - before, 1);
                assert!(mix(&a));
                send(start(puff(0, 1)));
                a.bestiary_skill_tick();
                assert_eq!(attempts(&a) - before, 2);
                bestiary_skill_frame(None);
                send(start(puff(0, 2)));
                a.bestiary_skill_tick();
                assert_eq!(attempts(&a) - before, 2);
                drain(&mut a);
            }
        }
    }

    #[test]
    fn bestiary_mixed_playback_and_lifetime() {
        use d2r_audio::music as music;
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mut a = Audio::open(Kind::Pull).unwrap();
        let mut cow = a.mon_row("hellbovine").expect("Hell Bovine monsounds");
        cow.hit = Some("reaction".into());
        cow.hit_delay = 2;
        a.mon_rows.insert("preview_fixture".into(), Some(cow));
        a.mon_timelines.insert("preview_fixture".into(), Some(Arc::new(serde_json::json!({
            "timelines": { "gethit": { "animationEvents": [{
                "type": "PlaySoundById", "eventTimestamp": 0.04,
                "eventParams": [{"parameterName": "id", "value": "animation"}]
            }] }, "attack2": { "animationEvents": [{
                "type": "PlaySoundById", "eventTimestamp": 0.0,
                "eventParams": [{"parameterName": "id", "value": "sustained"}]
            }] } }
        }))));
        let fixture = [
            ("world", "sfx", 1, [0.25, 0.0]),
            ("audition", "sfx/monster_hd", 1, [0.0, 0.25]),
            ("animation", "sfx/monster_hd", 0, [0.125, 0.0]),
            ("reaction", "sfx/monster_hd", 0, [0.25, 0.0]),
            ("sustained", "sfx/monster_hd", 1, [0.125, 0.0]),
            ("menu", "sfx/cursor-ui_hd", 0, [0.0, 0.125]),
            ("block_weapon_1", "sfx/combat/impacts_hd", 0, [0.2, 0.0]),
            ("block_arrow_1", "sfx/combat/impacts_hd", 0, [0.0, 0.3]),
        ];
        let mut rows = "Sound	*Index	Redirect	Channel	FileName	IsMusic	Volume Min	Volume Max	Pitch Min	Pitch Max	Group Size	Group Weight	Loop	Fade In	Fade Out	Stream	Is2D
".to_owned();
        for (i, (name, channel, looped, _)) in fixture.iter().enumerate() {
            let fade = if name.starts_with("block_") || *name == "sustained" { 0 } else { 100 };
            rows.push_str(&format!("{name}	{i}		{channel}	{name}.flac	0	255	255	100	100	1	1	{looped}	0	{fade}	0	1
"));
        }
        a.bank = Bank::from_tables(&Tsv::parse(rows.as_bytes()), &serde_json::json!({"channels": [
            {"id":"sfx", "volume":1.0},
            {"id":"sfx/combat", "volume":1.0, "parentid":"sfx"},
            {"id":"sfx/combat/impacts_hd", "volume":1.0, "parentid":"sfx/combat"},
            {"id":"sfx/monster_hd", "volume":1.0, "parentid":"sfx"},
            {"id":"sfx/cursor-ui_hd", "volume":1.0, "parentid":"sfx"}
        ]})).unwrap();
        for (row, _, _, sample) in fixture {
            let path = a.bank.row_named(row).unwrap().paths()[0].clone();
            a.clips.insert(path.clone(), Arc::new(Clip {
                path, rate: CAPTURE_RATE, source_channels: 2, frames: vec![sample; 1200].into_boxed_slice(),
            }));
        }
        let wav = std::env::temp_dir().join("sound-bestiary-test.wav");
        let out = a.mixer.lock().unwrap().tap(8);
        a.sink = Sink::Capture(Capture::create(&wav, CAPTURE_RATE).unwrap(), a.mixer.lock().unwrap().tap(8));
        let original = (enabled(), music::sound_volume(), music::paused(), music::music_enabled(),
            category_volume(Category::Sfx), category_volume(Category::Monsters), category_volume(Category::Ui), category_volume(Category::Combat));
        struct Restore((bool, u8, bool, bool, u8, u8, u8, u8));
        impl Drop for Restore {
            fn drop(&mut self) {
                let (on, sound, pause, song, sfx, monsters, ui, combat) = self.0;
                overlay_audio(false, false, 0);
                AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);
                set_enabled(on);
                music::set_sound_volume(sound);
                music::set_paused(pause);
                music::set_music_enabled(song);
                set_category_volume(Category::Sfx, sfx);
                set_category_volume(Category::Monsters, monsters);
                set_category_volume(Category::Ui, ui);
                set_category_volume(Category::Combat, combat);
            }
        }
        let _restore = Restore(original);
        set_enabled(true);
        music::set_sound_volume(100);
        music::set_paused(false);
        music::set_music_enabled(false);
        set_category_volume(Category::Sfx, 100);
        set_category_volume(Category::Monsters, 100);
        set_category_volume(Category::Ui, 100);
        set_category_volume(Category::Combat, 100);
        a.play("world before pause", "world").unwrap();
        a.pending.push((0.14, Then::Start { what: "stale world cue".into(), name: "world".into(), stop_after: None, travel: None }));
        AUDIO.with(|s| *s.borrow_mut() = State::On(Box::new(a)));

        let screen = |paused, bestiary, serial| {
            overlay_audio(paused, bestiary, serial);
            music::set_paused(paused);
        };
        let pose = |t| {
            *PREVIEW_UNIT.lock().unwrap() = Some(BestiarySoundFrame {
                serial: 0,
                block: None,
                clip: units::UnitClip {
                    id: crate::bestiary_view::PREVIEW_ID, monstats: "preview_fixture".into(), hd_dir: "preview_fixture".into(),
                    clip: "gethit".into(), t, dur: 0.16, looped: true, world: [0.0; 3],
                },
            });
        };
        let block = || {
            with(|audio| audio.tick([0.0; 3], 0.041));
            let frames = out.try_iter().last().expect("mixed PCM");
            assert_eq!(frames.channels, 2);
            let peak = |ch| frames.samples.iter().skip(ch).step_by(2).fold(0.0_f32, |p, s| p.max(s.abs()));
            let last = &frames.samples[frames.samples.len() - 2..];
            ([peak(0), peak(1)], [last[0], last[1]])
        };
        let close = |actual: f32, expected: f32| assert!((actual - expected).abs() < 0.001, "PCM {actual} expected {expected}");

        close(block().0[0], 0.25);
        screen(true, false, 0);
        ui_sound("menu");
        let (p, _) = block();
        close(p[0], 0.0);
        close(p[1], 0.125);
        screen(true, true, 1);
        bestiary_audition("audition");
        pose(0.0);
        let (p, _) = block();
        close(p[0], 0.0);
        close(p[1], 0.25);
        pose(0.04);
        close(block().0[0], 0.125); // first HD marker, during the pause
        pose(0.081);
        close(block().0[0], 0.25); // HitDelay, on the preview clock

        music::set_sound_volume(50);
        set_category_volume(Category::Monsters, 40);
        let (_, end) = block();
        close(end[1], 0.05); // master * category * audition, once each
        set_enabled(false);
        close(block().0[1], 0.0);
        set_enabled(true);
        pose(0.0);
        close(block().1[1], 0.05);
        pose(0.04);
        close(block().0[0], 0.025); // next animation loop
        bestiary_audition("audition"); // cancelled before consumption
        screen(true, false, 2);
        close(block().0[0], 0.0); // the next delayed reaction was cancelled
        close(block().0[1], 0.0); // audition loop was cancelled even with a long fade-out
        screen(true, true, 3);
        close(block().0[1], 0.0); // fresh session
        bestiary_audition("audition");
        close(block().0[1], 0.05);
        bestiary_audition("animation");
        bestiary_audition("audition");
        let (p, _) = block();
        close(p[0], 0.0); // the superseded pick never started
        close(p[1], 0.05); // replay replaced the old loop immediately, despite its long fade
        let select_clip = |serial, clip: &str| {
            pose(0.);
            let mut preview = PREVIEW_UNIT.lock().unwrap();
            let frame = preview.as_mut().unwrap();
            frame.serial = serial;
            frame.clip.clip = clip.into();
        };
        select_clip(100, "attack2");
        close(block().0[0], 0.025);
        select_clip(100, "neutral");
        close(block().0[0], 0.025); // the same skill can recover to neutral
        select_clip(101, "neutral");
        let (p, _) = block();
        close(p[0], 0.0); // the prior selection's animation voice has retired
        close(p[1], 0.05); // its independent Sounds audition is still playing
        screen(true, true, 5); // close and reopen within one UI update
        close(block().0[1], 0.0);
        bestiary_audition("audition");
        close(block().0[1], 0.05);
        screen(true, true, 6);
        bestiary_skill_frame(Some(270));
        let launch = |serial, token, name: &str| bestiary_skill_sound(serial, BestiarySkillSound::StartTravel { token, name: name.into(), world: [0.; 3] });
        let end = |token| bestiary_skill_sound(270, BestiarySkillSound::EndTravel { token });
        launch(269, 1, "animation"); // a stale selection's cue cannot be consumed
        launch(270, 1, "audition");
        launch(270, 1, "audition");
        close(block().0[1], 0.05); // duplicate token admits one voice
        with(|audio| assert_eq!(audio.preview.skill.voices.len(), 1));
        let mut voice = 0;
        with(|audio| voice = audio.preview.skill.travel[&1].voice.unwrap());
        end(1);
        launch(270, 2, "animation");
        end(2);
        close(block().0[0], 0.025); // one-shot travel still plays at its contact
        with(|audio| assert!(!audio.mixer.lock().unwrap().joinable(voice))); // original loop started fading
        with(|audio| {
            audio.scope = VoiceScope::Bestiary;
            let spec = VoiceSpec { gain: 1.0, pitch_percent: 100, fade_in_ticks: 0, fade_out_ticks: 0, looped: true, loop_start: 0, is_2d: true, bus: audio.bus_for("sfx") };
            let pending = audio.reserve(spec, 1).unwrap();
            audio.preview.skill.travel.insert(3, SkillTravel { voice: Some(pending), world: [0.; 3], puff_tick: None });
            audio.preview.skill.voices.insert(pending);
            audio.scope = VoiceScope::Gameplay;
            voice = pending;
        });
        end(3);
        block();
        with(|audio| assert!(!audio.mixer.lock().unwrap().pending(voice)));
        bestiary_skill_frame(None);
        bestiary_skill_frame(Some(270));
        launch(270, 1, "audition");
        block(); // same selected skill, a fresh stage execution and token sequence
        with(|audio| {
            assert_eq!(audio.preview.skill.travel.keys().copied().collect::<Vec<_>>(), [1]);
            let voice = audio.preview.skill.travel[&1].voice.unwrap();
            assert!(audio.mixer.lock().unwrap().joinable(voice));
        });
        bestiary_skill_sound(270, BestiarySkillSound::OneShot { name: "animation".into(), world: [0.; 3] });
        bestiary_skill_sound(270, BestiarySkillSound::CancelSkill);
        close(block().0[0], 0.0);
        launch(270, 4, "animation");
        bestiary_skill_frame(None);
        close(block().0[0], 0.0);
        screen(false, false, 7); // direct unpause from Bestiary
        for _ in 0..5 {
            let (p, _) = block();
            close(p[0], 0.0);
            close(p[1], 0.0);
        }
        with(|audio| assert!(audio.play("fresh gameplay", "world").is_some()));
        close(block().0[0], 0.125);

        let shield_pose = |serial, event| {
            *PREVIEW_UNIT.lock().unwrap() = Some(BestiarySoundFrame {
                serial,
                block: event,
                clip: units::UnitClip {
                    id: crate::bestiary_view::PREVIEW_ID, monstats: "preview_fixture".into(), hd_dir: "preview_fixture".into(),
                    clip: "block".into(), t: 0.0, dur: 0.16, looped: true, world: [0.0; 3],
                },
            });
        };
        screen(true, true, 7);
        with(|audio| audio.block_selector = Selector::new(42, 2767));
        let mut variants = [false; 2];
        for cycle in (0..16).chain([23]) {
            shield_pose(1, Some(cycle));
            let (peak, _) = block();
            let variant = usize::from(peak[1] > 0.0);
            close(peak[variant], [0.1, 0.15][variant]); // original row's fixture, scaled by global gain
            close(peak[1 - variant], 0.0); // one draw, even after skipping cycles
            variants[variant] = true;
            assert_eq!(block().0, [0.0; 2]); // repeated render sample
        }
        assert_eq!(variants, [true; 2]); // draws reached both source groups
        set_category_volume(Category::Combat, 40);
        assert_eq!(block().0, [0.0; 2]); // let the mixer's live gain ramp settle
        shield_pose(2, Some(0));
        let (peak, _) = block();
        let variant = usize::from(peak[1] > 0.0);
        close(peak[variant], [0.04, 0.06][variant]); // combat volume on an item/preview restart
        set_enabled(false);
        shield_pose(3, Some(0));
        assert_eq!(block().0, [0.0; 2]);
        set_enabled(true);
        close(block().0[0], 0.0); // no replay after unmute
        with(|audio| {
            for row in ["block_weapon_1", "block_arrow_1"] {
                let path = audio.bank.row_named(row).unwrap().paths()[0].clone();
                let clip = audio.clips.get(&path).unwrap();
                let long = Clip {
                    path: path.clone(), rate: clip.rate, source_channels: clip.source_channels,
                    frames: vec![clip.frames[0]; CAPTURE_RATE as usize].into_boxed_slice(),
                };
                audio.clips.insert(path, Arc::new(long));
            }
        });
        shield_pose(4, Some(0));
        assert_ne!(block().0, [0.0; 2]);
        shield_pose(5, None);
        assert_eq!(block().0, [0.0; 2]); // cut the active shield voice on a shieldless preview
        shield_pose(6, Some(0));
        assert_ne!(block().0, [0.0; 2]);
        screen(false, false, 8);
        assert_eq!(block().0, [0.0; 2]); // cut the active shield voice on exit
    }

    #[test]
    fn cow_sounds_capture() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::var("D2R_AUDIO_TEST_WAV").unwrap_or_else(|_| std::env::temp_dir().join("sound-mon-cows.wav").display().to_string());
        let mut a = match Audio::open(Kind::Capture(wav.clone())) {
            Ok(a) => a,
            Err(e) => panic!("open: {e}"),
        };
        let player = [1000.0f32, 0.0, 1000.0];
        let (cow_a, cow_b) = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            let a = r.spawn(k, [1020.0, 0.0, 980.0], 0.0);
            let b = r.spawn(k, [960.0, 0.0, 1040.0], 0.0);
            r.set_mode(b, UnitMode::Neutral);
            r.unit_mut(a).unwrap().hp = 2;
            (a, b)
        });
        let dt = 1.0f32 / 60.0;
        for frame in 0..(14 * 60) {
            let t = frame as f32 * dt;
            with_units(|r| {
                if frame == 120 {
                    r.set_mode(cow_a, UnitMode::Attack1);
                }
                if frame == 210 {
                    r.damage(cow_a, 1, "Fire Bolt", Some("firebolt"));
                }
                if frame == 300 {
                    r.damage(cow_a, 1, "Charged Bolt", Some("chargedbolt"));
                }
                // Cow A walks back to the player's side while it is walking.
                if let Some(u) = r.unit_mut(cow_a) {
                    if u.mode == UnitMode::Walk && t > 0.0 {
                        u.pos[0] -= 2.0 * dt;
                        u.pos[2] += 2.0 * dt;
                    }
                }
                r.advance(dt);
            });
            a.tick(player, dt);
        }
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, g) in &h {
            eprintln!("start {t:.3}s {e} -> {s} gains {g:?}");
        }
        let at = |pat: &str| h.iter().filter(|(_, e, s, _)| e.contains(pat) || s.contains(pat)).map(|(t, ..)| *t).collect::<Vec<_>>();
        let first = |pat: &str| at(pat).first().copied().unwrap_or_else(|| panic!("no start of {pat}"));
        // Walk cues 0.1 / 0.5 s of each 0.8 s cycle (cow A from 0 to 2 s).
        // audio-followups 2026-12-11: with no layer map at the cows the step takes the classic path when it is on
        // (`footstep classic (cat 1, base ...)`, the class-0 step) and the as-written path when it is off
        // (`footstep (cat 1)`); both are the category 1 cue this checks. The viewer's copy matched only the second
        // label, which the classic path (default on) never prints.
        let steps: Vec<f64> = h.iter().filter(|(_, e, ..)| e.contains("footstep") && e.contains("(cat 1")).map(|(t, ..)| *t).collect();
        assert!(steps.len() >= 4 && (steps[0] - 0.1).abs() < 0.02, "{steps:?}");
        // Attack at 2.0 s: voice at once, weapon 0.233 s later (HD cue, no legacy delay).
        let voice = first("attack voice (cat 3");
        let weapon = first("weapon (cat 2");
        assert!((voice - 2.0).abs() < 0.03 && (weapon - voice - 0.2333).abs() < 0.03, "{voice} {weapon}");
        // Hit at 3.5 s: firebolt HitSound now, moo_hit 2 frames (0.08 s) later.
        let impact = first("hit by Fire Bolt firebolt HitSound");
        let hurt = first("HitSound (HitDelay 2)");
        assert!((impact - 3.5).abs() < 0.03 && (hurt - impact - 0.08).abs() < 0.03, "{impact} {hurt}");
        // Death at 5.0 s: moo_death 1 frame later, body fall at 0.267 s of the death clip.
        let death = first("DeathSound (DeaDelay 1)");
        let fall = first("bodyfall_heavy");
        assert!((death - 5.04).abs() < 0.03 && (fall - 5.0 - 0.2667).abs() < 0.03, "{death} {fall}");
        // Incoming impacts by hit class: Fire Bolt (missile class 0, skill EType fire -> 0x2D) gives
        // impact_fire_1 at the hit; the killing Charged Bolt (missiles.txt HitClass 64 = 0x40,
        // lightning, no weapon nibble) impact_lightning_1 at the death.
        let fire = h.iter().find(|(_, e, ..)| e.contains("get-hit impact (hit class 0x2d")).expect("fire impact at the hit");
        assert!((fire.0 - 3.5).abs() < 0.03 && fire.2.starts_with("impact_fire"), "{fire:?}");
        assert_eq!(at("get-hit impact").len(), 1, "{:?}", at("get-hit impact"));
        let zap = h.iter().find(|(_, e, ..)| e.contains("death impact (hit class 0x40")).expect("lightning impact at the death");
        assert!((zap.0 - 5.0).abs() < 0.03 && zap.2.starts_with("impact_lightning"), "{zap:?}");
        // Positions: cow A started screen right (louder right), cow B idles screen left.
        let ga = h.iter().find(|(_, e, ..)| e.contains("footstep")).and_then(|x| x.3).expect("positioned footstep");
        assert!(ga[1] > ga[0], "{ga:?}");
        let neutral: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("neutral (NeuTime")).collect();
        eprintln!("neutral starts {neutral:?}");
        assert!(!neutral.is_empty(), "no neutral voice in 14 s");
        assert!(neutral.iter().all(|(t, ..)| *t >= 6.0), "NeuTime 150 frames after spawn");
        let gb = neutral[0].3.expect("positioned neutral");
        assert!(gb[0] > gb[1], "{gb:?}");
        eprintln!("capture {wav}");
    }

    /// monster PlayerAttacked: blade swing impact (Hell Bovine HitClass 3) at once, the Sorceress
    /// hurt voice 2 ticks later; a second hit while it plays gets the impact only. Fails without a game.
    #[test]
    fn player_get_hit_sounds() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        HISTORY.lock().unwrap().clear();
        let wav = std::env::temp_dir().join("sound-player-hit.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        let player = [3000.0f32, 0.0, 3000.0];
        let cow = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            r.spawn(k, [3008.0, 0.0, 3000.0], 0.0)
        });
        let dt = 1.0f32 / 60.0;
        for frame in 0..(6 * 60) {
            with_units(|r| {
                if frame == 60 || frame == 72 || frame == 240 {
                    r.player_attacked(cow, std::f32::consts::PI, true, player);
                }
                r.advance(dt);
            });
            a.tick(player, dt);
        }
        drop(a);
        with_units(|r| r.remove(cow));
        let h = HISTORY.lock().unwrap().clone();
        let at = |pat: &str| h.iter().filter(|(_, e, ..)| e.contains(pat)).map(|(t, _, s, _)| (*t, s.clone())).collect::<Vec<_>>();
        let imp = at("player get-hit impact");
        let hurt = at("player hurt voice");
        eprintln!("impacts {imp:?}\nhurt {hurt:?}");
        assert_eq!(imp.len(), 3, "{imp:?}");
        assert!(imp.iter().all(|(_, s)| s.starts_with("impact_blade_swing")), "{imp:?}");
        assert!((imp[0].0 - 1.0).abs() < 0.03 && (imp[2].0 - 4.0).abs() < 0.03, "{imp:?}");
        assert_eq!(hurt.len(), 2, "{hurt:?}");
        assert!((hurt[0].0 - 1.08).abs() < 0.03 && (hurt[1].0 - 4.08).abs() < 0.03, "{hurt:?}");
        assert!(hurt.iter().all(|(_, s)| s.starts_with("sorceress_gethit")), "{hurt:?}");
    }

    /// A cow hit on the Diablo avatar plays his own monsounds `HitSound` (after `HitDelay`), never the
    /// Sorceress hurt voice; the hit-class impact stays. Fails without an installed game.
    #[test]
    fn diablo_avatar_get_hit_voice() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        HISTORY.lock().unwrap().clear();
        let wav = std::env::temp_dir().join("sound-diablo-hit.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        let row = a.mon_row(DIABLO_MONSTATS).expect("monsounds diablo row");
        let (want, delay) = (row.hit.clone().expect("diablo HitSound"), row.hit_delay);
        a.anim_avatar = Some(AvatarId::Diablo);
        let player = [3000.0f32, 0.0, 3000.0];
        let cow = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            r.spawn(k, [3008.0, 0.0, 3000.0], 0.0)
        });
        let dt = 1.0f32 / 60.0;
        for frame in 0..(3 * 60) {
            with_units(|r| {
                if frame == 60 {
                    r.player_attacked(cow, std::f32::consts::PI, true, player);
                }
                r.advance(dt);
            });
            a.anim_avatar = Some(AvatarId::Diablo);
            a.tick(player, dt);
        }
        drop(a);
        with_units(|r| r.remove(cow));
        let h = HISTORY.lock().unwrap().clone();
        let at = |pat: &str| h.iter().filter(|(_, e, ..)| e.contains(pat)).map(|(t, _, s, _)| (*t, s.clone())).collect::<Vec<_>>();
        let (imp, mine, sorc) = (at("player get-hit impact"), at("Diablo avatar get-hit HitSound"), at("player hurt voice"));
        eprintln!("diablo HitSound {want} HitDelay {delay}
impacts {imp:?}
diablo {mine:?}
sorceress {sorc:?}");
        assert_eq!(imp.len(), 1, "{imp:?}");
        assert!(sorc.is_empty(), "{sorc:?}");
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert!((mine[0].0 - (1.0 + delay as f64 / COUNTER_HZ)).abs() < 0.03, "{mine:?}");
    }

    /// load: with async loading (a device run), an uncached file is not read on the calling thread: the
    /// voice is reserved, starts when the loader delivers, the clip is cached for the next request, and a
    /// voice stopped while it loads never starts. Fails without a game.
    #[test]
    fn load_uncached_file_loads_off_the_calling_thread() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        assert!(async_load_switch(None) && async_load_switch(Some("1")) && !async_load_switch(Some("0")) && !async_load_switch(Some("off")));
        HISTORY.lock().unwrap().clear();
        let wav = std::env::temp_dir().join("sound-load.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        assert!(!a.async_load, "capture runs load on the calling thread (sim-time determinism)");
        a.async_load = true; // as with a sound device
        a.pre.on = false; // preload has its own test
        let p = [1000.0f32, 0.0, 1000.0];
        a.tick(p, 1.0 / 60.0);
        let name = "cursor_scroll_hd";
        let t0 = std::time::Instant::now();
        let id = a.play("load test", name).expect("reserved");
        let asked_ms = t0.elapsed().as_secs_f64() * 1e3;
        assert!(a.mixer.lock().unwrap().pending(id), "the voice waits for its file");
        assert!(HISTORY.lock().unwrap().is_empty(), "nothing started on the calling thread");
        let mut ticks = 0;
        while a.mixer.lock().unwrap().pending(id) && ticks < 500 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            a.tick(p, 1.0 / 60.0);
            ticks += 1;
        }
        let started: Vec<String> = HISTORY.lock().unwrap().iter().map(|(_, e, s, _)| format!("{e} {s}")).collect();
        eprintln!("load: request {asked_ms:.2} ms on the calling thread, started after {ticks} ticks: {started:?}");
        assert!(!a.mixer.lock().unwrap().pending(id) && a.mixer.lock().unwrap().playing(id), "filled and playing");
        assert_eq!(started.len(), 1, "{started:?}");
        // The decoded clip is cached: the next request starts at once.
        let again = a.play("load test", name).expect("started");
        assert!(!a.mixer.lock().unwrap().pending(again), "a cached clip starts without the loader");
        // A voice stopped while it loads is not started later.
        a.clips.clear();
        let gone = a.play("load test", name).expect("reserved");
        a.mixer.lock().unwrap().stop(gone);
        for _ in 0..300 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            a.tick(p, 1.0 / 60.0);
            if a.load.as_ref().is_some_and(|l| l.waiting.is_empty()) {
                break;
            }
        }
        assert!(!a.mixer.lock().unwrap().playing(gone));
        drop(a);
    }

    /// bug 3: the connected client's area tick plays the level's ambience bed and song for the
    /// server's level while the hosted Bestiary half is paused, switches with the level, and stops without one.
    /// Fails without a game.
    #[test]
    fn host_area_tick_plays_the_server_levels_ambience_and_song() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-area.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        a.pause_gameplay(true); // the client's Bestiary half runs paused
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0 / 60.0;
        a.host_area_tick(p, dt, Some(1)); // Rogue Encampment
        let bed = a.area.as_ref().map(|x| (x.level, x.bed.is_some()));
        assert_eq!(bed, Some((1, true)), "the town's ambience bed plays under the paused Bestiary half");
        assert_eq!(a.music.level(), Some(1), "the town's song is selected");
        let t = a.time;
        a.tick(p, dt); // the paused Bestiary tick neither advances the area clock nor drops the bed
        assert_eq!(a.time, t);
        assert!(a.area.as_ref().is_some_and(|x| x.level == 1 && x.bed.is_some()));
        a.host_area_tick(p, dt, Some(2)); // Blood Moor
        assert_eq!(a.area.as_ref().map(|x| x.level), Some(2));
        assert_eq!(a.music.level(), Some(2));
        a.host_area_tick(p, dt, None);
        assert!(a.area.is_none(), "no level: the bed stops");
        drop(a);
    }

    /// On the host's mixer (the connected client: no `tick` outside the Bestiary page), the
    /// area tick alone keeps the town song's stream fed. The device side is simulated by pulling one tick of frames
    /// per area tick; five seconds of the song (well past the one second decoded at its start) mix without a single
    /// underrun frame. Fails without a game.
    #[test]
    fn host_area_tick_keeps_the_song_stream_fed() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true); // the client's Bestiary half runs paused
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let frames = 48_000 / 60;
        let mut out = vec![0.0f32; 2 * frames];
        let (mut streamed, mut started) = (0usize, None);
        let wall = std::time::Instant::now();
        while streamed < 5 * 60 && wall.elapsed().as_secs() < 60 {
            a.host_area_tick(p, dt, Some(1)); // Rogue Encampment
            let mut m = mixer.lock().unwrap();
            m.render(&mut out, 2);
            let has_stream = a.music.voice().is_some_and(|id| m.file_position(id).is_some());
            drop(m);
            if has_stream {
                started.get_or_insert(wall.elapsed());
                streamed += 1;
            } else if started.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(2)); // the song's file loads off this thread
            }
        }
        assert!(started.is_some(), "the town song started on the host's mixer");
        assert_eq!(streamed, 5 * 60, "the song's voice stayed alive for five seconds");
        let m = mixer.lock().unwrap();
        assert_eq!(m.stats.underrun_frames, 0, "the area tick kept the song's stream ahead of the mix");
        drop(m);
        drop(a);
    }

    /// On the host's mixer (the connected client: no `tick` outside the Bestiary page, the
    /// Bestiary half paused) the area tick alone starts the published map emitters near the focus, rejects a far one,
    /// and stops them when the world closes (`level` None). Fails without a game.
    #[test]
    fn host_area_tick_plays_the_map_emitters() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true); // the client's Bestiary half runs paused
        let p = [1000.0f32, 0.0, 1000.0];
        let em = |key: &str, id: &str, at: [f32; 3]| MapEmitter { key: key.into(), audio_id: id.into(), delay: [0.0, 0.0], force_no_random: false, position: at };
        publish_emitters(vec![
            em("1:0:0", "emitter_object_river_hd", [p[0] + 6.0, 0.0, p[2] + 4.0]),
            em("1:1:0", "event_windy_tree_loop_hd1", [p[0] + 2000.0, 0.0, p[2]]),
        ]);
        let voice = |a: &Audio, k: &str| a.emitters.get(k).and_then(|s| s.voice);
        let dt = 1.0f32 / 60.0;
        let wall = std::time::Instant::now();
        while voice(&a, "1:0:0").is_none() && wall.elapsed().as_secs() < 30 {
            a.host_area_tick(p, dt, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let river = voice(&a, "1:0:0").expect("the near river emitter started on the host's area tick");
        assert!(voice(&a, "1:1:0").is_none(), "the far emitter is rejected");
        for _ in 0..30 {
            a.host_area_tick(p, dt, Some(1));
        }
        assert_eq!(voice(&a, "1:0:0"), Some(river), "the river keeps one voice");
        a.host_area_tick(p, dt, None);
        a.host_area_tick(p, dt, None);
        assert!(a.emitters.is_empty(), "the world closed: the emitter list is empty");
        assert!(!mixer.lock().unwrap().joinable(river), "the river's voice stopped");
        publish_emitters(vec![]);
        drop(a);
    }

    /// Prove actual mixed stereo PCM output (NOT just log lines)
    /// when `host_area_tick` runs with `async_load = true` (exact live connected-client path) and
    /// `Mixer::render` pulls stereo PCM like WASAPI — without `Mixer::pull` hiding a missing `pump()`.
    /// Checks Act I (Rogue Encampment: 8-ch `town1_hd.flac` + `wilderness_day_2_hd.flac`), Act II
    /// (Lut Gholein: 8-ch `town2_hd.flac` + `desertday_hd.flac`), Acts III–V towns, AND Alt-Tab
    /// occluded 250 ms pumping with zero underruns and non-silent stereo RMS for both music and ambience.
    /// Fails without a game.
    #[test]
    fn host_area_tick_produces_audible_stereo_pcm_across_acts_and_alt_tab() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let _ = d2r_assets::gamefiles::init_from_env();
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(d2r_audio::mix::Mixer::new(48_000, [8, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        assert!(a.async_load, "live hosted client uses async loader");
        a.pause_gameplay(true);
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let step_frames = (48_000.0 * f64::from(dt)).round() as usize;
        let mut buf = vec![0.0f32; step_frames * 2];

        let run_level = |a: &mut Audio, mixer: &std::sync::Arc<std::sync::Mutex<d2r_audio::mix::Mixer>>, buf: &mut [f32], level: i64, seconds: usize| -> (f64, u64) {
            // Wait up to 5 s wall time for off-thread async ambience load & music fetch to complete,
            // ticking `host_area_tick` so `poll_loads()` and `music_ready()` drain them.
            let wait_start = std::time::Instant::now();
            a.host_area_tick(p, dt, Some(level));
            while wait_start.elapsed() < std::time::Duration::from_secs(5) {
                let pending_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|b| b.1)).is_some_and(|v| mixer.lock().unwrap().pending(v));
                let active = mixer.lock().unwrap().active();
                if !pending_bed && active >= 2 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                a.host_area_tick(p, dt, Some(level));
            }
            let mut sum_sq = 0.0f64;
            let mut samples = 0usize;
            for f in 0..(seconds * 60) {
                a.host_area_tick(p, dt, Some(level));
                buf.fill(0.0);
                mixer.lock().unwrap().render(buf, 2);
                // Measure seconds 2..seconds (strictly past STREAM_AHEAD_S = 1.0 s!).
                if f >= 120 {
                    for &s in buf.iter() {
                        sum_sq += f64::from(s) * f64::from(s);
                    }
                    samples += buf.len();
                }
            }
            let rms = (sum_sq / samples.max(1) as f64).sqrt();
            let underruns = mixer.lock().unwrap().stats.underrun_frames;
            (rms, underruns)
        };

        // 1. Act I Rogue Encampment (level 1): verify ambience leaves Pending AND music + ambience render non-silent past 2s.
        let (a1_rms, a1_underruns) = run_level(&mut a, &mixer, &mut buf, 1, 4);
        let a1_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|b| b.1));
        assert!(a1_bed.is_some(), "Act I ambience bed voice created");
        assert!(!mixer.lock().unwrap().pending(a1_bed.unwrap()), "Act I ambience bed must finish async load and leave Pending");
        assert!(mixer.lock().unwrap().playing(a1_bed.unwrap()), "Act I ambience bed must be playing");
        assert_eq!(a1_underruns, 0, "Act I must have zero stream underruns past STREAM_AHEAD_S");
        assert!(a1_rms > 0.005, "Act I stereo PCM RMS past 2s must be audible, got {a1_rms:.6}");

        // Verify Act I ambience alone (mute Music class) and music alone (mute Sound class) are BOTH non-silent!
        {
            let mut m = mixer.lock().unwrap();
            m.set_class_gains(1.0, 0.0); // ambience only
        }
        let mut amb_sq = 0.0f64;
        for _ in 0..60 {
            a.host_area_tick(p, dt, Some(1));
            buf.fill(0.0);
            mixer.lock().unwrap().render(&mut buf, 2);
            for &s in &buf { amb_sq += f64::from(s) * f64::from(s); }
        }
        let amb_rms = (amb_sq / (60 * buf.len()) as f64).sqrt();
        assert!(amb_rms > 0.001, "Act I ambience-only stereo PCM RMS must be audible, got {amb_rms:.6}");

        {
            let mut m = mixer.lock().unwrap();
            m.set_class_gains(0.0, 1.0); // music only
        }
        let mut mus_sq = 0.0f64;
        for _ in 0..60 {
            a.host_area_tick(p, dt, Some(1));
            buf.fill(0.0);
            mixer.lock().unwrap().render(&mut buf, 2);
            for &s in &buf { mus_sq += f64::from(s) * f64::from(s); }
        }
        let mus_rms = (mus_sq / (60 * buf.len()) as f64).sqrt();
        assert!(mus_rms > 0.003, "Act I music-only (8-ch town1_hd) stereo PCM RMS must be audible, got {mus_rms:.6}");
        mixer.lock().unwrap().set_class_gains(1.0, 1.0);

        // 2. Act II Lut Gholein (level 40): switch towns, verify 8-ch town2_hd + desertday_hd both audible.
        let (a2_rms, a2_underruns) = run_level(&mut a, &mixer, &mut buf, 40, 4);
        let a2_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|b| b.1));
        assert!(a2_bed.is_some(), "Act II ambience bed voice created");
        assert!(!mixer.lock().unwrap().pending(a2_bed.unwrap()), "Act II ambience bed must leave Pending");
        assert_eq!(a2_underruns, 0, "Act II must have zero stream underruns");
        assert!(a2_rms > 0.005, "Act II stereo PCM RMS past 2s must be audible, got {a2_rms:.6}");

        // 3. Alt-Tab occluded cadence (250 ms ticks for 2 s while WASAPI pulls continuous 48 kHz stereo):
        let mut tab_sq = 0.0f64;
        let mut tab_samples = 0usize;
        let mut tab_buf = vec![0.0f32; 12_000 * 2]; // 250 ms @ 48 kHz stereo
        for _ in 0..8 {
            a.host_area_tick(p, 0.25, Some(40));
            tab_buf.fill(0.0);
            mixer.lock().unwrap().render(&mut tab_buf, 2);
            for &s in &tab_buf { tab_sq += f64::from(s) * f64::from(s); }
            tab_samples += tab_buf.len();
        }
        let tab_rms = (tab_sq / tab_samples as f64).sqrt();
        let tab_underruns = mixer.lock().unwrap().stats.underrun_frames;
        assert_eq!(tab_underruns, 0, "Alt-Tab 250 ms pump must have zero underruns");
        assert!(tab_rms > 0.005, "Alt-Tab Act II stereo PCM RMS must stay audible, got {tab_rms:.6}");

        // 4. Acts III, IV, V towns (levels 75, 103, 109): all non-silent past 2s with zero underruns.
        for town_lvl in [75i64, 103, 109] {
            let (rms, underruns) = run_level(&mut a, &mixer, &mut buf, town_lvl, 3);
            assert_eq!(underruns, 0, "Town level {town_lvl} must have zero underruns");
            assert!(rms > 0.002, "Town level {town_lvl} stereo PCM RMS must be audible, got {rms:.6}");
        }

        eprintln!(
            "host_area_tick PCM proof OK: Act1 rms={a1_rms:.4} (amb={amb_rms:.4}, mus={mus_rms:.4}), Act2 rms={a2_rms:.4}, AltTab rms={tab_rms:.4}, underruns=0"
        );
        drop(a);
    }

    /// preload: a registry kind's monster sounds and the castable skills' sounds are decoded on the loader
    /// thread after a tick that only queues them (no file read on the calling thread); a later play of a
    /// preloaded sound starts at once from the cache; a play request is served before queued preloads.
    /// Fails without a game.
    #[test]
    fn refused_ambient_event_by_its_interval_once_voices_end() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-refused.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        a.test_level = Some(2); // Blood Moor (levels.txt Id 2)
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0 / 75.0; // Simulate 75 frames per second.
        let ambient = || HISTORY.lock().map(|h| h.iter().filter(|e| e.1 == "ambient event").count()).unwrap_or(0);
        if let Ok(mut h) = HISTORY.lock() {
            h.clear();
        }
        a.tick(p, dt);
        // Simulate a pause hold that persists after the menu closes.
        // Set after the first tick: that tick's music options step writes the pause seam's value (false)
        // into the mixer once, which would clear a hold set before it.
        a.mixer.lock().unwrap().hold_sound = true;
        let event = a.area.as_ref().and_then(|x| x.plan.event.clone()).expect("Blood Moor has an ambient event");
        let mut filled = 0;
        while a.play("fill (held voices)", &event).is_some() && filled < 100 {
            filled += 1; // Held voices never finish, so the event's voice class fills up.
        }
        let rejected0 = a.mixer.lock().unwrap().stats.rejected;
        let frames_min = (60.0 / dt) as usize;
        for _ in 0..frames_min {
            a.tick(p, dt);
        }
        let held_rejected = a.mixer.lock().unwrap().stats.rejected - rejected0;
        let held_lines = a.refused.lines;
        let held_starts = ambient();
        let delay = a.area.as_ref().map(|x| x.plan.event_delay).unwrap_or(0);
        // The pause released (the hook-ui-pause-release fix): voices advance and end again.
        a.mixer.lock().unwrap().hold_sound = false;
        for _ in 0..frames_min {
            a.tick(p, dt);
        }
        let s0 = ambient();
        let r0 = a.mixer.lock().unwrap().stats.rejected;
        for _ in 0..(5 * frames_min) {
            a.tick(p, dt);
        }
        let free_starts = ambient() - s0;
        let free_rejected = a.mixer.lock().unwrap().stats.rejected - r0;
        eprintln!(
            "refused: held minute ({filled} voices of {event} filled the cap): {held_rejected} refused starts, {held_starts} ambient starts, {held_lines} refusal log lines; released, 5 minutes: {free_starts} ambient event starts ({:.1}/min; event delay {delay} counter ticks at 25 Hz = {:.1} s +- 1/3), {free_rejected} refused",
            free_starts as f64 / 5.0,
            delay as f64 / 25.0
        );
        assert!(delay > 0 && held_rejected as usize > frames_min / 2, "the full cap refuses the event at every update (source rule)");
        assert!(held_lines <= 3 + 6 + 2, "one line per refused sound name plus one summary per 10 s: {held_lines}");
        assert_eq!(free_rejected, 0, "voices end again once the pause hold is released");
        // 25 Hz counter: one start per drawn delay (D - D/3 .. D + D/3 ticks).
        let lo = (5.0 * 60.0 * 25.0 / (delay as f64 * 4.0 / 3.0)).floor() as usize;
        let hi = (5.0 * 60.0 * 25.0 / (delay as f64 * 2.0 / 3.0)).ceil() as usize + 1;
        assert!((lo..=hi).contains(&free_starts), "{free_starts} starts in 5 minutes, expected {lo}..={hi}");
    }

    /// Surround the player with 64 monsters to keep the 3D voice cap full.
    /// Hawk wings have priority 0 and goatman and Fallen attacks and hits have priority 80.
    /// A Blizzard storm (castapi ticker life events: blizzardcenter once, shards blizzard1-3 every
    /// 4 ticks as cast's calc2, all TravelSound sorceress_blizzard_loop, Priority 100) runs 4 s. Steal off (the old rule):
    /// the storm's starts are refused while monster voices hold the cap. Steal on: the storm voice survives.
    /// Fails without an installed game.
    fn storm(steal: bool) -> (f64, usize, usize, u64) {
        use d2r_render::map_particles::castapi as api;
        let wav = std::env::temp_dir().join(format!("sound-steal-{steal}.wav")).display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        a.mixer.lock().unwrap().steal = steal;
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = api::take_life_events();
        OUTCOMES.lock().unwrap().clear();
        // 64 monsters on rings of 6..30 sub-tiles; each repeats its sound with its own period.
        let kinds = [("hawk_wing_1", 0.5f64), ("goatman_attack_1", 1.2), ("goatman_hit_1", 1.6), ("fallen_attack_1", 1.1)];
        let monsters: Vec<([f32; 3], &str, f64, f64)> = (0..64)
            .map(|i| {
                let ang = i as f32 * 2.399_963;
                let r = 6.0 + (i % 8) as f32 * 3.0;
                let (name, period) = kinds[i % kinds.len()];
                ([p[0] + r * ang.cos(), 0.0, p[2] + r * ang.sin()], name, period, (i as f64 * 0.137) % period)
            })
            .collect();
        let mut next: Vec<f64> = monsters.iter().map(|m| m.3).collect();
        let t0 = a.time;
        let (warm, storm) = (3.0f64, 4.0f64);
        let mut frame25 = -1i64;
        let (mut covered, mut frames) = (0usize, 0usize);
        let mut steps = 0u64;
        while a.time - t0 < warm + storm + 0.5 {
            let now = a.time - t0;
            for (i, m) in monsters.iter().enumerate() {
                if now >= next[i] {
                    next[i] += m.2;
                    let _ = a.play_with(&format!("monster {i}"), m.1, None, Some(Emit::At(m.0)), 1.0);
                }
            }
            if now >= warm && now < warm + storm {
                let f = ((now - warm) * 25.0).floor() as i64;
                let life = |m: &str, s: f32, w: [f32; 3]| api::LifeEvent { skill: 59, missile: m.into(), program: "test".into(), after_cast_s: 0.0, life_s: s, world: w, live_end: false };
                if frame25 < 0 {
                    api::push_life(life("blizzardcenter", storm as f32, [1010.0, 0.0, 1000.0]));
                }
                if f != frame25 && f % 4 == 0 {
                    frame25 = f;
                    let m = ["blizzard1", "blizzard2", "blizzard3"][(f / 4 % 3) as usize];
                    api::push_life(life(m, 0.36, [1008.0 + (f % 5) as f32, 0.0, 998.0 + (f % 7) as f32]));
                }
            }
            a.cast_units();
            a.tick(p, dt);
            steps += 1;
            let now = a.time - t0;
            if now >= warm + 0.1 && now < warm + storm {
                frames += 1;
                let m = a.mixer.lock().unwrap();
                if a.travels.iter().filter(|t| t.missile.starts_with("blizzard")).filter_map(|t| t.voice).any(|v| m.playing(v)) {
                    covered += 1;
                }
            }
        }
        let _ = steps;
        let o = OUTCOMES.lock().unwrap().clone();
        let storm_refused = o.iter().filter(|(t, n, v)| *t - t0 >= warm && n.starts_with("sorceress_blizzard") && v.is_none()).count();
        let storm_started = o.iter().filter(|(t, n, v)| *t - t0 >= warm && n.starts_with("sorceress_blizzard") && v.is_some()).count();
        let stolen = a.mixer.lock().unwrap().stats.stolen;
        drop(a);
        (covered as f64 / frames.max(1) as f64, storm_started, storm_refused, stolen)
    }

    /// When the last unit releases a TravelSound, fade it out only for a looping HD row.
    /// Blizzard's `sorceress_blizzard_oneshot_hd*` sounds (Loop 0, Fade Out 0, 4.0?4.8 s at
    /// pitch 142) finish after shard contact. Fire Bolt loops and fades out at End. Setting
    /// `oneshot = false` stops every voice at End. Requires an installed game.
    #[test]
    fn oneshot_blizzard_shard_voice_plays_out_after_its_unit_end() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let run = |playout: bool| -> (f64, f64, f64) {
            let wav = std::env::temp_dir().join(format!("sound-oneshot-{playout}.wav")).display().to_string();
            let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
            a.oneshot = playout;
            let p = [1000.0f32, 0.0, 1000.0];
            let dt = 1.0f32 / 60.0;
            let _ = (api::take_life_events(), api::take_missile_events());
            a.tick(p, dt);
            let t0 = a.time;
            let life = |skill: u32, m: &str| api::LifeEvent { skill, missile: m.into(), program: "test".into(), after_cast_s: 0.0, life_s: 0.36, world: [1010.0, 0.0, 1000.0], live_end: false };
            api::push_life(life(59, "blizzard3"));
            api::push_life(life(36, "firebolt"));
            a.cast_units();
            a.tick(p, dt);
            a.tick(p, dt);
            let voice = |m: &str| a.travels.iter().find(|t| t.missile == m).and_then(|t| t.voice);
            let (vb, vf) = (voice("blizzard3").expect("shard voice"), voice("firebolt").expect("fire bolt voice"));
            // Both units hit a monster 35 ms after their start (collide lifecycle End).
            let end = |id, skill: &str, m: &str| api::MissileEvent { id, kind: api::MissileEventKind::End, skill: skill.into(), missile: m.into(), world: [1010.0, 0.0, 1000.0] };
            api::publish_missiles(vec![end(1, "Blizzard", "blizzard3"), end(2, "Fire Bolt", "firebolt")], Vec::new());
            let (mut b_end, mut f_end) = (None, None);
            while a.time - t0 < 6.0 {
                a.tick(p, dt);
                let m = a.mixer.lock().unwrap();
                if b_end.is_none() && !m.playing(vb) {
                    b_end = Some(a.time - t0);
                }
                if f_end.is_none() && !m.playing(vf) {
                    f_end = Some(a.time - t0);
                }
            }
            (b_end.unwrap_or(9.0), f_end.unwrap_or(9.0), a.time - t0)
        };
        let old = run(false);
        let new = run(true);
        eprintln!("oneshot voice end after a unit hit at ~0.07 s: old rule: Blizzard shard {:.3} s, Fire Bolt {:.3} s; oneshot: Blizzard shard {:.3} s, Fire Bolt {:.3} s", old.0, old.1, new.0, new.1);
        assert!(old.0 < 0.15, "old rule: the Fade Out 0 one-shot is cut at the hit: {old:?}");
        // sorceress_blizzard_oneshot_hd1: a 3.96 s file at sounds.txt pitch 142 = 2.79 s.
        assert!(new.0 > 2.5 && new.0 < 5.0, "oneshot: the storm one-shot plays to its end (2.8-3.4 s at pitch 142): {new:?}");
        assert!(new.1 < 1.0 && (new.1 - old.1).abs() < 0.05, "a looping row (Fire Bolt) still fades out at its unit end: {new:?} {old:?}");
    }

    /// Join an existing missile TravelSound according to the HD row's `Compound`. Negative values
    /// always join, positive values limit the age in ticks and zero never joins. A DiabWall
    /// of 30 pieces per second for 3 s holds one voice that does not restart while it burns; Blizzard shards every
    /// 4 ticks (Compound 20) start one storm one-shot per ~21 ticks. `compound = false`: the old rule.
    /// Fails without an installed game.
    #[test]
    fn compound_diabwall_holds_one_voice_while_it_burns() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        // (skill, missile, life s, pieces per second, burn s) -> (distinct voices, max voices at once, voice gaps while burning)
        let run = |on: bool, skill: u32, missile: &str, life: f32, rate: f64, burn: f64| -> (usize, usize, usize) {
            let wav = std::env::temp_dir().join(format!("sound-compound-{missile}-{on}.wav")).display().to_string();
            let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
            a.compound = on;
            let p = [1000.0f32, 0.0, 1000.0];
            let dt = 1.0f32 / 60.0;
            let _ = (api::take_life_events(), api::take_missile_events());
            a.tick(p, dt);
            let t0 = a.time;
            let mut next = 0.0f64;
            let mut k = 0u64;
            let mut seen = std::collections::BTreeSet::new();
            let (mut most, mut gaps) = (0usize, 0usize);
            while a.time - t0 < burn + 2.0 {
                let now = a.time - t0;
                while now < burn && now >= next {
                    next += 1.0 / rate;
                    k += 1;
                    api::push_life(api::LifeEvent { skill, missile: missile.into(), program: "test".into(), after_cast_s: 0.0, life_s: life, world: [1000.0 + (k % 20) as f32 * 2.0, 0.0, 1010.0], live_end: false });
                }
                a.cast_units();
                a.tick(p, dt);
                let m = a.mixer.lock().unwrap();
                let live: std::collections::BTreeSet<u64> = a.travels.iter().filter(|t| t.missile == missile).filter_map(|t| t.voice).filter(|v| m.playing(*v)).collect();
                seen.extend(live.iter().copied());
                most = most.max(live.len());
                if a.time - t0 > 0.2 && a.time - t0 < burn && live.is_empty() {
                    gaps += 1;
                }
            }
            (seen.len(), most, gaps)
        };
        let old = run(false, 197, "diabwall", 1.0, 30.0, 3.0);
        let new = run(true, 197, "diabwall", 1.0, 30.0, 3.0);
        let prime_old = run(false, 188, "vampirefirewall", 3.6, 8.0, 3.0);
        let prime = run(true, 188, "vampirefirewall", 3.6, 8.0, 3.0);
        let bliz = run(true, 59, "blizzard1", 0.36, 25.0 / 4.0, 4.0);
        eprintln!("compound (distinct voices, most at once, frames without a voice while burning): DiabWall old {old:?} -> {new:?}; PrimeFireWall old {prime_old:?} -> {prime:?}; Blizzard shards (Compound 20) {bliz:?}");
        assert!(old.0 >= 60 && old.1 >= 20, "old rule: one new loop per piece (the machine gun): {old:?}");
        assert_eq!((new.0, new.1, new.2), (1, 1, 0), "one DiabWall voice, never restarted while it burns: {new:?}");
        assert!(prime_old.1 >= 10, "{prime_old:?}");
        assert_eq!((prime.0, prime.1, prime.2), (1, 1, 0), "one PrimeFireWall voice: {prime:?}");
        assert!((4..=6).contains(&bliz.0), "Blizzard: a new storm one-shot only after Compound 20 ticks: {bliz:?}");
    }

    #[test]
    fn steal_blizzard_storm_survives_64_monsters() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let off = storm(false);
        HISTORY.lock().unwrap().clear();
        let on = storm(true);
        eprintln!("steal storm coverage (25 Hz-frame share of the 4 s storm with a Blizzard voice playing), storm starts, refused, monster voices released:\n  steal OFF (old rule): {:.1} %, {} started, {} refused, {} released\n  steal ON  (steal): {:.1} %, {} started, {} refused, {} released", off.0 * 100.0, off.1, off.2, off.3, on.0 * 100.0, on.1, on.2, on.3);
        assert!(off.2 > 0, "the full cap refuses storm starts without stealing (the reproduction): {off:?}");
        assert_eq!(on.2, 0, "no storm start refused with stealing: {on:?}");
        assert!(on.0 >= 0.95, "the storm voice survives 64 monsters: {on:?}");
        assert!(on.3 > 0, "monster voices released for the storm: {on:?}");
    }


    #[test]
    fn preload_level_sounds_decode_before_first_use() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        assert!(preload_switch(None) && !preload_switch(Some("0")) && !preload_switch(Some(" Off ")));
        let wav = std::env::temp_dir().join("sound-preload.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        assert!(!a.pre.on, "capture runs do not preload");
        a.async_load = true; // as with a sound device
        a.pre.on = true;
        with_units(|r| r.add_kind(UnitKind::hell_bovine()));
        let p = [1000.0f32, 0.0, 1000.0];
        let t0 = std::time::Instant::now();
        a.tick(p, 1.0 / 60.0);
        let first_tick_ms = t0.elapsed().as_secs_f64() * 1e3;
        assert!(a.pre.plan_rx.is_some() && a.pre.kinds.contains("hellbovine"), "the planning thread runs");
        let mut slowest_tick_ms = first_tick_ms;
        let mut ticks = 0;
        while a.pre.queued == 0 && ticks < 2000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let t = std::time::Instant::now();
            a.tick(p, 1.0 / 60.0);
            slowest_tick_ms = slowest_tick_ms.max(t.elapsed().as_secs_f64() * 1e3);
            ticks += 1;
        }
        let planned_ms = t0.elapsed().as_secs_f64() * 1e3;
        let queued = a.pre.queued;
        assert!(queued > 0, "the plan arrived and its files were queued");
        // A play request is not queued behind the preloads.
        let id = a.play("preload test", "cursor_scroll_hd").expect("reserved");
        let t1 = std::time::Instant::now();
        let mut ticks = 0;
        while a.mixer.lock().unwrap().pending(id) && ticks < 1000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            a.tick(p, 1.0 / 60.0);
            ticks += 1;
        }
        let play_ms = t1.elapsed().as_secs_f64() * 1e3;
        let left = a.pre.pending.len();
        let mut ticks = 0;
        while !a.pre.pending.is_empty() && ticks < 6000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            a.tick(p, 1.0 / 60.0);
            ticks += 1;
        }
        let all_ms = t0.elapsed().as_secs_f64() * 1e3;
        eprintln!(
            "preload: first tick {first_tick_ms:.1} ms, slowest tick until the plan arrived {slowest_tick_ms:.1} ms on the calling thread; plan + queue after {planned_ms:.0} ms ({queued} files queued); play request started after {play_ms:.0} ms while {left} preloads were still queued; all preloads back after {all_ms:.0} ms: {} decoded, {:.1} MB, {} failed",
            a.pre.files,
            a.pre.bytes as f64 / 1048576.0,
            a.pre.failed
        );
        assert!(a.pre.pending.is_empty(), "every preload came back");
        assert!(a.pre.files > 0);
        assert!(first_tick_ms < 50.0, "no table or file work on the calling thread: first tick {first_tick_ms:.1} ms");
        // The cow's hit sound (monsounds HitSound) is decoded now: it starts at once.
        let hit = a.mon_row("hellbovine").and_then(|r| r.hit).expect("hellbovine HitSound");
        let v = a.play("preload test", &hit).expect("started");
        assert!(!a.mixer.lock().unwrap().pending(v), "a preloaded sound starts without the loader");
        drop(a);
    }

    /// Each `sound` or `*Sound` string in the ui layouts either resolves to a
    /// sounds.txt row that starts on a channel of the Advanced "UI" slider (gains `Category::Ui`) or is one of the
    /// two bare names without a row (UNRESOLVED, silent). Fails without a game.
    #[test]
    fn ui_sound_layout_names() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let read = reader();
        let mut texts: Vec<(String, String)> = Vec::new();
        for f in ["pauselayouthd.json", "soundoptionspanelhd.json", "keybindingmenuhd.json", "videooptionspanelhd.json", "gameplayoptionspanelhd.json"] {
            match read(&format!("data/global/ui/layouts/{f}")) {
                Ok(b) => texts.push((f.to_string(), String::from_utf8_lossy(&b).to_string())),
                Err(e) => eprintln!("layout {f}: {e}"),
            }
        }
        for (f, t) in [
            ("settingspanel_hd.json", include_str!("../../../../d2r-engine/crates/d2r-ui/layouts/settingspanelhd.json")),
            ("videooptionspanel_hd.json", include_str!("../../../../d2r-engine/crates/d2r-ui/layouts/videooptionspanelhd.json")),
            ("gameplayoptionspanel_hd.json", include_str!("../../../../d2r-engine/crates/d2r-ui/layouts/gameplayoptionspanelhd.json")),
            ("vieweroptionspanel_hd.json", include_str!("../../../../d2r-engine/crates/d2r-ui/layouts/vieweroptionspanelhd.json")),
        ] {
            texts.push((f.to_string(), t.to_string()));
        }
        // `"<key>": "<value>"` pairs whose key is `sound` or ends in `Sound` (a scan, the layouts carry comments).
        let mut names: Vec<String> = Vec::new();
        for (f, t) in &texts {
            let mut rest = t.as_str();
            while let Some(i) = rest.find("ound\"") {
                let key_start = rest[..i].rfind('"').map(|k| k + 1).unwrap_or(i);
                let key = &rest[key_start..i + 4];
                let after = rest[i + 5..].trim_start();
                rest = &rest[i + 5..];
                if !(key == "sound" || key.ends_with("Sound")) {
                    continue;
                }
                let Some(v) = after.strip_prefix(':').map(str::trim_start).and_then(|a| a.strip_prefix('"')) else { continue };
                let Some(end) = v.find('"') else { continue };
                let name = v[..end].to_string();
                eprintln!("LAYOUT {f} {key} = {name}");
                if !name.is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        eprintln!("LAYOUT sound names ({}): {names:?}", names.len());
        HISTORY.lock().unwrap().clear();
        let wav = std::env::temp_dir().join("sound-ui.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        let p = [1000.0f32, 0.0, 1000.0];
        let ui = Category::Ui.channels();
        let mut bad = Vec::new();
        for n in &names {
            a.tick(p, 1.0 / 60.0);
            HISTORY.lock().unwrap().clear();
            ui_sound(n);
            a.tick(p, 1.0 / 60.0);
            let started: Vec<(String, String)> = HISTORY.lock().unwrap().iter().filter(|(_, e, ..)| e.contains("ui sound")).map(|(_, _, s, _)| (s.clone(), a.bank.rows.iter().find(|r| &r.sound == s).map(|r| r.channel.clone()).unwrap_or_default())).collect();
            let row = a.bank.rows.iter().find(|r| &r.sound == n).map(|r| r.channel.clone());
            eprintln!("UI NAME {n}: sounds.txt row channel {row:?}, started {started:?}");
            if row.is_none() {
                let near: Vec<(String, String, String)> = a.bank.rows.iter().filter(|r| r.sound.to_ascii_lowercase() == n.to_ascii_lowercase() || r.sound.to_ascii_lowercase().ends_with(&format!("_{}", n.to_ascii_lowercase())) || r.sound.to_ascii_lowercase().contains(&format!("_{}_", n.to_ascii_lowercase()))).map(|r| (r.sound.clone(), r.channel.clone(), r.redirect.clone())).take(12).collect();
                eprintln!("UI NAME {n}: no exact row; rows ending _{n} / equal ignoring case: {near:?}");
            }
            if started.len() != 1 || !ui.contains(&started[0].1.as_str()) {
                bad.push(n.clone());
            }
        }
        drop(a);
        assert!(names.len() >= 6, "{names:?}");
        // UNRESOLVED: the layouts' bare `select` / `pass` (pause / Apply / key binding buttons) name no sounds.txt
        // row. The mapping is unknown, so leave them silent.
        assert_eq!(bad, ["select", "pass"], "the names without a UI channel changed: {bad:?}");
    }

    /// ui seam: `ui_sound` from another thread plays the sounds.txt row at the next tick on its own channel;
    /// a legacy name follows its HD `Redirect`; a name sounds.txt lacks stays silent. Fails without a game.
    #[test]
    fn ui_sound_seam() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        HISTORY.lock().unwrap().clear();
        let wav = std::env::temp_dir().join("sound-ui.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap();
        let p = [1000.0f32, 0.0, 1000.0];
        a.tick(p, 1.0 / 60.0);
        std::thread::spawn(|| {
            for n in ["cursor_close_window_hd", "cursor_scroll_hd", "cursor_button_click", "no_such_ui_row"] {
                ui_sound(n);
            }
        })
        .join()
        .unwrap();
        a.tick(p, 1.0 / 60.0);
        let channels: Vec<(String, String)> = HISTORY.lock().unwrap().iter().filter(|(_, e, ..)| e.contains("ui sound")).map(|(_, _, s, _)| (s.clone(), a.bank.rows.iter().find(|r| &r.sound == s).map(|r| r.channel.clone()).unwrap_or_default())).collect();
        eprintln!("ui sounds started: {channels:?}");
        drop(a);
        assert_eq!(channels.len(), 3, "{channels:?}");
        assert_eq!(channels[0].0, "cursor_close_window_hd");
        assert_eq!(channels[1].0, "cursor_scroll_hd");
        assert!(channels[2].0.starts_with("cursor_button_hd_"), "legacy name -> HD redirect: {channels:?}");
        assert!(channels.iter().all(|(_, c)| c == "sfx/cursor-ui_hd"), "{channels:?}");
        assert!(UI_SOUNDS.lock().unwrap().is_empty());
    }

    mod host_travel {
        use super::*;
        use d2r_render::map_particles::castapi::{self as api, MissileEventKind::{End, Spawn}};

        fn life(skill: u32, missile: &str) {
            api::push_life(api::LifeEvent {
                skill, missile: missile.into(), program: "test".into(), after_cast_s: 0.0,
                life_s: 0.36, world: [0.0; 3], live_end: false,
            });
        }

        fn event(id: u64, missile: &str, kind: api::MissileEventKind) -> api::MissileEvent {
            api::MissileEvent { id, kind, skill: String::new(), missile: missile.into(), world: [0.0; 3] }
        }

        #[test]
        #[ignore = "requires installed Miasma Chains missile and audio data"]
        fn installed_chain_maker_playout_and_shared_link_ends() {
            let _serial = serial();
            d2r_assets::gamefiles::require();
            let mut a = Audio::open(Kind::Pull).unwrap();
            assert!(a.oneshot && a.travel3d && !a.async_load);
            const MAKER: &str = "miasmachainsmaker";
            const LINK: &str = "miasmachains";
            let origin = [4., 1., 6.];
            a.listener = origin;
            a.scope = VoiceScope::Gameplay;
            let start = a.time;
            let delay = 0.125_f32;
            let due = start + f64::from(delay);
            let one_frame = 1.0_f32 / 25.0;
            // Two casts in one drain and one classic slot share each row's voice.
            // Only the links will receive visual lifecycle events.
            for _ in 0..2 {
                for (missile, program, life_s) in [(MAKER, "", one_frame), (LINK, "test link", 1.0)] {
                    api::push_life(api::LifeEvent {
                        skill: 399, missile: missile.into(), program: program.into(),
                        after_cast_s: delay, life_s, world: origin, live_end: false,
                    });
                }
            }
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (2, 2));
            assert!(a.travels.iter().all(|t| t.units == 2 && t.anchor == origin && t.table.is_none()));
            assert!(a.pending.iter().all(|(when, t)| *when == due && matches!(t, Then::Start { .. })));
            a.time = due - 0.001;
            a.host_cast_missiles(true);
            assert!(a.travels.iter().all(|t| t.voice.is_none()));
            assert!(a.mixer.lock().unwrap().pull(128).unwrap().iter().all(|&s| s == 0.0));

            // First drain after the scheduled release. The mixer sample clock is
            // held still during the host steps so natural EOF cannot hide a stop.
            let issued = due + 0.016;
            a.time = issued;
            let edge = |id, kind| event(id, LINK, kind);
            let live = |id| api::LiveMissile { id, missile: LINK.into(), world: [4., 1., 10.] };
            api::publish_missiles(vec![edge(10, Spawn), edge(11, Spawn)], vec![live(10), live(11)]);
            a.host_cast_missiles(true);
            let maker = a.travels.iter().find(|t| t.missile == MAKER).unwrap();
            let link = a.travels.iter().find(|t| t.missile == LINK).unwrap();
            assert!(maker.serials.is_empty() && !a.missile_pos.contains_key(&maker.id));
            assert_eq!(link.serials, [10, 11]);
            assert_eq!(a.missile_pos[&link.id], live(10).world);
            let shot = maker.voice.unwrap();
            let beam = link.voice.unwrap();
            assert_ne!(shot, beam);
            assert!(a.pending.iter().any(|(at, t)| {
                *at == issued + f64::from(one_frame) && matches!(t, Then::Stop { voice, .. } if *voice == shot)
            }));
            {
                let m = a.mixer.lock().unwrap();
                assert_eq!(m.looped(shot), Some(false));
                assert_eq!(m.looped(beam), Some(true));
                assert!(m.joinable(shot) && m.joinable(beam));
            }

            // The one-frame timer runs from dispatch, even if the intended
            // release plus one frame has already elapsed on the next host tick.
            a.time = issued + 0.032;
            api::publish_missiles(vec![edge(11, End)], vec![live(10)]);
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (2, 2));
            assert_eq!(a.travels.iter().find(|t| t.missile == LINK).unwrap().serials, [10]);
            assert!(a.mixer.lock().unwrap().joinable(beam));
            a.time = issued + 0.041;
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (1, 1));
            assert_eq!(a.travels[0].voice, Some(beam));
            assert!(a.mixer.lock().unwrap().joinable(shot), "maker must not fade at its Range");
            a.time = issued + 0.064;
            api::publish_missiles(vec![edge(10, End)], vec![]);
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (0, 0));
            {
                let m = a.mixer.lock().unwrap();
                assert!(m.joinable(shot) && !m.joinable(beam));
            }
            let history = HISTORY.lock().unwrap().clone();
            assert_eq!(history.len(), 2, "{history:?}");
            for row in [MAKER, LINK] {
                let label = format!("skill 399 {row} TravelSound");
                assert!(history.iter().any(|(t, what, ..)| *t == issued && *what == label), "{history:?}");
            }
        }

        #[test]
        fn same_tick_spawn_tracks_the_right_flight_until_its_own_end() {
            let _serial = serial();
            d2r_assets::gamefiles::require();
            let mut a = Audio::open(Kind::Pull).unwrap();
            let live = |id| api::LiveMissile { id, missile: "firebolt".into(), world: [0.0; 3] };
            let edge = |id, kind| event(id, "firebolt", kind);
            life(36, "firebolt");
            api::publish_missiles(vec![edge(10, Spawn)], vec![live(10)]);
            a.host_cast_missiles(true);
            assert_eq!(a.travels.len(), 1);
            let first = a.travels[0].id;
            assert_eq!(a.travels[0].serials, [10]);
            assert!(a.missile_pos.contains_key(&first));

            // A stale End cannot consume the new record before its Spawn.
            life(36, "firebolt");
            api::publish_missiles(vec![edge(9, End), edge(11, Spawn)], vec![live(10), live(11)]);
            a.host_cast_missiles(true);
            assert_eq!(a.travels.len(), 2);
            assert_eq!(a.travels[1].serials, [11]);

            api::publish_missiles(vec![edge(11, End)], vec![live(10)]);
            a.host_cast_missiles(true);
            assert_eq!(a.travels.len(), 1);
            assert_eq!(a.travels[0].id, first, "the newer flight ended first");
            assert_eq!(a.travels[0].serials, [10]);
            api::publish_missiles(vec![edge(10, End)], vec![]);
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (0, 0));

            // Keep the existing End-only fallback for an earlier unbound life.
            life(36, "firebolt");
            a.host_cast_missiles(true);
            assert_eq!(a.travels.len(), 1);
            api::publish_missiles(vec![edge(12, End)], vec![]);
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (0, 0));
        }

        #[test]
        fn same_tick_contact_suppresses_loops_and_respects_one_shot_compound() {
            let _serial = serial();
            d2r_assets::gamefiles::require();
            let mut a = Audio::open(Kind::Pull).unwrap();
            let contact = |id, missile: &str| {
                api::publish_missiles(vec![event(id, missile, Spawn), event(id, missile, End)], vec![]);
            };
            let starts = |missile: &str| HISTORY.lock().unwrap().iter().filter(|r| r.1.contains(missile)).count();
            life(36, "firebolt");
            contact(20, "firebolt");
            a.host_cast_missiles(true);
            assert_eq!(starts("firebolt TravelSound"), 0);
            assert_eq!(a.cast_voices(), (0, 0));

            // With no active storm the contact must still start the one-shot.
            life(59, "blizzard3");
            contact(21, "blizzard3");
            a.host_cast_missiles(true);
            assert_eq!(starts("blizzard3 TravelSound"), 1);
            assert_eq!(a.cast_voices(), (0, 0));

            a.time += 1.0;
            life(59, "blizzard3");
            api::publish_missiles(vec![event(22, "blizzard3", Spawn)], vec![]);
            a.host_cast_missiles(true);
            let storm = a.travels[0].voice.expect("active storm");
            let before = starts("blizzard3 TravelSound");
            assert_eq!(before, 2);
            a.time += 4.0 / COUNTER_HZ;
            life(59, "blizzard3");
            contact(23, "blizzard3");
            a.host_cast_missiles(true);
            assert_eq!(starts("blizzard3 TravelSound"), before, "reuse the active storm");
            assert_eq!(a.travels.len(), 1);
            assert_eq!(a.travels[0].serials, [22]);
            assert_eq!(a.travels[0].voice, Some(storm));
            a.compound = false;
            life(59, "blizzard3");
            contact(24, "blizzard3");
            a.host_cast_missiles(true);
            assert_eq!(starts("blizzard3 TravelSound"), before + 1, "disabled grouping starts a separate voice");
            api::publish_missiles(vec![event(22, "blizzard3", End)], vec![]);
            a.host_cast_missiles(true);
            assert_eq!(a.cast_voices(), (0, 0));
            assert!(a.mixer.lock().unwrap().playing(storm), "the one-shot plays out after contact");
        }
    }

    /// A unit hit ends a missile before its Range. Two Fire Bolt units sharing one
    /// TravelSound voice: the first End keeps it, the second stops it (Fade Out) long before the
    /// scheduled 2 s stop. Fails without an installed game.
    #[test]
    fn travel_stops_at_unit_end() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-mon-travel-end.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = api::take_missile_events();
        a.travel_seq = 1;
        let what = "test firebolt TravelSound".to_string();
        a.travels.push(Travel { id: 1, missile: "firebolt".into(), units: 2, voice: None, what: what.clone(), cancelled: false, table: None, anchor: p, serials: Vec::new() });
        a.pending.push((0.0, Then::Start { what, name: "sorceress_firebolt_1".into(), stop_after: Some(2.0), travel: Some(1) }));
        a.tick(p, dt);
        let v = a.travels[0].voice.expect("travel voice started");
        let end = |id| api::MissileEvent { id, kind: api::MissileEventKind::End, skill: "Fire Bolt".into(), missile: "firebolt".into(), world: [1010.0, 0.0, 1000.0] };
        for _ in 0..12 {
            a.tick(p, dt);
        }
        api::publish_missiles(vec![end(7)], Vec::new());
        a.tick(p, dt);
        assert_eq!(a.travels.len(), 1, "one unit still flies");
        assert!(a.mixer.lock().unwrap().playing(v), "voice kept while a unit of it flies");
        api::publish_missiles(vec![end(8)], Vec::new());
        a.tick(p, dt);
        assert!(a.travels.is_empty(), "last unit ended: record gone");
        for _ in 0..45 {
            a.tick(p, dt);
        }
        let t = a.time;
        assert!(t < 1.2 && !a.mixer.lock().unwrap().playing(v), "voice ended by its Fade Out at {t:.3}s, before the 2 s Range stop");
        // A third End of the row with no record is ignored.
        api::publish_missiles(vec![end(9)], Vec::new());
        a.tick(p, dt);
    }

    /// A Fire Bolt travel voice follows its missile. The unit spawns at the player and flies
    /// 600 px to the left, then a second record's unit flies to the right: the voice's placement tracks the
    /// live position (its left / right gains swap sides), and a record without live units keeps its last
    /// point. `D2R_AUDIO_TRAVEL_3D=0` (switch fn) keeps the old centred voice. Fails without an installed game.
    #[test]
    fn travel3d_voice_follows_its_missile() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        assert!(travel3d_switch(None) && travel3d_switch(Some("1")) && !travel3d_switch(Some("0")) && !travel3d_switch(Some("off")));
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-travel3d.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        assert!(a.travel3d, "default on");
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = (api::take_missile_events(), api::take_life_events());
        let ev = |id, kind, w| api::MissileEvent { id, kind, skill: "Fire Bolt".into(), missile: "firebolt".into(), world: w };
        let gains = |a: &Audio, v: u64| {
            let pl = a.placed.iter().find(|x| x.voice == v).expect("travel voice is placed");
            let f = a.falloffs.clone().expect("falloff classes");
            let m = t::voice_matrix_hd(a.emit_pos(&pl.emit), a.listener, &f, pl.falloff, pl.spread, pl.channels).expect("gains").0;
            (m[0] + m[2], m[1] + m[3], a.emit_pos(&pl.emit))
        };
        // Record 1: one unit, spawned at the player, flies along -x.
        a.travel_seq = 1;
        a.travels.push(Travel { id: 1, missile: "firebolt".into(), units: 1, voice: None, what: "test firebolt TravelSound".into(), cancelled: false, table: None, anchor: p, serials: Vec::new() });
        api::publish_missiles(vec![ev(501, api::MissileEventKind::Spawn, p)], vec![api::LiveMissile { id: 501, missile: "firebolt".into(), world: p }]);
        a.pending.push((0.0, Then::Start { what: "test firebolt TravelSound".into(), name: "sorceress_firebolt_1".into(), stop_after: Some(3.0), travel: Some(1) }));
        a.tick(p, dt);
        let v = a.travels[0].voice.expect("travel voice started");
        assert_eq!(a.travels[0].serials, vec![501], "the Spawn's live id joins the record");
        let mut track = Vec::new();
        for k in 1..=30 {
            let w = [1000.0 - 20.0 * k as f32, 0.0, 1000.0];
            api::publish_missiles(Vec::new(), vec![api::LiveMissile { id: 501, missile: "firebolt".into(), world: w }]);
            a.tick(p, dt);
            let (l, r, at) = gains(&a, v);
            assert_eq!(at, w, "frame {k}: the voice sounds at the live missile");
            track.push((l, r));
        }
        let (l0, r0) = track[0];
        let (l1, r1) = *track.last().unwrap();
        eprintln!("travel3d firebolt left flight: gains L/R {l0:.3}/{r0:.3} at 20 px -> {l1:.3}/{r1:.3} at 600 px");
        // Distance falloff shrinks both gains, so the pan is compared as the louder / quieter side ratio.
        let ratio = |l: f32, r: f32| l.max(r) / l.min(r).max(1e-6);
        assert!(ratio(l1, r1) > ratio(l0, r0) * 1.2, "the pan grows as the missile flies off to one side");
        assert!(l1 + r1 < 0.5 * (l0 + r0), "the voice gets quieter with distance (falloff class)");
        let left_side = l1 > r1;
        // The unit leaves the live list (its End not yet reported): the voice keeps the last point.
        api::publish_missiles(Vec::new(), Vec::new());
        a.tick(p, dt);
        assert_eq!(gains(&a, v).2, [400.0, 0.0, 1000.0], "no live unit: the last position stays");
        api::publish_missiles(vec![ev(501, api::MissileEventKind::End, [400.0, 0.0, 1000.0])], Vec::new());
        for _ in 0..40 {
            a.tick(p, dt);
        }
        // Record 2: a unit flying along +x sounds on the other side.
        a.travel_seq = 2;
        a.travels.push(Travel { id: 2, missile: "firebolt".into(), units: 1, voice: None, what: "test firebolt TravelSound 2".into(), cancelled: false, table: None, anchor: p, serials: Vec::new() });
        let w2 = [1600.0f32, 0.0, 1000.0];
        api::publish_missiles(vec![ev(502, api::MissileEventKind::Spawn, p)], vec![api::LiveMissile { id: 502, missile: "firebolt".into(), world: w2 }]);
        a.pending.push((a.time, Then::Start { what: "test firebolt TravelSound 2".into(), name: "sorceress_firebolt_1".into(), stop_after: Some(3.0), travel: Some(2) }));
        a.tick(p, dt);
        a.tick(p, dt);
        let v2 = a.travels.iter().find(|t| t.id == 2).and_then(|t| t.voice).expect("second voice");
        let (l2, r2, at2) = gains(&a, v2);
        eprintln!("travel3d firebolt right flight: gains L/R {l2:.3}/{r2:.3} at {at2:?}");
        assert_eq!(at2, w2);
        assert_eq!(l2 > r2, !left_side, "+x flight sounds on the other side than -x");
        api::publish_missiles(vec![ev(502, api::MissileEventKind::End, w2)], Vec::new());
        a.tick(p, dt);
    }

    /// steam_mixer: switches, and a positioned voice through Steam Audio in the real viewer path. A Fire Bolt
    /// travel voice (stereo, Spread 90) flies 600 px to the right of the player: it gets a Steer (two points from
    /// the game's vector and spread, the game's falloff gain), holds two Steam slots and renders through Steam
    /// Audio; the captured WAV is louder on the right. Needs `D2R_STEAM_PHONON` (phonon.dll 4.8.1) and an installed game, else SKIP.
    #[test]
    fn steam_travel_voice_through_steam() {
        let _serial = serial();
        use d2r_audio::steam_mixer::{Output, Steam};
        use d2r_render::map_particles::castapi as api;
        assert!(steam_switch(None) && !steam_switch(Some("0")) && !steam_switch(Some("OFF")));
        assert_eq!(steam_output_switch(None), (Output::Headphones, None));
        assert_eq!(steam_output_switch(Some("speakers")).0, Output::Speakers);
        assert!(steam_output_switch(Some("auto")).1.is_some(), "an unknown value is named");
        let Some(dll) = std::env::var("D2R_STEAM_PHONON").ok().filter(|p| std::path::Path::new(p).is_file()) else {
            eprintln!("SKIP steam_travel_voice_through_steam: D2R_STEAM_PHONON not set");
            return;
        };
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-steam.wav");
        let mut a = Audio::open(Kind::Capture(wav.display().to_string())).unwrap_or_else(|e| panic!("open: {e}"));
        let rate = a.mixer.lock().unwrap().rate;
        a.mixer.lock().unwrap().attach_steam(Steam::open(std::path::Path::new(&dll), rate, Output::Headphones).expect("Steam Audio opens"));
        a.steam_mixer = true;
        let p = [1000.0f32, 0.0, 1000.0];
        let w = [1600.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = (api::take_missile_events(), api::take_life_events());
        let ev = |id, kind, w| api::MissileEvent { id, kind, skill: "Fire Bolt".into(), missile: "firebolt".into(), world: w };
        a.travel_seq = 1;
        a.travels.push(Travel { id: 1, missile: "firebolt".into(), units: 1, voice: None, what: "test firebolt TravelSound".into(), cancelled: false, table: None, anchor: p, serials: Vec::new() });
        api::publish_missiles(vec![ev(601, api::MissileEventKind::Spawn, p)], vec![api::LiveMissile { id: 601, missile: "firebolt".into(), world: w }]);
        a.pending.push((0.0, Then::Start { what: "test firebolt TravelSound".into(), name: "sorceress_firebolt_1".into(), stop_after: Some(3.0), travel: Some(1) }));
        a.tick(p, dt);
        let v = a.travels[0].voice.expect("travel voice started");
        let pl = a.placed.iter().find(|x| x.voice == v).expect("placed");
        let f = a.falloffs.clone().unwrap();
        let (m, rel, g) = t::voice_matrix_hd(w, a.listener, &f, pl.falloff, pl.spread, pl.channels).unwrap();
        let steer = a.steer(rel, g, &f, pl.spread, pl.channels);
        eprintln!("steam firebolt: channels {} spread {} rel {rel:?} falloff gain {g:.4} matrix L/R {:.3}/{:.3} steer {steer:?}", pl.channels, pl.spread, m[0] + m[2], m[1] + m[3]);
        let s = steer.expect("a positioned voice gets a Steer");
        let points = if pl.channels == 1 && pl.spread == 0 { 1 } else { 2 };
        assert_eq!(s.points, points);
        assert!(s.dir[..points].iter().all(|d| d[0] > 0.0 && d[1] == 0.0), "the source on the right: every point on Steam's +x side");
        assert_eq!(s.gain, g, "the game's falloff gain");
        for k in 0..30 {
            api::publish_missiles(Vec::new(), vec![api::LiveMissile { id: 601, missile: "firebolt".into(), world: w }]);
            a.tick(p, dt);
            if k == 29 {
                let m = a.mixer.lock().unwrap();
                assert_eq!(m.steer_of(v), Some(s), "place_update keeps the voice's Steer");
            }
        }
        let (blocks, busy) = {
            let m = a.mixer.lock().unwrap();
            (m.stats.steam_blocks, m.steam_busy())
        };
        eprintln!("steam firebolt: {blocks} Steam blocks, {busy} slots busy after 0.5 s");
        assert!(blocks > 0 && busy == points, "the voice renders through Steam Audio");
        api::publish_missiles(vec![ev(601, api::MissileEventKind::End, w)], Vec::new());
        for _ in 0..40 {
            a.tick(p, dt);
        }
        assert!(a.mixer.lock().unwrap().steam_failed.is_none());
        drop(a);
        let bytes = std::fs::read(&wav).expect("capture written");
        let pcm: Vec<i16> = bytes[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        // The Fire Bolt travel sound has about 60 % of its energy below 200 Hz, where an HRTF gives almost no level
        // difference between the ears (band check of this capture: -3..-1 dB below 200 Hz, +5..+12 dB above 400 Hz).
        // So the side is measured on the first difference of the signal (a high-pass that weights by frequency).
        let (mut l, mut r, mut dl, mut dr) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let mut last = [0.0f64; 2];
        for fr in pcm.chunks_exact(2) {
            let x = [fr[0] as f64, fr[1] as f64];
            l += x[0].powi(2);
            r += x[1].powi(2);
            dl += (x[0] - last[0]).powi(2);
            dr += (x[1] - last[1]).powi(2);
            last = x;
        }
        eprintln!("steam firebolt capture energy L/R {l:.3e}/{r:.3e} (broadband), first difference {dl:.3e}/{dr:.3e} ({:.1} dB right)", 10.0 * (dr / dl).log10());
        assert!(dr > dl * 2.0, "the capture is louder on the right above the low band");
    }

    /// A superunique registry unit plays its superuniques.txt `MonSound` row (The Countess:
    /// `countess` on base corruptrogue3), a normal unit of the same kind its monstats row; a superunique with an
    /// empty `MonSound` (Bishibosh) keeps the monstats row. Fails without an installed game.
    #[test]
    fn bossaudio_superunique_monsound_overrides_the_monstats_row() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-bossaudio.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let su = Tsv::parse(&(a.read)(t::SUPERUNIQUES_TXT).expect("superuniques.txt"));
        let row = |name: &str| su.rows.iter().position(|r| su.get(r, "Superunique") == name).unwrap_or_else(|| panic!("{name}")) as u32;
        let (countess, bishibosh) = (row("The Countess"), row("Bishibosh"));
        let base = |name: &str| su.get(&su.rows[row(name) as usize], "Class").to_owned();
        let (cb, bb) = (base("The Countess"), base("Bishibosh"));
        a.unit_class.insert(7001, units::UnitClass::SuperUnique(countess));
        a.unit_class.insert(7002, units::UnitClass::SuperUnique(bishibosh));
        let normal = a.unit_row(Some(7000), &cb).expect("base row");
        let boss = a.unit_row(Some(7001), &cb).expect("countess row");
        let shaman = a.mon_row(&bb).expect("bishibosh base row");
        let bishi = a.unit_row(Some(7002), &bb).expect("bishibosh row");
        eprintln!(
            "bossaudio: {cb} normal MonSound {} hit {:?} death {:?}; The Countess (row {countess}) MonSound {} hit {:?} death {:?}; Bishibosh (row {bishibosh}) on {bb}: MonSound {}",
            normal.monsound, normal.hit, normal.death, boss.monsound, boss.hit, boss.death, bishi.monsound
        );
        assert_eq!(boss.monsound, "countess");
        assert_ne!(normal.monsound, "countess");
        assert_eq!(bishi.monsound, shaman.monsound, "empty superunique MonSound: the monstats row");
        drop(a);
    }

    /// HD map emitters with zero delay bounds start on the tick
    /// after the deadline draw, looping (the river row loops itself; the tree row does not and is looped by the
    /// emitter). Delay (1, 3): a one-shot between 1 and 3 s. Beyond 3.5 x the falloff minimum: never started;
    /// a player that walks away stops the voices; an emitter that leaves the list stops its voice.
    /// Fails without an installed game.
    #[test]
    fn emitters_schedule_loop_and_rejection() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-emitters.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let em = |key: &str, id: &str, delay: [f32; 2], at: [f32; 3]| MapEmitter { key: key.into(), audio_id: id.into(), delay, force_no_random: false, position: at };
        let near = |dx: f32| [player[0] + dx, 0.0, player[2] + 4.0];
        let list = vec![
            em("1:0:0", "emitter_object_river_hd", [0.0, 0.0], near(6.0)),
            em("1:1:0", "event_windy_tree_loop_hd1", [0.0, 0.0], near(-6.0)),
            em("1:2:0", "event_river_water_lap_hd_01", [1.0, 3.0], near(2.0)),
            em("1:3:0", "event_windy_tree_loop_hd1", [0.0, 0.0], [player[0] + 2000.0, 0.0, player[2]]),
        ];
        publish_emitters(list.clone());
        let voice = |a: &Audio, k: &str| a.emitters.get(k).and_then(|s| s.voice);
        let looped = |a: &Audio, v: u64| a.mixer.lock().unwrap().looped(v);
        a.tick(player, 1.0 / 60.0);
        assert_eq!(a.emitters.len(), 4, "published list taken");
        assert!(voice(&a, "1:0:0").is_none(), "the first tick draws the deadline only");
        a.tick(player, 1.0 / 60.0);
        let river = voice(&a, "1:0:0").expect("river starts on the next tick");
        let tree = voice(&a, "1:1:0").expect("tree starts on the next tick");
        assert_eq!(looped(&a, river), Some(true), "river row loops");
        assert_eq!(looped(&a, tree), Some(true), "zero delay bounds: the emitter loops the tree row (Loop 0)");
        assert!(voice(&a, "1:3:0").is_none(), "far tree rejected");
        let mut lap_start = None;
        for i in 0..200 {
            a.tick(player, 1.0 / 60.0);
            if lap_start.is_none() && voice(&a, "1:2:0").is_some() {
                lap_start = Some(2.0 / 60.0 + (i + 1) as f64 / 60.0);
            }
        }
        let lap = lap_start.expect("lapping started within 3.4 s");
        assert!((0.99..=3.1).contains(&lap), "lapping start {lap:.3}s inside its delay bounds");
        assert!(voice(&a, "1:3:0").is_none(), "far tree still rejected");
        assert_eq!(voice(&a, "1:0:0"), Some(river), "river keeps one voice");
        publish_emitters(list[1..].to_vec());
        a.tick(player, 1.0 / 60.0);
        assert!(!a.mixer.lock().unwrap().joinable(river), "river left the list: its voice stopped");
        assert_eq!(voice(&a, "1:1:0"), Some(tree), "tree kept across the republish");
        a.tick([player[0] + 3000.0, 0.0, player[2]], 1.0 / 60.0);
        assert!(voice(&a, "1:1:0").is_none(), "walked away: tree rejected and stopped");
        assert!(!a.mixer.lock().unwrap().joinable(tree), "tree voice stopped");
        publish_emitters(vec![]);
        a.tick(player, 1.0 / 60.0);
        drop(a);
    }

    /// Use only 3.5 times the falloff minimum for distance rejection. Lut Gholein sea emitters
    /// (`sea_noise_hd`, Falloff 3, minimum 750 px) start at 2560 and 2624 px, beyond the old
    /// 2500 px cap. At 2688 px they stay silent and any existing voice stops. Requires an installed game.
    #[test]
    fn emitters_sea_noise_heard_to_the_source_distance() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-emitters.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        // `subtiles` screen right of the player: +2 HD x and -2 HD z per sub-tile, 32 px per sub-tile.
        let right = |subtiles: f32| [player[0] + 2.0 * subtiles, 0.0, player[2] - 2.0 * subtiles];
        let sea = |key: &str, at: [f32; 3]| MapEmitter { key: key.into(), audio_id: "sea_noise_hd".into(), delay: [0.0, 0.0], force_no_random: false, position: at };
        publish_emitters(vec![sea("2:0:0", right(80.0)), sea("2:1:0", right(82.0)), sea("2:2:0", right(84.0))]);
        let voice = |a: &Audio, k: &str| a.emitters.get(k).and_then(|s| s.voice);
        let dist = |a: &Audio, k: &str| a.emitters.get(k).map(|s| s.dist);
        a.tick(player, 1.0 / 60.0);
        a.tick(player, 1.0 / 60.0);
        assert_eq!(dist(&a, "2:0:0"), Some(2560.0), "audio-plane distance at 80 sub-tiles");
        assert_eq!(dist(&a, "2:1:0"), Some(2624.0), "audio-plane distance at 82 sub-tiles");
        assert_eq!(dist(&a, "2:2:0"), Some(2688.0), "audio-plane distance at 84 sub-tiles");
        assert!(voice(&a, "2:0:0").is_some(), "2560 px: beyond the old 2500 px cap, started");
        let edge = voice(&a, "2:1:0").expect("2624 px <= 2625 px: started");
        assert!(voice(&a, "2:2:0").is_none(), "2688 px > 2625 px: rejected");
        assert!(a.mixer.lock().unwrap().playing(edge));
        // Two sub-tiles to the left: the 82 sub-tile emitter is 84 sub-tiles away and stops; the 84 one is 86 away.
        a.tick([player[0] - 4.0, 0.0, player[2] + 4.0], 1.0 / 60.0);
        assert!(voice(&a, "2:1:0").is_none(), "walked to 2688 px: rejected and stopped");
        assert!(!a.mixer.lock().unwrap().joinable(edge), "its voice stopped");
        publish_emitters(vec![]);
        a.tick(player, 1.0 / 60.0);
        drop(a);
    }

    /// shatter: an icebreaksmall shatter starts `impact_shatter_1` (its missiles.txt TravelSound, HD redirect) at
    /// the shatter origin; the smoke row has no TravelSound and starts nothing.
    #[test]
    fn shatter_icebreak_travel_sound_at_origin() {
        use d2r_render::map_particles::castapi::state::shatter::Shatter;
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-shatter.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        a.tick(player, 1.0 / 60.0);
        let sh = |missile: &str| Shatter { unit: 7, monstats: "fallen1".into(), missile: missile.into(), plan_key: 0, origin: [1004.0, 0.0, 1000.0], policies: vec![] };
        let v = a.shatter_sound(&sh("icebreaksmall")).expect("icebreaksmall TravelSound starts");
        assert!(a.mixer.lock().unwrap().playing(v));
        let h = HISTORY.lock().unwrap().clone();
        assert!(h.iter().any(|(_, e, row, gains)| e.contains("shatter") && row.contains("impact_shatter") && gains.is_some()), "positioned impact_shatter start: {h:?}");
        assert_eq!(a.shatter_sound(&sh("icebreaksmoke")), None, "smoke row: no TravelSound");
        drop(a);
    }

    #[test]
    fn host_unit_cues_keep_meshif_crossings_during_bestiary_ticks() {
        use d2r_render::{map_external_units as ext, world_frame::server_key};
        use UnitMode::{Neutral, Walk};
        let _serial = serial();
        let _ = d2r_assets::gamefiles::init_from_env();
        let mut a = Audio::open(Kind::Pull).unwrap();
        let dir = a.hd_dir_of("meshif2").unwrap();
        let duration = a.mon_timeline(&dir).unwrap()["timelines"]["walk"]["duration"].as_f64().unwrap() as f32;
        let key = server_key(1, 3).unwrap();
        let peer = server_key(1, 4).unwrap();
        let next = server_key(2, 3).unwrap();
        let id = ext::external_id(key).unwrap();
        let pos = [1004.0, 0.0, 1000.0];
        let stage = |key, mode, clip_t| {
            ext::with_external_units(|s| {
                assert!(s.set(key, ext::ExternalUnit {
                    monstats: "meshif2".into(), pos, facing: Some(0.0), mode, clip_t, life: 1.0,
                    rh: None, sh: None, ghostly_mode: None, parts: None, color_shift: None,
                }));
            });
        };
        let frame = |a: &mut Audio| {
            // Audio::before_view runs the paused registry pass before area_sound.
            if a.world_paused {
                a.monsters();
            }
            a.host_area_tick([1000.0, 0.0, 1000.0], 1.0 / 60.0, Some(75));
        };
        let cues = |key| {
            let prefix = format!("unit {} meshif2 walk ", ext::external_id(key).unwrap());
            let (mut first, mut chain, mut second) = (0, 0, 0);
            for (_, event, row, _) in HISTORY.lock().unwrap().iter() {
                let Some(cue) = event.strip_prefix(&prefix) else { continue };
                if cue.starts_with("0.100s footstep") { first += 1; }
                if cue == "0.100s id" && row.contains("npc_chain_footstep_foley") { chain += 1; }
                if cue.starts_with("0.600s footstep") { second += 1; }
            }
            (first, chain, second)
        };
        ext::with_external_units(|s| s.clear());
        stage(key, Walk, 0.11);
        frame(&mut a);
        assert_eq!(cues(key), (1, 1, 0));
        a.world_paused = true;
        for t in [0.11, 0.22, 0.25, 0.28, 0.31, 0.34] {
            stage(key, Walk, t);
            frame(&mut a);
        }
        assert_eq!(cues(key), (1, 1, 0));
        a.monsters();
        assert_eq!(a.unit_pos.get(&id), Some(&pos));

        // A second actor can cross independently. The first reaches the other foot, then wraps.
        stage(peer, Walk, 0.11);
        for t in [0.61, duration + 0.02, duration + 0.11] {
            stage(key, Walk, t);
            frame(&mut a);
        }
        assert_eq!(cues(peer), (1, 1, 0));
        assert_eq!(cues(key), (2, 2, 1));
        stage(key, Neutral, 0.0);
        frame(&mut a);
        assert!(a.units[&id].clip.is_none());
        stage(key, Walk, 0.11);
        frame(&mut a);
        assert_eq!(cues(key), (3, 3, 1));

        ext::with_external_units(|s| s.clear());
        stage(next, Walk, 0.11);
        frame(&mut a);
        assert!(!a.units.contains_key(&id) && !a.unit_pos.contains_key(&id));
        assert_eq!(cues(next), (1, 1, 0));
        ext::with_external_units(|s| s.clear());
        frame(&mut a);
        let next_id = ext::external_id(next).unwrap();
        assert!(!a.units.contains_key(&next_id) && !a.unit_pos.contains_key(&next_id));
    }

    /// Connected server units: a walking town NPC (Atma, HD entity under `npc/`) plays its walk clip's footsteps and
    /// foley at its position; in Neutral it plays none; a client-side critter key is skipped; the unit's position
    /// is kept for its voices and dropped when it leaves the store.
    #[test]
    fn host_unit_cues_walk_footsteps_of_server_npcs() {
        use d2r_render::map_external_units as ext;
        let _serial = serial();
        let _ = d2r_assets::gamefiles::init_from_env();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-host-unit-cues.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let unit = |monstats: &str, mode: UnitMode, clip_t: f32, pos: [f32; 3]| ext::ExternalUnit { monstats: monstats.into(), pos, facing: Some(0.0), mode, clip_t, life: 1.0, rh: None, sh: None, ghostly_mode: None, parts: None, color_shift: None };
        let key = d2r_render::world_frame::server_key(3, 77).unwrap();
        let critter = d2r_render::world_host::ambient_critters::critter_key(5);
        let id = ext::external_id(key).unwrap();
        let critter_id = ext::external_id(critter).unwrap();
        let run = |a: &mut Audio, mode: UnitMode, ticks: usize| {
            for i in 0..ticks {
                let t = i as f32 / 60.0;
                ext::with_external_units(|s| {
                    s.set(key, unit("atma", mode, t, [1004.0, 0.0, 1000.0]));
                    s.set(critter, unit("bug", UnitMode::Walk, t, [1002.0, 0.0, 1002.0]));
                });
                a.host_area_tick(player, 1.0 / 60.0, Some(40));
            }
        };
        ext::with_external_units(|s| s.clear());
        HISTORY.lock().unwrap().clear();
        run(&mut a, UnitMode::Walk, 90);
        let h = HISTORY.lock().unwrap().clone();
        let mine = format!("unit {id} atma walk");
        assert!(h.iter().any(|(_, e, _, g)| e.contains(&mine) && e.contains("footstep") && g.is_some()), "positioned Atma walk footstep: {h:?}");
        assert!(h.iter().any(|(_, e, row, _)| e.contains(&mine) && row.contains("npc_leather_footstep_foley")), "Atma walk foley (PlaySoundById): {h:?}");
        assert!(!h.iter().any(|(_, e, _, _)| e.contains(&format!("unit {critter_id} "))), "critters are not server units: {h:?}");
        assert_eq!(a.unit_pos.get(&id), Some(&[1004.0, 0.0, 1000.0]));
        HISTORY.lock().unwrap().clear();
        run(&mut a, UnitMode::Neutral, 60);
        let h = HISTORY.lock().unwrap().clone();
        assert!(!h.iter().any(|(_, e, _, _)| e.contains(&format!("unit {id} "))), "no locomotion cue in Neutral: {h:?}");
        ext::with_external_units(|s| s.clear());
        a.host_area_tick(player, 1.0 / 60.0, Some(40));
        assert!(!a.unit_pos.contains_key(&id), "position dropped with the unit");
        drop(a);
    }

    // Measure isolated installed rows through the gameplay mixer. No device,
    // map, moving listener, volume override or replacement clip is involved.
    fn report_isolated_level(a: &Audio, name: &str, member: &str, voice: u64) -> f64 {
        let row = a.bank.row_named(member).expect("selected sound row");
        let mut m = a.mixer.lock().unwrap();
        assert_eq!(m.rate, CAPTURE_RATE);
        let gain = m.gain(voice).expect("voice was not admitted");
        let matrix = m.matrix_of(voice).expect("voice missing");
        let mut peak = 0.0_f32;
        let mut rms = Vec::new();
        for _ in 0..4 {
            let mut energy = 0.0;
            for _ in 0..25 {
                let samples = m.pull(CAPTURE_RATE as usize / 25).expect("offline mix");
                for value in samples {
                    assert!(value.is_finite(), "{member} non-finite output");
                    peak = peak.max(value.abs());
                    energy += f64::from(value).powi(2);
                }
            }
            rms.push((energy / (2.0 * f64::from(CAPTURE_RATE))).sqrt());
        }
        let stats = &m.stats;
        println!("isolated_level {}", serde_json::json!({
            "row": name, "member": member, "channel": row.channel, "falloff": row.falloff,
            "loop": row.looped, "gain": gain, "matrix": matrix, "rate": m.rate,
            "compressor": !m.bypass_compressors, "peak": peak, "rms_by_second": rms,
            "starts": stats.started, "rejected": stats.rejected, "stolen": stats.stolen,
            "underruns": stats.underrun_frames, "clipped": stats.clipped_samples,
            "steam_blocks": stats.steam_blocks,
        }));
        assert_eq!((stats.started, stats.rejected, stats.stolen, stats.underrun_frames), (1, 0, 0, 0));
        assert!(peak > 0.0, "{member} produced silence");
        (rms.iter().map(|x| x * x).sum::<f64>() / rms.len() as f64).sqrt()
    }

    #[test]
    #[ignore = "installed isolated mixer diagnostic for the Lut fire rows"]
    fn installed_lut_fire_levels() {
        let _serial = serial();
        d2r_assets::gamefiles::require();
        let row = |id| OBJECT_LOOP_ROWS.iter().find(|r| r.id == id).unwrap().loop_for(1).unwrap();
        let torch = row(285);
        for id in [102, 285, 286, 287] {
            assert_eq!(row(id), "object_fire_loop_torch");
        }
        let brazier = row(39);
        assert_eq!(brazier, "object_fire_loop_brazier");
        // Compare equal-duration renders at the same listener position using installed gains.
        let [torch_rms, brazier_rms] = [torch, brazier].map(|name| {
            let mut a = Audio::open(Kind::Pull).unwrap();
            HISTORY.lock().unwrap().clear();
            let voice = a.play_full("isolated fire", name, None, Some(Emit::At(a.listener)), 1.0, None)
                .unwrap_or_else(|| panic!("{name} did not start"));
            assert_eq!(a.mixer.lock().unwrap().looped(voice), Some(true));
            let member = HISTORY.lock().unwrap().last().unwrap().2.clone();
            assert_eq!(member, format!("{name}_hd"));
            report_isolated_level(&a, name, &member, voice)
        });
        assert!(
            torch_rms < brazier_rms,
            "Lut torch RMS {torch_rms} must be lower than brazier RMS {brazier_rms}"
        );
    }

    #[test]
    #[ignore = "installed isolated mixer diagnostic for beetle flight and walk"]
    fn installed_beetle_flight_and_walk_levels() {
        use d2r_audio::items::play::{ItemPlayer, Played};
        let _serial = serial();
        let files = d2r_assets::gamefiles::require();
        for name in ["creature_beetle_flaps_hd2", "creature_beetle_scurry_hd2"] {
            let a = Audio::open(Kind::Pull).unwrap();
            let read = Box::new(move |rel: &str| files.read(rel).map_err(|e| e.0));
            let mut player = ItemPlayer::load(read, Some(a.mixer.clone())).unwrap();
            // The connected client forwards these installed cue names to play_at.
            // Zero relative offset isolates the row from the live focus conversion.
            let mut result = player.play_at(name, a.listener, a.listener);
            if let Played::Delayed { ticks, .. } = &result {
                let mut due = player.advance(f64::from(*ticks) / d2r_audio::items::DROP_TICK_HZ);
                assert_eq!(due.len(), 1, "{name} delay");
                result = due.pop().unwrap();
            }
            match result {
                Played::Started { voice, member, .. } => report_isolated_level(&a, name, &member, voice),
                other => panic!("{name} did not start: {other:?}"),
            };
        }
    }

    /// oloop table: the bonfire takes the brazier loop in mode 1 and mode 2 and none in mode 0; the torches and
    /// the Act II braziers take the torch loop in every mode. Open fires use the house loop. Keep only supported objects.
    #[test]
    fn oloop_table_and_plan_objects() {
        let row = |id: i32| *OBJECT_LOOP_ROWS.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row(39).loop_for(0), None, "bonfire out by day: no loop");
        assert_eq!(row(39).loop_for(1), Some("object_fire_loop_brazier"));
        assert_eq!(row(39).loop_for(2), Some("object_fire_loop_brazier"));
        assert!(!row(39).every_mode());
        for id in [37, 38, 48, 49, 101, 102, 117, 283, 285, 286, 287, 409, 412] {
            assert!(row(id).every_mode());
            for m in 0..8 {
                assert_eq!(row(id).loop_for(m), Some("object_fire_loop_torch"), "torch {id} mode {m}");
            }
        }
        for (id, sound) in [(29, "object_fire_loop_brazier"), (160, "object_fire_loop_house"), (162, "object_fire_loop_house"), (358, "object_fire_loop_hellbrazier"), (359, "object_fire_loop_hellbrazier"), (434, "object_fire_loop_brazier"), (560, "object_fire_loop_house")] {
            assert_eq!(row(id).loop_for(0), Some(sound), "object {id}");
        }
        assert!(OBJECT_LOOP_ROWS.iter().all(|r| r.id != 376), "SoulStoneForge has no fire loop");
        assert_eq!(row(239).loop_for(0), None);
        assert_eq!(row(239).loop_for(2), Some("object_fire_loop_brazier"));
        assert_eq!(row(245).loop_for(0), Some("object_fire_loop_brazier"));
        assert_eq!(row(245).loop_for(1), None);
        let mut ids: Vec<i32> = OBJECT_LOOP_ROWS.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), OBJECT_LOOP_ROWS.len(), "one row per object");
        let unit = |piece: u32, rec: Option<i32>, class: &str, hd: [i32; 2]| d2r_map::placement::PresetUnit { piece, unit_type: 2, id: 0, ds1_subtile: [0; 2], subtile: [0; 2], hd, objects_record: rec, name: None, class: Some(class.into()) };
        let units = [unit(3, Some(39), "RogueBonfire", [500, 700]), unit(3, Some(48), "RogueTorch1", [520, 690]), unit(4, Some(40), "Other", [0, 0]), unit(4, None, "None", [0, 0])];
        let l = object_loops(&units);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].id, l[0].piece, l[0].class.as_str(), l[0].position), (39, 3, "RogueBonfire", [500.0, 0.0, 700.0]));
        assert_eq!((l[1].id, l[1].key.as_str()), (48, "oloop1"));
    }

    /// oloop routine on the sound thread: the torch loop starts on the first update and keeps its voice; the
    /// bonfire waits for its mode, stays silent in mode 0, starts the brazier loop on the change to mode 1, keeps it
    /// on mode 2 (same sound, not restarted), stops it on the change back to mode 0; leaving the resident pieces
    /// stops the torch.
    #[test]
    fn oloop_bonfire_by_mode_and_torch_always() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-oloop.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let lp = |key: &str, id: i32, class: &str, dx: f32| ObjectLoop { key: key.into(), piece: 7, id, class: class.into(), position: [player[0] + dx, 0.0, player[2]] };
        *OBJECT_LOOPS.lock().unwrap() = Some(Arc::new(vec![lp("oloop0", 39, "RogueBonfire", 10.0), lp("oloop1", 48, "RogueTorch1", -10.0)]));
        *OBJECT_RESIDENT.lock().unwrap() = [7i64].into_iter().collect();
        OBJECT_MODES.lock().unwrap().clear();
        let voice = |a: &Audio, k: &str| a.oloops.get(k).and_then(|s| s.voice);
        let playing = |a: &Audio, v: u64| a.mixer.lock().unwrap().playing(v);
        a.tick(player, 1.0 / 60.0);
        let torch = voice(&a, "oloop1").expect("torch loop on the first update");
        assert_eq!(a.mixer.lock().unwrap().looped(torch), Some(true), "torch row loops");
        assert!(a.oloops.get("oloop0").is_none(), "bonfire waits for its mode");
        object_mode("RogueBonfire", 0);
        a.tick(player, 1.0 / 60.0);
        assert_eq!(voice(&a, "oloop0"), None, "mode 0 (day): no brazier loop");
        object_mode("RogueBonfire", 1);
        a.tick(player, 1.0 / 60.0);
        let brazier = voice(&a, "oloop0").expect("mode 1: brazier loop");
        assert!(playing(&a, brazier));
        object_mode("RogueBonfire", 2);
        a.tick(player, 1.0 / 60.0);
        assert_eq!(voice(&a, "oloop0"), Some(brazier), "mode 2: the same loop keeps playing");
        object_mode("RogueBonfire", 0);
        a.tick(player, 1.0 / 60.0);
        assert_eq!(voice(&a, "oloop0"), None, "back to mode 0: loop stopped");
        assert_eq!(voice(&a, "oloop1"), Some(torch), "torch untouched by the bonfire's modes");
        *OBJECT_RESIDENT.lock().unwrap() = Default::default();
        a.tick(player, 1.0 / 60.0);
        assert!(a.oloops.is_empty(), "objects of a piece that left are removed");
        assert!(!a.mixer.lock().unwrap().joinable(torch), "torch voice stopped");
        *OBJECT_LOOPS.lock().unwrap() = None;
        OBJECT_MODES.lock().unwrap().clear();
        drop(a);
    }

    /// Multiple nearby torches share one compounded voice (`sounds.txt` `Compound = -1`) positioned
    /// at the closest torch, never stacking in-phase copies, and stop when all leave range.
    #[test]
    fn oloop_compound_shares_one_voice_tracking_closest_torch() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-oloop-compound.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let lp = |key: &str, id: i32, dx: f32| ObjectLoop {
            key: key.into(),
            piece: 7,
            id,
            class: "DesertBrazierShort".into(),
            position: [player[0] + dx, 0.0, player[2]],
        };
        *OBJECT_LOOPS.lock().unwrap() = Some(Arc::new(vec![
            lp("oloop0", 287, 4.0),
            lp("oloop1", 287, 16.0),
            lp("oloop2", 286, -12.0),
        ]));
        *OBJECT_RESIDENT.lock().unwrap() = [7i64].into_iter().collect();
        OBJECT_MODES.lock().unwrap().clear();
        a.tick(player, 1.0 / 60.0);
        let v0 = a.oloops.get("oloop0").and_then(|s| s.voice).expect("closest torch starts");
        let v1 = a.oloops.get("oloop1").and_then(|s| s.voice).expect("second torch shares voice");
        let v2 = a.oloops.get("oloop2").and_then(|s| s.voice).expect("third torch shares voice");
        assert_eq!(v0, v1);
        assert_eq!(v0, v2);
        assert_eq!(a.oloop_compound.len(), 1, "exactly one compounded voice for all three torches");
        let pos_of = |a: &Audio, v: u64| {
            a.placed.iter().find(|p| p.voice == v).map(|p| a.emit_pos(&p.emit))
        };
        assert_eq!(pos_of(&a, v0), Some([player[0] + 4.0, 0.0, player[2]]));
        // Move closer to oloop1: same single voice smoothly repositions without restarting.
        a.tick([player[0] + 18.0, 0.0, player[2]], 1.0 / 60.0);
        assert_eq!(a.oloops.get("oloop1").and_then(|s| s.voice), Some(v0));
        assert_eq!(pos_of(&a, v0), Some([player[0] + 16.0, 0.0, player[2]]));
        // Walk far beyond 3.5x falloff of all three torches: the single voice stops cleanly.
        a.tick([player[0] + 500.0, 0.0, player[2]], 1.0 / 60.0);
        assert!(a.oloop_compound.is_empty());
        assert!(!a.mixer.lock().unwrap().joinable(v0));
        *OBJECT_LOOPS.lock().unwrap() = None;
        OBJECT_MODES.lock().unwrap().clear();
        drop(a);
    }

    /// pool (SN2: no cut-off of skill sounds): 60 equal tree emitters at one spot next to the player fill the 12 emitter
    /// slots (key order) and the other 48 are refused (equal loudness and priority: no slot gives way); then a full
    /// 3D cap of skill / hit sounds all start and the 12 emitter voices keep playing (outside the voice caps).
    #[test]
    fn pool_emitters_have_their_own_twelve_slots() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-pool.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let list: Vec<MapEmitter> = (0..60)
            .map(|i| MapEmitter { key: format!("7:{i}:0"), audio_id: "event_windy_tree_loop_hd1".into(), delay: [0.0, 0.0], force_no_random: false, position: [player[0] + 4.0, 0.0, player[2]] })
            .collect();
        publish_emitters(list);
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let playing = |a: &Audio| -> Vec<String> {
            let mut v: Vec<String> = a.emitters.iter().filter(|(_, s)| s.voice.is_some_and(|v| a.mixer.lock().unwrap().playing(v))).map(|(k, _)| k.clone()).collect();
            v.sort();
            v
        };
        let mut first: Vec<String> = (0..60).map(|i| format!("7:{i}:0")).collect();
        first.sort();
        first.truncate(EMITTER_SLOTS);
        let p0 = playing(&a);
        eprintln!("pool: playing {p0:?}; refused {}", a.emitter_full);
        assert_eq!(p0, first, "the first 12 due emitters in key order take the 12 slots");
        assert!(a.emitter_full >= 48, "the other 48 are refused: {}", a.emitter_full);
        assert_eq!(a.emitter_swaps, 0, "equal sounds take no slot over");
        let mut slots: Vec<usize> = a.emitters.values().filter_map(|s| s.slot).collect();
        slots.sort();
        assert_eq!(slots, (0..EMITTER_SLOTS).collect::<Vec<_>>());
        let cap3d = a.mixer.lock().unwrap().caps[1];
        let mut started = 0;
        for i in 0..cap3d {
            let name = if i % 2 == 0 { "sorceress_cast_cold" } else { "fallen_hit_1" };
            if a.play_with("pool test", name, None, Some(Emit::At(player)), 1.0).is_some() {
                started += 1;
            }
        }
        eprintln!("pool: {started} of {cap3d} skill / hit sounds started; emitter voices {}", playing(&a).len());
        assert_eq!(started, cap3d, "every skill / hit sound starts");
        assert_eq!(playing(&a), first, "no emitter voice was released for them");
        a.tick(player, 1.0 / 60.0);
        assert_eq!(playing(&a), first);
        publish_emitters(vec![]);
        a.tick(player, 1.0 / 60.0);
        drop(a);
    }

    /// Check slot selection without a game. Loudness equals volume / 255 inside the minimum distance.
    #[test]
    fn pool_slot_choice() {
        let r = |loud: f32, priority: i64| PoolRow { priority, min: 100.0, volume: loud * 255.0, channel: String::new() };
        let at = |loud: f32, priority: i64| Some((r(loud, priority), 0.0f32));
        // a free slot is taken at once, even after a slot the new sound beats
        assert_eq!(pool_pick(&[at(0.05, 1), None, at(0.05, 1)], &r(0.9, 1), 0.0, 1.0), Some(1));
        // slots at 0.5 or louder never give way
        assert_eq!(pool_pick(&[at(0.5, 0), at(0.7, 0)], &r(1.0, 9), 0.0, 1.0), None);
        // the pick moves on to each slot it beats: 0.9 beats 0.3 (diff >= 0.2), the pick 0.3 beats 0.05
        assert_eq!(pool_pick(&[at(0.3, 1), at(0.05, 1)], &r(0.9, 1), 0.0, 1.0), Some(1));
        // a pick that is a slot already (flag) ranks by priority: 0.3 (prio 1) does not beat 0.2 (prio 2)
        assert_eq!(pool_pick(&[at(0.3, 1), at(0.2, 2)], &r(0.6, 1), 0.0, 1.0), Some(0));
        // close loudness: the new sound needs a quiet slot (< 0.1) and a higher priority
        assert_eq!(pool_pick(&[at(0.05, 1)], &r(0.06, 2), 0.0, 1.0), Some(0));
        assert_eq!(pool_pick(&[at(0.05, 2)], &r(0.06, 1), 0.0, 1.0), None);
        assert_eq!(pool_pick(&[at(0.3, 1)], &r(0.35, 9), 0.0, 1.0), None, "0.3 is not quiet and no flag: refused");
        // equal priority: the louder one wins
        assert_eq!(pool_pick(&[at(0.05, 1)], &r(0.06, 1), 0.0, 1.0), Some(0));
        // distance: min / ((d - min) * rolloff + min); 0.8 at 400 px with min 100, rolloff 1 = 0.2
        assert!((pool_loud(&r(0.8, 0), 400.0, 1.0) - 0.2).abs() < 1e-6);
        assert!((pool_loud(&r(0.8, 0), 400.0, 0.5) - 0.8 * 100.0 / 250.0).abs() < 1e-6);
        assert_eq!(pool_loud(&r(0.8, 0), 50.0, 1.0), 0.8);
    }

    /// emitters object emitters: a Rogue bonfire preset object gives its `object_bonfire_embers_loop_hd` emitter
    /// at the unit's HD position (plus the rotated local offset); a preset without an objects.txt record gives none.
    #[test]
    fn emitters_object_emitters_of_the_bonfire() {
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let read = reader();
        let keys = object_keys(&String::from_utf8_lossy(&read("data/hd/objects/objects.json").expect("objects.json")));
        let rec = keys.iter().position(|(k, _)| k == "rogue_bonfire").expect("rogue_bonfire in objects.json") as i32;
        let unit = |objects_record: Option<i32>, hd: [i32; 2]| d2r_map::placement::PresetUnit { piece: 0, unit_type: 2, id: 0, ds1_subtile: [0; 2], subtile: [0; 2], hd, objects_record, name: None, class: None };
        let (list, lines) = object_emitters(&[unit(Some(rec), [5000, 7000]), unit(None, [0, 0])], &*read);
        eprintln!("{lines:?} {:?}", list.iter().map(|e| (&e.audio_id, e.position, e.delay)).collect::<Vec<_>>());
        assert_eq!(list.len(), 1, "one bonfire emitter");
        assert_eq!(list[0].audio_id, "object_bonfire_embers_loop_hd");
        assert!((list[0].position[0] - 5000.0).abs() < 200.0 && (list[0].position[2] - 7000.0).abs() < 200.0, "{:?}", list[0].position);
        assert_eq!(list[0].delay, [0.0, 0.0], "loop request (both bounds 0)");
    }

    /// Use `D2R_EMIT_ROOT` or the checkout root three levels above the crate.
    fn emit_root() -> std::path::PathBuf {
        std::env::var("D2R_EMIT_ROOT").map(std::path::PathBuf::from).unwrap_or_else(|_| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
    }

    /// The fallback is the layout root that holds the sibling checkouts. Client copy: the crate sits at
    /// `d2r-client/crates/d2r-bestiary-view`, three levels below that root; checked on the path, because the test binary
    /// is built on the build host and its `CARGO_MANIFEST_DIR` is not a path on the test host.
    #[test]
    fn emit_root_fallback_is_the_checkout_root() {
        if std::env::var_os("D2R_EMIT_ROOT").is_some() {
            eprintln!("emit root fallback test skipped: D2R_EMIT_ROOT is set");
            return;
        }
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let tail: Vec<String> = manifest.components().rev().take(3).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        assert_eq!(tail, ["d2r-bestiary-view", "crates", "d2r-client"], "{}", manifest.display());
        assert_eq!(emit_root(), manifest.join("../../.."));
    }

    /// emitters verification aid (ignored; `cargo test -- --ignored emitters_plan_positions`): the seed plan
    /// of `D2R_EMIT_SEED` (3101) for the levels in `D2R_EMIT_LEVELS` (`1,2`): the object emitters and the pieces whose
    /// lvlprest file names a river or a bridge, in plan HD units (the walk targets of a recorded hold).
    #[test]
    #[ignore = "diagnostic seed-plan emitter dump driven by D2R_EMIT_SEED and D2R_EMIT_LEVELS"]
    fn emitters_plan_positions() {
        use d2r_map::generation::seed_world::{level_ref, PlanOptions, SeedGenerator};
        let root = emit_root();
        let seed: u32 = std::env::var("D2R_EMIT_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(3101);
        let levels = std::env::var("D2R_EMIT_LEVELS").unwrap_or_else(|_| "1,2".into());
        let read = reader();
        let lvlprest = String::from_utf8_lossy(&read("data/global/excel/lvlprest.txt").expect("lvlprest.txt")).to_string();
        let mut rows = lvlprest.lines();
        let head: Vec<&str> = rows.next().unwrap().split('\t').collect();
        let col = |n: &str| head.iter().position(|h| *h == n).unwrap();
        let table: Vec<Vec<&str>> = rows.map(|l| l.split('\t').collect()).collect();
        let mut g = SeedGenerator::open(&root).expect("seed generator");
        for lv in levels.split(',') {
            let joined;
            let single;
            let (id, plan) = if lv.contains('+') {
                let ids = d2r_map::generation::seed_world::level_refs(lv).expect("level ids");
                joined = g.joined_plan(d2r_map::generation::seed_pairing::UserSeed::CommandLine(seed), 0, &ids, &PlanOptions::default()).expect("joined plan");
                for l in &joined.levels {
                    eprintln!("JOINED level {} {} offset_tiles {:?} size_tiles {:?}", l.level, l.name, l.offset_tiles, l.size_tiles);
                }
                eprintln!("JOINED start hd {:?}", joined.level_start_hd(ids[0]));
                (ids[1], &joined.plan)
            } else {
                let id = level_ref(lv).unwrap_or_else(|| lv.parse().expect("level id"));
                single = g.act1_level_plan(d2r_map::generation::seed_pairing::UserSeed::CommandLine(seed), 0, id, &PlanOptions::default()).expect("plan");
                (id, &single.plan)
            };
            eprintln!("PLAN level {id} origin_tiles {:?} pieces {} preset units {}", plan.origin_tiles, plan.pieces.len(), plan.preset_units.len());
            let (objs, lines) = object_emitters(&plan.preset_units, &*read);
            for l in lines {
                eprintln!("  {l}");
            }
            for e in &objs {
                eprintln!("  OBJECT EMITTER {} {} at {:?}", e.key, e.audio_id, e.position);
            }
            for (i, pc) in plan.pieces.iter().enumerate() {
                let Some(r) = table.iter().find(|r| r.get(col("Def")).and_then(|v| v.parse::<u16>().ok()) == Some(pc.def)) else { continue };
                let file = r.get(col(&format!("File{}", pc.file + 1))).copied().unwrap_or("");
                let lower = file.to_ascii_lowercase();
                if lower.contains("river") || lower.contains("bridge") || lower.contains("town") || id == 1 {
                    eprintln!("  PIECE {i} def {} {} cell {:?} origin_tiles {:?} tiles {:?}", pc.def, file, pc.cell, pc.origin_tiles, pc.tile_origin());
                }
            }
        }
    }

    /// The unit event kinds the monster sound match wires (every other kind falls to its silent wildcard arm). A kind
    /// added to `UnitEventKind` fails this test (named here) instead of every build. Wired includes an
    /// explicit silent arm: `LevelCleared` has no unit sound; its cue is the music Den stinger.
    #[test]
    fn unit_event_kinds_wired() {
        const WIRED: &[&str] = &["Spawned", "AttackStarted", "Hit", "Died", "Removed", "PlayerAttacked", "SkillStarted", "SkillAction", "Resurrected", "FleeStarted", "Taunted", "LevelCleared"];
        let src = include_str!("../../../../d2r-engine/crates/d2r-render-skills/src/map_units.rs");
        let body = src.split("pub enum UnitEventKind {").nth(1).expect("UnitEventKind in map_units.rs");
        let body = &body[..body.find("\n}").expect("end of UnitEventKind")];
        let kinds: Vec<&str> = body
            .lines()
            .filter(|l| l.starts_with("    ") && !l.starts_with("     ") && l.trim_start().starts_with(|c: char| c.is_ascii_uppercase()))
            .map(|l| l.trim().split([' ', ',', '{', '(']).next().unwrap())
            .collect();
        let unwired: Vec<&str> = kinds.iter().copied().filter(|k| !WIRED.contains(k)).collect();
        let gone: Vec<&str> = WIRED.iter().copied().filter(|k| !kinds.contains(k)).collect();
        eprintln!("unit event kinds {kinds:?}");
        assert!(unwired.is_empty(), "unit event kinds without a sound arm (silent through the wildcard arm until wired in `monsters`): {unwired:?}");
        assert!(gone.is_empty(), "wired kinds no longer in UnitEventKind: {gone:?}");
    }

    /// cleared Den clear route: `LevelCleared` plays nothing in the unit dispatch (no voice at the unit, no
    /// unwired-event line) and queues no stinger; the clear's single music handoff (`level_cleared` with the Den of
    /// Evil levels.txt Id, as monsters sends it once per run) queues exactly one `den` stinger, another quest level
    /// none. Music is off while the queue is read so the music director does not drain it. Fails without an installed
    /// game.
    #[test]
    fn cleared_level_cleared_silent_unit_dispatch_one_den_stinger() {
        use d2r_audio::music as music;
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let music_was = music::music_enabled();
        music::set_music_enabled(false);
        let _ = music::take_stinger_requests();
        let wav = std::env::temp_dir().join("sound-cleared.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let id = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            let id = r.spawn(k, [1100.0, 0.0, 1000.0], 0.0);
            let _ = r.damage(id, 1_000_000, "test", None);
            id
        });
        // The spawn and death cues end before the clear.
        for _ in 0..180 {
            a.tick(player, 1.0 / 60.0);
        }
        HISTORY.lock().unwrap().clear();
        let cleared = with_units(|r| r.level_cleared(id, "Den of Evil"));
        for _ in 0..6 {
            a.tick(player, 1.0 / 60.0);
        }
        let unit = format!("unit {id} ");
        let voiced: Vec<String> = HISTORY.lock().unwrap().iter().filter(|e| e.1.contains(&unit)).map(|e| e.1.clone()).collect();
        let unwired = a.said.contains("unwired event LevelCleared");
        let from_dispatch: Vec<&str> = music::take_stinger_requests().iter().map(|s| s.event).collect();
        let other_level = music::level_cleared(74);
        let den = music::level_cleared(music::DEN_LEVEL);
        let handoff: Vec<&str> = music::take_stinger_requests().iter().map(|s| s.event).collect();
        drop(a);
        music::set_music_enabled(music_was);
        assert!(cleared, "level_cleared found the dead unit");
        assert!(voiced.is_empty(), "LevelCleared voiced the unit: {voiced:?}");
        assert!(!unwired, "LevelCleared fell to the unwired wildcard arm");
        assert!(from_dispatch.is_empty(), "the unit dispatch queued a stinger: {from_dispatch:?}");
        assert_eq!(other_level, None);
        assert_eq!(den, Some("den"));
        assert_eq!(handoff, ["den"], "one Den stinger per handoff");
    }

    /// A registry monster's cast plays skills.txt `stsound` at the cast start (SkillStarted) and `dosound`
    /// at the action frame (SkillAction), placed at the unit: MonFrozenArmor (209: stsound `monster_cast_cold`,
    /// dosound `sorceress_frozenarmor`), Resurrect (181: stsound `fallenshaman_resurrect_cast`, no dosound).
    /// Fails without an installed game.
    #[test]
    fn mcast_monster_cast_plays_stsound_then_dosound() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-mcast.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let sk = |slot: u8, skill: &str, skill_id: i32| d2r_render::map_units::MonSkill {
            slot,
            skill: skill.into(),
            skill_id,
            level: 1,
            mode_cell: "A1".into(),
            mode: Some(UnitMode::Attack1),
            ..Default::default()
        };
        let unit = with_units(|r| {
            let mut kind = UnitKind::hell_bovine();
            kind.skills = vec![sk(1, "MonFrozenArmor", 209), sk(2, "Resurrect", 181)];
            let k = r.add_kind(kind);
            r.spawn(k, [1100.0, 0.0, 1000.0], 0.0)
        });
        let starts = || HISTORY.lock().unwrap().iter().filter(|e| e.1.contains("stsound") || e.1.contains("dosound")).map(|e| (e.0, e.1.clone(), e.2.clone())).collect::<Vec<_>>();
        let names = |a: &Audio| HISTORY.lock().unwrap().iter().map(|e| format!("{:.3} {} | {}", e.0, e.1, e.2)).collect::<Vec<_>>().join("; ") + &format!(" (ticks {})", a.ticks);
        a.tick(player, 1.0 / 60.0);
        assert!(with_units(|r| r.start_skill(unit, 0, 1, player, None)), "cast starts");
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let log1 = names(&a);
        assert!(log1.contains("monster_cast_cold"), "stsound at the cast start: {log1}");
        assert!(!log1.contains("sorceress_frozenarmor"), "no dosound before the action: {log1}");
        assert!(with_units(|r| r.skill_action(unit)).is_some(), "action");
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let log2 = names(&a);
        assert!(log2.contains("sorceress_frozenarmor"), "dosound at the action frame: {log2}");
        assert!(with_units(|r| r.start_skill(unit, 1, 1, player, None)), "second cast starts");
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let log3 = names(&a);
        assert!(log3.contains("fallenshaman_resurrect_cast"), "Resurrect stsound: {log3}");
        eprintln!("mcast: {:?}", starts());
        drop(a);
    }

    /// `Taunted` of a Blood Raven unit plays her monsounds `Taunt` (`monster_bloodraven_taunt_1`) at the
    /// unit at once from the locale tree (`IsLocal` 1: `data/local/sfx/...`, islocal); a fallen1 unit (no Taunt
    /// value) taunts silently; Andariel's `monster_andariel_taunt_1` plays too. Prints the installed sfx paths with
    /// "taunt" in them. Fails without an installed game.
    #[test]
    fn taunt_boss_taunt_on_the_pre_action() {
        let _serial = serial();
        let mut casc = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let taunt_files: Vec<String> = casc.list().map(|l| l.into_iter().filter(|e| e.path.contains("/sfx/") && e.path.contains("taunt")).map(|e| format!("{} {}", e.path, e.available)).collect()).unwrap_or_default();
        eprintln!("taunt installed sfx paths with \"taunt\": {taunt_files:#?}");
        drop(casc);
        let wav = std::env::temp_dir().join("sound-taunt.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let [andariel, raven, fallen] = with_units(|r| {
            ["andariel", "bloodraven", "fallen1"].map(|m| {
                let mut kind = UnitKind::hell_bovine();
                kind.monstats = m.into();
                let k = r.add_kind(kind);
                r.spawn(k, [1100.0, 0.0, 1000.0], 0.0)
            })
        });
        let taunts = |who: &str| HISTORY.lock().unwrap().iter().filter(|e| e.1.contains("Taunt") && e.1.contains(who)).count();
        for _ in 0..12 {
            a.tick(player, 1.0 / 60.0);
        }
        HISTORY.lock().unwrap().clear();
        assert!(with_units(|r| r.taunted(fallen)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        assert_eq!(taunts(""), 0, "a row without Taunt stays silent");
        assert!(with_units(|r| r.taunted(raven)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let log: Vec<String> = HISTORY.lock().unwrap().iter().map(|e| format!("{:.3} {} | {}", e.0, e.1, e.2)).collect();
        assert_eq!(taunts("bloodraven"), 1, "one Blood Raven taunt: {log:?}");
        assert!(log.iter().any(|l| l.contains("Taunt") && l.contains("bloodraven_taunt")), "{log:?}");
        assert!(with_units(|r| r.taunted(andariel)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        assert_eq!(taunts("andariel"), 1, "one Andariel taunt");
        drop(a);
    }

    /// idle: the idle tick runs at most once per 60 Hz frame and steps at most 0.1 s; an idle tick keeps the
    /// sound clock and a looping stream going (a looping ambience voice is still playing after 3 s of idle ticks).
    #[test]
    fn idle_sound_keeps_running_while_minimised() {
        use std::time::Duration;
        assert_eq!(idle_due(Duration::from_millis(1)), None);
        assert_eq!(idle_due(Duration::from_millis(16)), None);
        assert_eq!(idle_due(Duration::from_millis(20)), Some(0.02));
        assert_eq!(idle_due(Duration::from_secs(5)), Some(IDLE_MAX_DT));
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-idle.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        a.tick(player, 1.0 / 60.0);
        let voice = a.play_with("idle loop", "object_bonfire_embers_loop_hd", None, Some(Emit::At(player)), 1.0).expect("the embers loop starts");
        let t0 = a.time;
        for _ in 0..180 {
            a.tick(player, idle_due(Duration::from_millis(17)).unwrap());
        }
        assert!(a.time - t0 > 2.9, "the sound clock advances: {}", a.time - t0);
        let playing = a.mixer.lock().map(|m| m.playing(voice)).unwrap_or(false);
        assert!(playing, "the looping voice still plays after 3 s of idle ticks");
        drop(a);
    }

    /// A monster missile launch (Andariel's `andarielspray`) starts its `TravelSound` at the launch point,
    /// the voice follows the flight and the record ends with the flight. Fails without an installed game.
    #[test]
    fn mtravel_monster_missile_travel_sound() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-mtravel.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        d2r_render::map_monster_missile::take_audio_launches();
        HISTORY.lock().unwrap().clear();
        let shared = Arc::new(d2r_render::map_monster_missile::FlightShared::default());
        let launch = d2r_render::map_monster_missile::Launch {
            serial: 7,
            unit: 1,
            monstats: "andariel".into(),
            missile: "andarielspray".into(),
            plan_key: 0,
            origin: [1100.0, 0.0, 1000.0],
            dir: [-1.0, 0.0, 0.0],
            speed_world_per_s: 60.0,
            life_s: 0.5,
            shared,
            policies: vec![],
        };
        d2r_render::map_monster_missile::publish(vec![launch]);
        d2r_render::map_monster_missile::take_launches();
        a.tick(player, 1.0 / 60.0);
        let log: Vec<String> = HISTORY.lock().unwrap().iter().map(|e| format!("{:.3} {} | {}", e.0, e.1, e.2)).collect();
        assert!(log.iter().any(|l| l.contains("andarielspray TravelSound")), "TravelSound started: {log:?}");
        assert_eq!(a.mon_travels.len(), 1);
        let id = MON_TRAVEL_BIT | 7;
        for _ in 0..12 {
            a.tick(player, 1.0 / 60.0);
        }
        let x = a.missile_pos.get(&id).copied().expect("flight position")[0];
        assert!(x < 1100.0 - 5.0, "the voice follows the flight: x {x}");
        for _ in 0..30 {
            a.tick(player, 1.0 / 60.0);
        }
        assert!(a.mon_travels.is_empty(), "the record ends with the flight's life");
        drop(a);
    }

    /// `FleeStarted { sound17: true }` plays the fallen1 monsounds `Flee` (`fallen_flee_1`) at the unit;
    /// `sound17: false` plays nothing; a second cry within 4 counter steps (25 Hz) of the last is skipped, one after
    /// it plays. Fails without an installed game.
    #[test]
    fn flee_flee_cry_on_the_roll_with_the_global_gap() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-flee.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [1000.0f32, 0.0, 1000.0];
        let (fallen, other) = with_units(|r| {
            let mut kind = UnitKind::hell_bovine();
            kind.monstats = "fallen1".into();
            let k = r.add_kind(kind);
            (r.spawn(k, [1100.0, 0.0, 1000.0], 0.0), r.spawn(k, [1120.0, 0.0, 1000.0], 0.0))
        });
        let cries = || HISTORY.lock().unwrap().iter().filter(|e| e.1.contains("Flee")).count();
        for _ in 0..12 {
            a.tick(player, 1.0 / 60.0);
        }
        HISTORY.lock().unwrap().clear();
        assert!(with_units(|r| r.flee_started(fallen, other, false)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        assert_eq!(cries(), 0, "no cry without the roll");
        assert!(with_units(|r| r.flee_started(fallen, other, true)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        let log: Vec<String> = HISTORY.lock().unwrap().iter().map(|e| format!("{:.3} {} | {}", e.0, e.1, e.2)).collect();
        assert_eq!(cries(), 1, "one cry on the roll: {log:?}");
        assert!(log.iter().any(|l| l.contains("Flee") && l.contains("fallen_flee")), "{log:?}");
        assert!(with_units(|r| r.flee_started(other, fallen, true)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        assert_eq!(cries(), 1, "a second cry within 4 counter steps is skipped");
        for _ in 0..12 {
            a.tick(player, 1.0 / 60.0);
        }
        assert!(with_units(|r| r.flee_started(other, fallen, true)));
        for _ in 0..3 {
            a.tick(player, 1.0 / 60.0);
        }
        assert_eq!(cries(), 2, "a cry after the gap plays");
        drop(a);
    }

    /// gains: the Advanced audio sliders reach the mixer at the next sound tick as channel multipliers
    /// value / 100 on the slider's channels (Monsters: monster, act-boss and monster_neutral channels); an unset
    /// slider is 100. Fails without an installed game.
    #[test]
    fn gains_advanced_sliders_set_channel_multipliers() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-gains.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let p = [1000.0f32, 0.0, 1000.0];
        a.tick(p, 1.0 / 60.0);
        let mul = |a: &Audio, ch: &str| a.mixer.lock().unwrap().channel_multiplier(ch);
        assert_eq!(mul(&a, "sfx/monster_hd"), 1.0, "unset slider: 100");
        set_category_volume(Category::Monsters, 50);
        set_category_volume(Category::Vo, 0);
        assert_eq!((category_volume(Category::Monsters), category_volume(Category::Vo)), (50, 0));
        a.tick(p, 1.0 / 60.0);
        for ch in Category::Monsters.channels() {
            assert_eq!(mul(&a, ch), 0.5, "{ch}");
        }
        assert_eq!(mul(&a, "vo"), 0.0);
        assert_eq!(mul(&a, "sfx"), 1.0, "SFX untouched");
        set_category_volume(Category::Monsters, 250);
        a.tick(p, 1.0 / 60.0);
        assert_eq!(mul(&a, "sfx/act-boss_hd"), 1.0, "values above 100 count as 100");
        for v in &LIVE_CAT {
            v.store(255, std::sync::atomic::Ordering::Relaxed);
        }
        a.tick(p, 1.0 / 60.0);
        assert_eq!(mul(&a, "vo"), 1.0, "reset to the start value");
        drop(a);
    }

    /// live: the options rows Sound On, 3D Positional Sound and Sound Compressor apply at the next sound tick
    /// without a restart: off = mixer muted (voices play on), compressors bypassed, positioned voices centred at
    /// full level; on again = heard, compressors run, the playing positioned voice is placed again. The capture
    /// is silent while Sound On is off. Fails without an installed game.
    #[test]
    fn live_switches_apply_at_the_next_tick() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-live.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let p = [1000.0f32, 0.0, 1000.0];
        let w = [1300.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = (api::take_missile_events(), api::take_life_events());
        let ev = |id, kind, w| api::MissileEvent { id, kind, skill: "Fire Bolt".into(), missile: "firebolt".into(), world: w };
        a.travel_seq = 1;
        a.travels.push(Travel { id: 1, missile: "firebolt".into(), units: 1, voice: None, what: "live firebolt".into(), cancelled: false, table: None, anchor: p, serials: Vec::new() });
        api::publish_missiles(vec![ev(701, api::MissileEventKind::Spawn, p)], vec![api::LiveMissile { id: 701, missile: "firebolt".into(), world: w }]);
        a.pending.push((0.0, Then::Start { what: "live firebolt".into(), name: "sorceress_firebolt_1".into(), stop_after: Some(3.0), travel: Some(1) }));
        let live = |a: &mut Audio| {
            api::publish_missiles(Vec::new(), vec![api::LiveMissile { id: 701, missile: "firebolt".into(), world: w }]);
            a.tick(p, dt);
        };
        live(&mut a);
        live(&mut a);
        let v = a.travels[0].voice.expect("travel voice started");
        let state = |a: &Audio| {
            let m = a.mixer.lock().unwrap();
            (m.mute, m.bypass_compressors, a.spatial, m.matrix_of(v).expect("voice playing"))
        };
        let (mute, bypass, spatial, matrix) = state(&a);
        assert!(!mute && !bypass && spatial && matrix.is_some(), "start: on, compressors run, positioned");
        let frames_on = { a.mixer.lock().unwrap().stats.rendered_frames };
        set_enabled(false);
        set_compressor(false);
        set_spatial(false);
        live(&mut a);
        let (mute, bypass, spatial, matrix) = state(&a);
        assert!(mute && bypass && !spatial && matrix.is_none(), "off at the next tick: muted, bypassed, centred");
        assert!(!super::enabled() && !super::compressor() && !super::spatial());
        let frames_off0 = a.mixer.lock().unwrap().stats.rendered_frames;
        for _ in 0..20 {
            live(&mut a);
        }
        assert!(a.mixer.lock().unwrap().stats.rendered_frames > frames_off0 && frames_off0 > frames_on, "the mix runs on while muted");
        assert!(a.mixer.lock().unwrap().playing(v), "the voice plays on unheard");
        set_enabled(true);
        set_compressor(true);
        set_spatial(true);
        live(&mut a);
        let (mute, bypass, spatial, matrix) = state(&a);
        assert!(!mute && !bypass && spatial && matrix.is_some(), "on again: heard, compressors run, placed again");
        for v in [&LIVE_ON, &LIVE_3D, &LIVE_COMP] {
            v.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        api::publish_missiles(vec![ev(701, api::MissileEventKind::End, w)], Vec::new());
        for _ in 0..10 {
            a.tick(p, dt);
        }
        // The capture: silent while Sound On was off (ticks 3..23 = about 50 ms .. 383 ms of sim time).
        let path = std::env::temp_dir().join("sound-live.wav");
        drop(a);
        let bytes = std::fs::read(&path).expect("capture written");
        let pcm: Vec<i16> = bytes[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let per_tick = 48_000 / 60 * 2;
        let peak = |from: usize, to: usize| pcm[(from * per_tick).min(pcm.len())..(to * per_tick).min(pcm.len())].iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let (p_on, p_off) = (peak(0, 2), peak(4, 22));
        eprintln!("live capture peaks: on {p_on}, while Sound On off {p_off}");
        assert_eq!(p_off, 0, "silent while Sound On is off");
    }

    /// A skill ticker's units (cast `run_tickers`: Thunder Storm strikes, Chain Lightning legs) push
    /// their life events in the frame they start, with no cast in that frame: each plays its row's
    /// TravelSound; two units of one row in the same frame share a voice. Fails without a game.
    #[test]
    fn ticker_units_travel_sound() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-ticker.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let _ = api::take_life_events();
        a.tick(p, dt);
        let t0 = a.time;
        let life = |skill: u32, missile: &str, x: f32| api::LifeEvent { skill, missile: missile.into(), program: "test".into(), after_cast_s: 0.0, life_s: 0.36, world: [x, 0.0, 1000.0], live_end: false };
        api::push_life(life(57, "thunderstorm1", 1010.0));
        api::push_life(life(53, "chainlightning", 1020.0));
        api::push_life(life(53, "chainlightning", 1030.0));
        a.cast_units();
        for _ in 0..60 {
            a.tick(p, dt);
        }
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        let got: Vec<(f64, String, String)> = h.iter().filter(|(t, e, ..)| *t >= t0 && e.contains("(ticker unit)")).map(|(t, e, s, _)| (*t - t0, e.clone(), s.clone())).collect();
        eprintln!("ticker {got:?}");
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().any(|(_, e, s)| e.contains("thunderstorm1") && s.starts_with("sorceress_thunder")), "{got:?}");
        assert!(got.iter().any(|(_, e, s)| e.contains("chainlightning") && s.starts_with("sorceress_lightning")), "{got:?}");
        assert!(got.iter().all(|(t, ..)| *t < 0.05), "{got:?}");
    }

    #[test]
    fn installed_blessed_hammer_travel_waits_for_the_released_missile() {
        use d2r_render::map_particles::castapi as api;
        let _serial = serial();
        let wav = std::env::temp_dir().join(format!("sound-hammer-{}.wav", std::process::id()));
        let mut audio = Audio::open(Kind::Capture(wav.display().to_string())).unwrap();
        let world = [1000., 0., 1000.];
        let dt = 1. / 60.;
        let sounds = audio.skill_row(112).unwrap();
        assert_eq!(sounds.start.as_deref(), Some("paladin_holybolt_cast"));
        assert_eq!(sounds.missile.as_deref(), Some("blessedhammer"));
        let row = audio.missile_row("blessedhammer").unwrap();
        assert_eq!(row.travel.as_deref(), Some("paladin_blessedhammer_1"));
        assert_eq!(row.hit.as_deref(), Some("paladin_holybolt_impact_1"));

        let _ = (api::take_life_events(), api::take_hit_events(), api::take_missile_events());
        let start = audio.time;
        audio.casts_now.push(CastNote { skill: 112, target: world, release: Some(0.36), sounds });
        audio.cast_units();
        for _ in 0..25 {
            audio.tick(world, dt);
        }
        assert!(audio.travels.iter().all(|voice| voice.missile != "blessedhammer"));

        api::push_life(api::LifeEvent { skill: 112, missile: "blessedhammer".into(),
            program: "Blessed Hammer test release".into(), after_cast_s: 0., life_s: 4.8,
            world, live_end: true });
        audio.cast_units();
        audio.tick(world, dt);
        let travel = audio.travels.iter().find(|cue| cue.missile == "blessedhammer").unwrap();
        assert!(travel.voice.is_some() && travel.table.is_none());
        api::push_hit(api::HitEvent { skill: "Blessed Hammer".into(), missile: "blessedhammer".into(),
            after_cast_s: 0., world, hit_sound: row.hit, wall: false });
        audio.cast_units();
        audio.tick(world, dt);
        let history = HISTORY.lock().unwrap();
        assert_eq!(history.iter().filter(|(time, what, name, _)| *time >= start
            && what.contains("112 blessedhammer TravelSound")
            && name.starts_with("paladin_blessedhammer_")).count(), 1);
        assert_eq!(history.iter().filter(|(time, what, name, _)| *time >= start
            && what.contains("Blessed Hammer blessedhammer HitSound")
            && name.starts_with("paladin_holybolt_impact_")).count(), 1);
    }

    /// A live Chain Lightning leg (initial lifetime
    /// 0.2 s) keeps its TravelSound voice until the lifecycle End at the live end: 0.6 s when the target walked away
    /// (not cut at 0.2 s), 0.1 s when a unit walked in. A leg without `live_end` still stops at its start life.
    /// Fails without an installed game.
    #[test]
    fn live_leg_travel_stops_at_live_end() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-live-leg.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let row = a.missile_row("chainlightning").expect("chainlightning row");
        eprintln!("chainlightning TravelSound {:?} Range {:?} frames", row.travel, row.range_frames);
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        // (live_end, End event after s or None) -> the voice's playing time.
        let mut run = |live: bool, end_at: Option<f64>| -> f64 {
            let _ = api::take_life_events();
            let _ = api::take_missile_events();
            a.tick(p, dt);
            let t0 = a.time;
            api::push_life(api::LifeEvent { skill: 53, missile: "chainlightning".into(), program: "test".into(), after_cast_s: 0.0, life_s: 0.2, world: [1020.0, 0.0, 1000.0], live_end: live });
            a.cast_units();
            a.tick(p, dt);
            let v = a.travels.last().and_then(|t| t.voice).expect("leg voice started");
            let mut ended = false;
            let mut stopped = None;
            // 2.5 s: the stop plus the row's Fade Out (sorceress_lightning_hd_1: 25 ticks = 1.0 s), while `playing` stays true.
            for _ in 0..150 {
                if let Some(e) = end_at.filter(|e| !ended && a.time - t0 >= *e) {
                    ended = true;
                    let _ = e;
                    api::publish_missiles(vec![api::MissileEvent { id: 1, kind: api::MissileEventKind::End, skill: "Chain Lightning".into(), missile: "chainlightning".into(), world: [1040.0, 0.0, 1000.0] }], Vec::new());
                }
                a.tick(p, dt);
                if stopped.is_none() && !a.mixer.lock().unwrap().playing(v) {
                    stopped = Some(a.time - t0);
                }
            }
            a.travels.clear();
            stopped.unwrap_or(f64::INFINITY)
        };
        let away = run(true, Some(0.6));
        let walk_in = run(true, Some(0.1));
        let old = run(false, None);
        eprintln!("live leg voice: walk-away end 0.6 s -> stopped {away:.3}s; walk-in end 0.1 s -> {walk_in:.3}s; no live_end -> {old:.3}s");
        // Each time = its stop + the same Fade Out, so the stops compare against the start-life run (stop at 0.2 s).
        assert!(old.is_finite() && old >= 0.2, "no live_end: stopped at the start life, {old:.3}");
        assert!((away - old - 0.4).abs() < 0.05, "walk-away: kept 0.4 s longer, to the live end, {away:.3} vs {old:.3}");
        assert!((walk_in - old + 0.1).abs() < 0.05, "walk-in: stopped 0.1 s earlier, at the live end, {walk_in:.3} vs {old:.3}");
    }

    /// Meteor: meteorcenter (pCltDoFunc 9) plays its `ProgSound` `sorceress_meteor_impact` at elapsed
    /// frame CltParam1 - 2 = 57 after the release (2.28 s), at the cast target. Fails without a game.
    #[test]
    fn meteor_center_prog_sound() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-meteor.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let row = a.missile_row("meteorcenter").expect("meteorcenter row");
        assert_eq!((row.clt_do_func, row.clt_param1, row.prog.as_deref()), (9, Some(59), Some("sorceress_meteor_impact")));
        let s = a.skill_row(56).expect("Meteor skills.txt row");
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        a.tick(p, dt);
        let t0 = a.time;
        a.casts_now.push(CastNote { skill: 56, target: [1040.0, 0.0, 1000.0], release: Some(0.5), sounds: s });
        a.cast_units();
        for _ in 0..(4 * 60) {
            a.tick(p, dt);
        }
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        let got: Vec<(f64, String)> = h.iter().filter(|(t, e, ..)| *t >= t0 && e.contains("meteorcenter ProgSound")).map(|(t, _, s, _)| (*t - t0, s.clone())).collect();
        eprintln!("meteor {got:?}");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!((got[0].0 - (0.5 + 57.0 / 25.0)).abs() < 0.03 && got[0].1.starts_with("sorceress_meteorimpact"), "{got:?}");
    }

    /// Skill hits on cows through the registry each play the cow's get-hit /
    /// death voice, the missile's HitSound at the unit, and impacts by the hit class: Chain Lightning
    /// (chainlightning 64) -> `impact_lightning_1`, Telekinesis (no missile, skills.txt 109) ->
    /// `impact_stun_1`, Glacial Spike / Blizzard -> their HitSound. Fails without an installed game.
    #[test]
    fn skill_unit_hits() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-skill-hits.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [2000.0f32, 0.0, 2000.0];
        let hits: [(&str, Option<&str>); 5] = [("Chain Lightning", Some("chainlightning")), ("Telekinesis", None), ("Glacial Spike", Some("glacialspike")), ("Blizzard", Some("blizzard3")), ("Thunder Storm", Some("thunderstorm1"))];
        let cows: Vec<u64> = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            (0..hits.len())
                .map(|i| {
                    let id = r.spawn(k, [2010.0 + 200.0 * i as f32, 0.0, 2000.0], 0.0);
                    r.unit_mut(id).unwrap().hp = 5;
                    id
                })
                .collect()
        });
        HISTORY.lock().unwrap().clear();
        let dt = 1.0f32 / 60.0;
        for frame in 0..(4 * 60) {
            with_units(|r| {
                if frame == 30 {
                    for (c, (skill, m)) in cows.iter().zip(hits) {
                        r.damage(*c, 1, skill, m);
                    }
                }
                r.advance(dt);
            });
            a.tick(player, dt);
        }
        drop(a);
        with_units(|r| cows.iter().for_each(|c| { r.remove(*c); }));
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, _) in &h {
            eprintln!("start {t:.3}s {e} -> {s}");
        }
        let unit = |i: usize, pat: &str| h.iter().any(|(_, e, s, _)| e.contains(&format!("unit {} ", cows[i])) && (e.contains(pat) || s.starts_with(pat)));
        assert!(unit(0, "impact_lightning"), "Chain Lightning impact");
        assert!(unit(1, "impact_stun"), "Telekinesis impact");
        assert!(!unit(1, "impact_lightning"), "Telekinesis 0x6D keeps its element nibble");
        assert!(unit(2, "sorceress_iceblast_impact"), "Glacial Spike HitSound");
        assert!(unit(3, "sorceress_blizzard_impact"), "Blizzard HitSound");
        assert!(unit(3, "impact_cold"), "Blizzard shard impact by element class 0x3D, as Frost Nova");
        assert!(unit(2, "impact_cold"), "Glacial Spike impact by element class");
        assert!(unit(4, "impact_lightning"), "Thunder Storm impact by element class");
        assert!(unit(3, "cold state onsound") && h.iter().any(|(_, e, s, _)| e.contains("cold state onsound") && s.starts_with("impact_blue")), "Blizzard chill onsound");
        assert!(!unit(2, "cold state onsound"), "Glacial Spike: no ELen, freeze not modelled");
        for i in 0..hits.len() {
            assert!(unit(i, "moo_hit"), "cow {i} get-hit voice");
        }
    }

    /// sorcfire Hydra bolt contact (castapi `push_hit`, wall false): the missiles.txt
    /// `hydra` row's HitSound plays at the contact point at the contact time; two bolts in the same
    /// 25 Hz frame share one voice. Fails without an installed game.
    #[test]
    fn hydra_bolt_contact_hit_sound() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-hydra-contact.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let hit = a.missile_row("hydra").and_then(|r| r.hit).expect("missiles.txt hydra HitSound");
        assert!(hit.starts_with("sorceress_firebolt_impact"), "{hit}");
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        a.tick(p, dt);
        let at = |s: f32, x: f32| api::HitEvent { skill: "Hydra".into(), missile: "hydra".into(), after_cast_s: s, world: [x, 0.0, 1000.0], hit_sound: Some(hit.clone()), wall: false };
        let t0 = a.time;
        api::push_hit(at(0.5, 1040.0));
        api::push_hit(at(0.5, 1041.0));
        api::push_hit(at(1.5, 1060.0));
        a.cast_units(); // the scene's per-frame hook drains the contact queue
        for _ in 0..(3 * 60) {
            a.tick(p, dt);
        }
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        let got: Vec<(f64, String)> = h.iter().filter(|(_, e, ..)| e.contains("Hydra hydra HitSound (unit)")).map(|(t, _, s, _)| (*t - t0, s.clone())).collect();
        eprintln!("hydra contacts {got:?}");
        assert_eq!(got.len(), 2, "{got:?}");
        assert!((got[0].0 - 0.5).abs() < 0.05 && (got[1].0 - 1.5).abs() < 0.05, "{got:?}");
        assert!(got.iter().all(|(_, s)| s.starts_with("sorceress_firebolt_impact")), "{got:?}");
    }

    /// Hydra heads (castapi summon queue): monsounds `hydra` via monstats hydra1. Skill2
    /// `hydra_appear_1` when the skill2 clip starts, `hydra_death_1` + DeaDelay 1 at death; the attack1
    /// cues (category 2 and 3) find no Weapon1 / Attack1 in the row and stay silent. Fails without an
    /// installed game.
    #[test]
    fn hydra_head_sounds() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-hydra.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        HISTORY.lock().unwrap().clear();
        let _ = api::take_summon_events();
        let p = [1000.0f32, 0.0, 1000.0];
        let clips = [("skill2", 0.333f32), ("neutral", 1.0), ("attack1", 2.0), ("neutral", 2.8), ("death", 4.0)].map(|(c, t)| (c.to_string(), t)).to_vec();
        api::push_summon(api::SummonEvent { skill: 62, monstats: "hydra1".into(), hd_dir: "hydra1".into(), world: [1010.0, 0.0, 990.0], clips });
        let dt = 1.0f32 / 60.0;
        a.cast_units();
        for _ in 0..(5 * 60) {
            a.tick(p, dt);
        }
        // Only the summon's starts (the unit registry is global: an earlier test's cows may still report).
        let h: Vec<_> = HISTORY.lock().unwrap().iter().filter(|(_, e, ..)| e.starts_with("summon ")).cloned().collect();
        for (t, e, s, g) in &h {
            eprintln!("start {t:.3}s {e} -> {s} gains {g:?}");
        }
        let appear: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("Skill2")).collect();
        let death: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("DeathSound")).collect();
        assert_eq!((appear.len(), death.len(), h.len()), (1, 1, 2), "{h:?}");
        assert!((appear[0].0 - 0.333).abs() < 0.03 && appear[0].2.starts_with("hydra_appear"), "{appear:?}");
        assert!((death[0].0 - 4.04).abs() < 0.03 && death[0].2.starts_with("hydra_death"), "{death:?}");
        let g = appear[0].3.expect("positioned");
        assert!(g[1] > g[0], "screen right: {g:?}");
    }

    /// Use the terrain layer under the unit to select the
    /// act1_outdoors FootstepMaterial. Layer 6 (outdoors_grass01) gives `light_run_grass_1` on
    /// sfx/ambient/footsteps-player; layer 0 (outdoors_path01, empty material) takes the classic step:
    /// no level under the test point, class 0 (dirt) -> `light_run_dirt_1`. Fails without an installed game.
    #[test]
    fn surface_footstep_layer() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-step.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        HISTORY.lock().unwrap().clear();
        // Ring texels: column < 1152 (x mod 180 < 90 HD) layer 6, else layer 0.
        let n = footstep::RING_TEXELS;
        let mut b = vec![0u8; n * n * 4];
        for y in 0..n {
            for x in 0..n {
                b[(y * n + x) * 4 + 2] = if x < n / 2 { 6 << 4 } else { 0 };
            }
        }
        // 5040 = 28 * 180: x 5050 -> column 128, x 5150 -> column 1408 (path).
        footstep::insert("test-step", footstep::LayerMap::from_u5([5040.0, 5040.0, 5200.0, 5200.0], "act1_outdoors".into(), &b, false).unwrap());
        a.footstep("run", 0.1, true, [5050.0, 0.0, 5100.0]);
        a.footstep("run", 0.4, true, [5150.0, 0.0, 5100.0]);
        // y = 10 shifts both axes by -12.25 HD: x 5100 -> 5087.75 (column 611, grass), walking.
        a.footstep("walk", 0.7, false, [5100.0, 10.0, 5100.0]);
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, g) in &h {
            eprintln!("start {t:.3}s {e} -> {s} gains {g:?}");
        }
        let foley = h.iter().filter(|(_, e, ..)| e.contains("foley")).count();
        let surface: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("footstep surface")).map(|x| x.2.clone()).collect();
        assert_eq!(foley, 3, "{h:?}");
        assert_eq!(surface.len(), 2, "{h:?}");
        assert!(surface[0].starts_with("light_run_grass") && surface[1].starts_with("light_walk_grass"), "{surface:?}");
        let classic: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("footstep classic")).map(|x| x.2.clone()).collect();
        assert_eq!(classic.len(), 1, "{h:?}");
        assert!(classic[0].starts_with("light_run_dirt"), "{classic:?}");
        // A Hell Bovine's walk cue: base id = monsounds Footstep medium_walk_dirt_1 (*Index 2768 = 0xad0,
        // medium_), on grass -> medium_walk_grass_1; on the path layer -> the classic step, class 0 = dirt.
        HISTORY.lock().unwrap().clear();
        for x in [5050.0f32, 5150.0] {
            let c = units::UnitClip { id: 991, monstats: "hellbovine".into(), hd_dir: "hellbovine".into(), clip: "walk".into(), t: 0.1, dur: 1.0, looped: true, world: [x, 0.0, 5100.0] };
            a.cue(Some(c.id), &c.monstats, &c.clip, c.world, 1, "test cow walk");
        }
        let h = HISTORY.lock().unwrap().clone();
        let names: Vec<_> = h.iter().map(|x| (x.1.clone(), x.2.clone())).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names[0].0.contains("footstep surface") && names[0].1.starts_with("medium_walk_grass"), "{names:?}");
        assert!(names[1].0.contains("footstep classic") && names[1].1.starts_with("medium_walk_dirt"), "{names:?}");

        // Exercise the peer marker over grass. A missing window would silently use dirt instead.
        let take = || std::mem::take(&mut *STARTS.lock().unwrap_or_else(|e| e.into_inner()));
        take();
        let amazon = "data/hd/character/player/amazon.json";
        let marker = [(0.0, 0.1, true)]; // hth_throw category 1, before the settle event
        a.clip_events(AvatarId::Sorceress, Some(77), amazon, "", "hth_throw", &marker, false, [5050.0, 0.0, 5100.0]);
        let peer = take();
        let _ = footstep::remove("test-step");
        assert_eq!(peer.len(), 2, "one foley and one step: {peer:?}");
        assert!(peer.iter().any(|r| r.0.contains("footstep foley player 77")), "{peer:?}");
        let step = peer.iter().find(|r| r.0.contains("footstep surface player 77")).unwrap_or_else(|| panic!("no peer surface step: {peer:?}"));
        assert!(step.1.starts_with("light_walk_grass") && step.4, "positioned grass step: {step:?}");
        let row = a.bank.row_named(&step.1).expect("installed grass step");
        assert_eq!((&step.2, step.3), (&row.channel, row.priority), "peer uses its own row without the hero bonus");
        assert_ne!(step.2, "sfx/ambient/footsteps-player");
    }

    /// Check states.txt `onsound` when a registry unit enters
    /// `freeze` (`impact_bluemotize_1`) or `poison` (`impact_poison_1`): once per entry, a refresh or a
    /// stronger poison while it lasts is silent, a new freeze after the thaw sounds again. The mode gate:
    /// a hit on the frozen unit (no get-hit) plays the missile HitSound but no impact and no hurt voice;
    /// the freezing hit itself loses its impacts and hurt voice. Fails without an installed game.
    #[test]
    fn freeze_and_poison_state_sounds() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-states.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let player = [4000.0f32, 0.0, 4000.0];
        let [ice, sick, spike]: [u64; 3] = with_units(|r| {
            let k = r.add_kind(UnitKind::hell_bovine());
            std::array::from_fn(|i| {
                let id = r.spawn(k, [4010.0 + 200.0 * i as f32, 0.0, 4000.0], 0.0);
                r.unit_mut(id).unwrap().hp = 50;
                id
            })
        });
        let dt = 1.0f32 / 60.0;
        for frame in 0..(6 * 60) {
            with_units(|r| {
                match frame {
                    30 => {
                        assert!(r.freeze(ice, 50), "freeze applied");
                        assert!(r.poison(sick, 1, 100, "test poison"), "poison applied");
                    }
                    // A refresh while frozen, a hit on the frozen unit, a stronger poison: no onsound.
                    40 => assert!(r.freeze(ice, 50)),
                    45 => {
                        r.damage(ice, 1, "Glacial Spike", Some("glacialspike"));
                        assert!(r.poison(sick, 2, 100, "test poison"), "stronger poison replaces");
                    }
                    // The freezing hit: the Hit event (get-hit) and the freeze in the same registry frame.
                    90 => {
                        r.damage(spike, 1, "Glacial Spike", Some("glacialspike"));
                        assert!(r.freeze(spike, 50));
                    }
                    // After the thaw (about 2.7 s): a new freeze sounds again.
                    240 => assert!(r.freeze(ice, 25)),
                    _ => {}
                }
                r.advance(dt);
                // The registry's 25 Hz game frame (thaw, poison ticks), as map_monsters steps it.
                r.step_frames(dt);
            });
            a.tick(player, dt);
        }
        drop(a);
        with_units(|r| [ice, sick, spike].iter().for_each(|c| {
            r.remove(*c);
        }));
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, _) in &h {
            eprintln!("start {t:.3}s {e} -> {s}");
        }
        let of = |id: u64, pat: &str| h.iter().filter(|(_, e, ..)| e.starts_with(&format!("unit {id} ")) && e.contains(pat)).map(|(t, _, s, _)| (*t, s.clone())).collect::<Vec<_>>();
        let f = of(ice, "freeze state onsound");
        assert_eq!(f.len(), 2, "{f:?}");
        assert!((f[0].0 - 0.5).abs() < 0.05 && (f[1].0 - 4.0).abs() < 0.05, "{f:?}");
        assert!(f.iter().all(|(_, s)| s.starts_with("impact_blue")), "{f:?}");
        let p = of(sick, "poison state onsound");
        assert_eq!(p.len(), 1, "{p:?}");
        assert!((p[0].0 - 0.5).abs() < 0.05 && p[0].1.starts_with("impact_poison"), "{p:?}");
        // The hit on the frozen unit: missile HitSound only.
        assert_eq!(of(ice, "hit by Glacial Spike glacialspike HitSound").len(), 1, "{h:?}");
        assert!(of(ice, "get-hit impact").is_empty() && of(ice, "HitSound (HitDelay").is_empty(), "{h:?}");
        // The freezing hit: onsound and missile HitSound, the impacts and the hurt voice dropped.
        let s = of(spike, "freeze state onsound");
        assert!(s.len() == 1 && (s[0].0 - 1.5).abs() < 0.05, "{s:?}");
        assert_eq!(of(spike, "hit by Glacial Spike glacialspike HitSound").len(), 1, "{h:?}");
        assert!(of(spike, "get-hit impact").is_empty() && of(spike, "HitSound (HitDelay").is_empty(), "{h:?}");
        assert!(of(sick, "get-hit impact").is_empty(), "poison alone is no hit");
    }

    /// A hero clip's weapon event (category 2) plays the
    /// sound of the hero's weapon hit class (SOURCE table `PLAYER_WEAPON_SOUNDS`) at the event's clip time, for
    /// the local hero and for another player; a bow plays none; Double Throw's clip has no weapon event; a player
    /// without a published class is silent; another player's footsteps stay silent. Seven classes, one clip each at
    /// least, through the same path the drawn heroes take (`clip_events`).
    #[test]
    fn events_hero_clip_weapon_events_play_the_hit_class_sound() {
        let _serial = serial();
        d2r_assets::gamefiles::require();
        let wav = std::env::temp_dir().join("sound-events.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let take = || std::mem::take(&mut *WEAPON_EVENTS.lock().unwrap_or_else(|e| e.into_inner()));
        let s = AvatarId::Sorceress;
        let at = [4000.0, 0.0, 4000.0];
        let full = [(0.0f32, 5.0f32, true)];
        let hero = |c: &str| format!("data/hd/character/player/{c}.json");
        // (class, clip, the local hero's hit class, the weapon event's clip time, the sound)
        let cases: [(&str, &str, u8, f32, Option<&str>); 12] = [
            ("amazon", "2ht_attack1", 7, 0.0, Some("weapon_2ht_1")),
            ("amazon", "1ht_attack1", 6, 0.0, Some("weapon_1ht_1")),
            ("amazon", "bow_attack1", 10, 0.0, None),
            ("sorceress", "stf_attack1", 9, 0.1, Some("weapon_staff_1")),
            ("sorceress", "hth_attack1", 1, 0.133, Some("weapon_punch_1")),
            ("barbarian", "1ss_attack1", 3, 0.133, Some("weapon_1hs_large_1")),
            ("barbarian", "1hs_leap_air_attack", 5, 0.0, Some("weapon_2hs_large_1")),
            ("barbarian", "1ss_doublethrow", 6, 0.0, None),
            ("assassin", "ht1_attack1", 3, 0.033, Some("weapon_1hs_large_1")),
            ("druid", "1hs_attack1", 8, 0.1, Some("weapon_1hs_large_1")),
            ("paladin", "1hs_attack1", 2, 0.067, Some("weapon_1hs_small_1")),
            ("necromancer", "1hs_attack1", 4, 0.1, Some("weapon_2hs_small_1")),
        ];
        let mut bad = Vec::new();
        for (class, clip, hit, ts, want) in cases {
            for peer in [None, Some(77u32)] {
                let mut peers = HashMap::new();
                peers.insert(77u32, hit);
                set_hero_hit_classes(HeroHitClasses { local_id: Some(1), local: Some(hit), peers });
                take();
                a.clip_events(s, peer, &hero(class), "", clip, &full, false, at);
                let got = take();
                let ok = match want {
                    Some(name) => got.len() == 1 && got[0].0 == peer && got[0].1 == clip && (got[0].2 - ts).abs() < 0.002 && got[0].3 == name,
                    None => got.is_empty(),
                };
                println!("EVENTS {class} {clip} peer {peer:?} hit {hit}: {got:?} (want {want:?} at {ts}s)");
                if !ok {
                    bad.push(format!("{class} {clip} peer {peer:?}: {got:?}, want {want:?} at {ts}"));
                }
            }
        }
        // The event fires once, in the window that holds its clip time: not before, not again.
        set_hero_hit_classes(HeroHitClasses { local_id: None, local: Some(3), peers: HashMap::new() });
        take();
        a.clip_events(s, None, &hero("barbarian"), "", "1ss_attack1", &[(0.0, 0.1, true)], false, at);
        a.clip_events(s, None, &hero("barbarian"), "", "1ss_attack1", &[(0.1, 0.2, false)], false, at);
        a.clip_events(s, None, &hero("barbarian"), "", "1ss_attack1", &[(0.2, 0.5, false)], false, at);
        let got = take();
        assert!(got.len() == 1 && (got[0].2 - 0.133).abs() < 0.002, "one swing at 0.133 s: {got:?}");
        // Another player without a weapon in hand swings with the unarmed class (hth).
        a.clip_events(s, Some(91), &hero("sorceress"), "", "hth_attack1", &full, false, at);
        let got = take();
        assert!(got.len() == 1 && got[0].3 == "weapon_punch_1", "unarmed peer: {got:?}");
        // No published hit class (the map viewer's own avatar): silent.
        *HIT_CLASSES.lock().unwrap_or_else(|e| e.into_inner()) = None;
        a.clip_events(s, None, &hero("barbarian"), "", "1ss_attack1", &full, false, at);
        assert!(take().is_empty(), "no hit class: silent");
        assert!(bad.is_empty(), "weapon events: {bad:#?}");
        // The missing-clip note names the class file, not the Sorceress fallback.
        let barb = player_timeline_path(&hero("barbarian")).unwrap();
        assert!(missing_clip_note(&barb).starts_with(&format!("absent from {barb}")), "{}", missing_clip_note(&barb));
        assert!(!missing_clip_note(&barb).contains("no timeline in"));
        assert_eq!(missing_clip_note(cast::SORC_TIMELINES), format!("absent from {}", cast::SORC_TIMELINES));
    }

    /// audio-followups 2026-12-11 (installed data): another player's footstep (category 1) and id events play on its
    /// unit. Foley, steps and `PlaySoundById` use the peer's position, channel and row priority.
    /// The local hero's sounds are centred with a priority bonus of 80, and steps use the player channel.
    #[test]
    fn followups_other_player_footsteps_and_id_events_play_on_its_unit() {
        let _serial = serial();
        d2r_assets::gamefiles::require();
        let wav = std::env::temp_dir().join("sound-peer-steps.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let take = || std::mem::take(&mut *STARTS.lock().unwrap_or_else(|e| e.into_inner()));
        let at = [4000.0, 0.0, 4000.0];
        let full = [(0.0f32, 1.0f32, true)];
        // Amazon `hth_throw` (installed): category 1 at 0.067 s, PlaySoundById light_settle_hd4 at 0.2 s.
        let amazon = "data/hd/character/player/amazon.json";
        take();
        a.hero = true; // as steps_unit sets it for the local hero
        a.clip_events(AvatarId::Sorceress, None, amazon, "", "hth_throw", &full, false, at);
        a.hero = false;
        let local = take();
        a.clip_events(AvatarId::Sorceress, Some(77), amazon, "", "hth_throw", &full, false, at);
        let peer = take();
        for r in local.iter().chain(&peer) {
            println!("FOLLOWUPS {r:?}");
        }
        let row = |v: &[(String, String, String, i64, bool)], pat: &str| v.iter().find(|r| r.0.contains(pat)).cloned().unwrap_or_else(|| panic!("no {pat}: {v:?}"));
        let base = |name: &str| a.bank.row_named(name).map(|r| (r.channel.clone(), r.priority)).unwrap_or_else(|| panic!("row {name}"));
        assert_eq!(local.len(), 3, "foley, step, id: {local:?}");
        assert_eq!(peer.len(), 3, "foley, step, id: {peer:?}");
        let bonus = d2r_audio::mix::LOCAL_PLAYER_PRIORITY_BONUS;
        for (pat, step) in [("footstep foley", false), ("footstep classic", true), (" id", false)] {
            let l = row(&local, pat);
            let p = row(&peer, pat);
            let (ch, prio) = base(&p.1);
            assert!(p.0.contains("player 77") && p.4, "peer {pat}: {p:?}");
            assert_eq!((p.2.as_str(), p.3), (ch.as_str(), prio), "peer {pat}: the row's channel and Priority");
            assert!(!l.4, "local {pat} centred: {l:?}");
            assert_eq!(l.3, base(&l.1).1 + bonus, "local {pat}: Priority + 0x50");
            if step {
                assert_eq!(l.2, "sfx/ambient/footsteps-player", "local step channel");
                assert_ne!(p.2, "sfx/ambient/footsteps-player", "peer step channel");
            }
        }
        assert!(row(&peer, " id player 77").1.starts_with("light_settle"), "{peer:?}");
    }

    /// The clip-time windows. A run clip entered mid-phase (the run clock kept running under a run + cast)
    /// sounds only the elapsed part; a clip that began this tick starts at its time 0 (the old rule).
    #[test]
    fn clip_windows_rules() {
        assert_eq!(clip_windows(Some(0.1), 0.2, 0.6, true, Some(0.1)), vec![(0.1, 0.2, false)]);
        assert_eq!(clip_windows(Some(0.2), 0.2, 0.6, true, Some(0.0)), vec![]);
        assert_eq!(clip_windows(Some(0.5), 0.05, 0.6, true, Some(0.1)), vec![(0.5, 0.6, false), (0.0, 0.05, true)]);
        // First tick, or a new clip that began within the elapsed time: from 0, inclusive.
        assert_eq!(clip_windows(None, 0.3, 0.6, true, None), vec![(0.0, 0.3, true)]);
        assert_eq!(clip_windows(None, 0.016, 0.6, false, Some(0.016)), vec![(0.0, 0.016, true)]);
        assert_eq!(clip_windows(Some(0.9), 0.016, 1.2, false, Some(0.016)), vec![(0.0, 0.016, true)]);
        // The run resumes at phase 0.40 after the cast: only (0.384, 0.40], not every step from 0.
        let w = clip_windows(None, 0.40, 0.5666667, true, Some(0.016));
        assert_eq!(w.len(), 1);
        assert!((w[0].0 - 0.384).abs() < 1e-4 && w[0].1 == 0.40 && !w[0].2, "{w:?}");
    }

    /// High-IAS non-looped attack restarts and fresh attack clip entries must preserve `t = 0.0` onset events
    /// even when clip playback speed advances `now` past `elapsed + ENTRY_SLACK_S` within one tick, while normal
    /// playback still fires `t = 0.0` once and looped run-clip mid-phase resumes keep the `ENTRY_SLACK_S` guard.
    #[test]
    fn clip_windows_high_ias_restart_preserves_t0() {
        let hits_t0 = |windows: &[(f32, f32, bool)]| {
            let ts = 0.0f32;
            windows.iter().any(|&(a, b, incl)| (ts > a || (incl && ts >= a)) && ts <= b)
        };
        // Consecutive high-IAS restart of the same non-looped attack clip (now = 0.08 > 0.016 + 0.04).
        let restart = clip_windows(Some(0.45), 0.08, 0.6, false, Some(0.016));
        assert_eq!(restart, vec![(0.0, 0.08, true)]);
        assert!(hits_t0(&restart), "t = 0.0 weapon-swing event must trigger on high-IAS restart");

        // Fresh high-IAS entry into an alternating non-looped attack clip (e.g. attack1 -> attack2).
        let fresh = clip_windows(None, 0.08, 0.6, false, Some(0.016));
        assert_eq!(fresh, vec![(0.0, 0.08, true)]);
        assert!(hits_t0(&fresh), "t = 0.0 event must trigger on fresh high-IAS non-looped clip");

        // Normal forward ticks and held frames must not re-trigger t = 0.0.
        assert!(!hits_t0(&clip_windows(Some(0.0), 0.0, 0.6, false, Some(0.016))));
        assert!(!hits_t0(&clip_windows(Some(0.0), 0.05, 0.6, false, Some(0.016))));
        assert!(!hits_t0(&clip_windows(Some(0.08), 0.16, 0.6, false, Some(0.016))));

        // Multi-swing rapid attack loop at 4x speed (60 Hz ticks, 0.6 s clip = 0.15 s per swing):
        // every swing starts past elapsed + ENTRY_SLACK_S and must fire t = 0.0 exactly once.
        let mut prev: Option<f32> = None;
        let mut t0_triggers = 0usize;
        let samples = [0.067, 0.133, 0.200, 0.267, 0.333, 0.400, 0.467, 0.533,
                       0.067, 0.133, 0.200, 0.267, 0.333, 0.400, 0.467, 0.533,
                       0.067, 0.133, 0.200, 0.267];
        for now in samples {
            let w = clip_windows(prev, now, 0.6, false, Some(1.0 / 60.0));
            if hits_t0(&w) {
                t0_triggers += 1;
            }
            prev = Some(now);
        }
        assert_eq!(t0_triggers, 3, "three consecutive high-IAS swings must trigger t = 0.0 exactly three times");

        // Looped run clip resuming mid-phase still trims to the elapsed window without firing t = 0.0.
        let resumed_run = clip_windows(None, 0.40, 0.5666667, true, Some(0.016));
        assert!(!hits_t0(&resumed_run), "mid-phase looped run resume must not burst t = 0.0");
    }

    /// Check the installed tables for Diablo's skill and movement sounds.
    /// - Diablo's releases from his AnimData rule (his HD clips have no marker): DiabWall / PrimeFirewall / DiabPrison
    ///   S3 0.48 s, DiabCold S2 0.24 s, DiabLight SC 0.36 s, DiabFire the cast's own 0.32 s; DiabRun (sequence) none.
    /// - The Sorceress release in every weapon class's cast clip (0.333 s), not only hth.
    /// - Diablo's S3 casts play monsounds `diablo` Skill3 `diablo_boneprison_cast`; S1 / S2 / SC: silent (empty / no case).
    /// - Diablo's walk clip: his own timeline ids (`diablo_walk_step_hd1`) and his monsounds footstep (category 1), no
    ///   Sorceress foley.
    #[test]
    fn diablo_and_weapon_class_cast_sounds() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-diablo.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let cast = |avatar, skill, release_delay_s| PendingCast { avatar, skill, origin: [0.0; 3], target: [0.0, 0.0, 30.0], release_delay_s };
        let d = AvatarId::Diablo;
        for (skill, name, want) in [(197, "DiabWall", 0.48), (188, "PrimeFirewall", 0.48), (199, "DiabPrison", 0.48), (194, "DiabCold", 0.24), (193, "DiabLight", 0.36)] {
            let r = a.release_of(&cast(d, skill, 0.0), name, Some("skill3")).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!((r - want).abs() < 1e-4, "{name}: {r}");
        }
        assert!((a.release_of(&cast(d, 195, 0.32), "DiabFire", Some("skill1")).unwrap() - 0.32).abs() < 1e-6);
        // The old rule (the Sorceress timelines) has no Diablo clip: every Diablo release was UNRESOLVED.
        assert!(cast::clip_release(a.timelines.as_ref().unwrap(), "skill1").is_err() && cast::clip_release(a.timelines.as_ref().unwrap(), "skill3").is_err());
        assert!(a.release_of(&cast(d, 198, 0.0), "DiabRun", None).is_err(), "DiabRun is a sequence: no AnimData release");
        let s = AvatarId::Sorceress;
        for clip in ["hth_cast", "1hs_cast", "1ht_cast", "stf_cast", "2hs_cast", "2ht_cast"] {
            let r = a.release_of(&cast(s, 36, 0.0), "Fire Bolt", Some(clip)).unwrap_or_else(|e| panic!("{clip}: {e}"));
            assert!((r - 0.333).abs() < 0.001, "{clip}: {r}");
        }
        for mode in ["S1", "S2", "S3", "SC"] {
            a.mode_skill_sound(None, DIABLO_MONSTATS, mode, "test Diablo", None);
        }
        a.clip_events(d, None, "data/hd/character/enemy/diablo.json", "", "walk", &[(0.0, 0.5, true)], false, [4000.0, 0.0, 4000.0]);
        a.clip_events(d, None, "data/hd/character/enemy/diablo.json", "", "skill3", &[(0.0, 2.0, true)], false, [4000.0, 0.0, 4000.0]);
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, _) in &h {
            eprintln!("start {t:.3}s {e} -> {s}");
        }
        let skill: Vec<_> = h.iter().filter(|(_, e, ..)| e.contains("monsounds")).collect();
        assert_eq!(skill.len(), 1, "{h:?}");
        assert!(skill[0].1.contains("mode S3") && skill[0].2.starts_with("diablo_boneprison_cast"), "{skill:?}");
        let ids = h.iter().filter(|(_, e, s, _)| e.starts_with("anim walk") && s.starts_with("diablo_walk_step")).count();
        assert_eq!(ids, 2, "{h:?}");
        let steps = h.iter().filter(|(_, e, ..)| e.starts_with("Diablo walk") && e.contains("footstep")).count();
        assert_eq!(steps, 2, "{h:?}");
        assert!(!h.iter().any(|(_, e, ..)| e.contains("foley")), "no Sorceress foley on Diablo: {h:?}");
        assert!(!h.iter().any(|(_, e, ..)| e.contains("skill3")), "Diablo's skill3 clip has no sound events: {h:?}");
    }

    /// Exercise DiabLight 193 and DiabPrison 199 through the
    /// real castapi plans and this route. 193: skills.txt stsound, `diablight` units (TravelSound
    /// `diablo_laser`); the table route at the release and the first ticker unit at the release share ONE voice,
    /// a later unit gets its own. 199: stsound `diablo_boneprison_rise`; its clip-effect units name no
    /// missiles.txt row (silent). Fails without a game.
    #[test]
    fn diablo_193_199_merged() {
        let _serial = serial();
        use d2r_render::map_particles::castapi as api;
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let wav = std::env::temp_dir().join("sound-diab193.wav").display().to_string();
        let mut a = Audio::open(Kind::Capture(wav)).unwrap_or_else(|e| panic!("open: {e}"));
        let (p193, p199) = {
            let r = &a.read;
            let f = |p: &str| r(p);
            (api::lookup_skill(193).expect("193 registered").plan(&f), api::lookup_skill(199).expect("199 registered").plan(&f))
        };
        let p193 = p193.unwrap_or_else(|e| panic!("193 plan: {e}"));
        let p199 = p199.unwrap_or_else(|e| panic!("199 plan: {e}"));
        eprintln!("plans: 193 missile {:?}, 199 missile {:?}", p193.missile, p199.missile);
        assert_eq!(p193.missile, "diablight");
        let s193 = a.skill_row(193).expect("skills.txt 193");
        assert_eq!(s193.start.as_deref(), Some("diablo_laser_cast"));
        assert_eq!(s193.missile.as_deref(), Some("diablight"));
        let m = a.missile_row("diablight").expect("missiles.txt diablight");
        assert_eq!((m.travel.as_deref(), m.hit.as_deref()), (Some("diablo_laser"), Some("fingermage_bolt_impact_1")));
        let s199 = a.skill_row(199).expect("skills.txt 199");
        assert_eq!(s199.start.as_deref(), Some("diablo_boneprison_rise"));
        assert!(p199.missile.is_empty() || a.missile_row(&p199.missile).is_none(), "199 units name no missiles.txt row: {:?}", p199.missile);

        let p = [3000.0f32, 0.0, 3000.0];
        let dt = 1.0f32 / 60.0;
        let _ = api::take_life_events();
        HISTORY.lock().unwrap().clear();
        a.tick(p, dt);
        let t0 = a.time;
        let rel = 0.36f64;
        a.casts_now.push(CastNote { skill: 193, target: [3000.0, 0.0, 3030.0], release: Some(rel), sounds: s193 });
        a.cast_units();
        let unit = |missile: &str| api::LifeEvent { skill: 193, missile: missile.into(), program: "test".into(), after_cast_s: 0.0, life_s: 0.6, world: [3000.0, 0.0, 3010.0], live_end: false };
        let mut pushed = 0;
        for _ in 0..90 {
            a.tick(p, dt);
            let el = a.time - t0;
            if (pushed == 0 && el >= rel) || (pushed == 1 && el >= rel + 0.2) {
                api::push_life(unit("diablight"));
                pushed += 1;
            }
            if pushed == 2 && el >= rel + 0.4 {
                api::push_life(api::LifeEvent { skill: 199, missile: p199.missile.clone(), ..unit("x") });
                pushed += 1;
            }
            a.cast_units();
        }
        let compound = a.compound;
        drop(a);
        let h = HISTORY.lock().unwrap().clone();
        for (t, e, s, _) in &h {
            eprintln!("start {:.3}s {e} -> {s}", t - t0);
        }
        let laser: Vec<f64> = h.iter().filter(|(_, _, s, _)| s.starts_with("diablo_laser") && !s.starts_with("diablo_laser_cast")).map(|(t, ..)| t - t0).collect();
        if compound {
            // compound: `diablo_laser_hd` has Compound -1: the second unit joins the first unit's live voice.
            assert_eq!(laser.len(), 1, "one voice at the release (table route taken over by the first unit); the second unit joins it (Compound -1): {laser:?}");
            assert!((laser[0] - rel).abs() < 0.05, "{laser:?}");
        } else {
            assert_eq!(laser.len(), 2, "one voice at the release (table route taken over by the first unit) and one for the second unit: {laser:?}");
            assert!((laser[0] - rel).abs() < 0.05 && (laser[1] - rel - 0.2).abs() < 0.05, "{laser:?}");
        }
        assert!(!h.iter().any(|(_, e, ..)| e.contains("skill 199")), "199 clip units: no sound: {h:?}");
    }

    /// host_area_tick sustains Rogue Encampment town music over 12 full seconds with
    /// zero underrun frames and non-zero mixed PCM in every 1-second window from second 1..12.
    #[test]
    fn host_area_tick_sustains_town_music_12s_nonzero_pcm() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        let wall = std::time::Instant::now();
        while a.music.voice().is_none() && wall.elapsed().as_secs() < 30 {
            a.host_area_tick(p, dt, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let song = a.music.voice().expect("town song voice started on host_area_tick");
        let mut sec_rms = Vec::new();
        for _sec in 0..12 {
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _frame in 0..60 {
                a.host_area_tick(p, dt, Some(1));
                let mut buf = vec![0.0f32; 800 * 2];
                mixer.lock().unwrap().render(&mut buf, 2);
                for &s in &buf {
                    sum_sq += f64::from(s) * f64::from(s);
                    n += 1;
                }
            }
            sec_rms.push((sum_sq / n as f64).sqrt());
        }
        let underruns = mixer.lock().unwrap().stats.underrun_frames;
        let still_playing = mixer.lock().unwrap().playing(song);
        eprintln!("town music 12s PCM: underruns={underruns} still_playing={still_playing} rms_per_sec={sec_rms:.5?}");
        assert_eq!(underruns, 0, "town music stream must have 0 underruns across 12 s");
        assert!(still_playing, "town music voice must remain alive after 12 s");
        for (i, &rms) in sec_rms.iter().enumerate().skip(1) {
            assert!(rms > 1e-4, "second {i} went silent (rms={rms})");
        }
        a.host_area_tick(p, dt, None);
    }

    /// host_area_tick starts map emitters AND updates
    /// their 3D matrices via place_update() as the hero walks away, producing strictly monotonic PCM attenuation.
    #[test]
    fn host_area_tick_map_emitter_attenuates_monotonically_with_distance() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        // Mute music & ambience beds/events so we measure ONLY the 3D river emitter's mixed PCM level.
        {
            let mut m = mixer.lock().unwrap();
            m.set_channel_multiplier("music", 0.0);
            m.set_channel_multiplier("sfx/ambient/scene-2d_hd", 0.0);
            m.set_channel_multiplier("sfx/ambient/event-2d_hd", 0.0);
            m.set_channel_multiplier("sfx/ambient/event-3d_hd", 0.0);
        }
        let src = [1000.0f32, 0.0, 1000.0];
        publish_emitters(vec![MapEmitter {
            key: "1:0:0".into(),
            audio_id: "emitter_object_river_hd".into(),
            delay: [0.0, 0.0],
            force_no_random: false,
            position: src,
        }]);
        let dt = 1.0f32 / 60.0;
        let wall = std::time::Instant::now();
        while a.emitters.get("1:0:0").and_then(|s| s.voice).is_none() && wall.elapsed().as_secs() < 30 {
            a.host_area_tick([src[0] + 2.0, 0.0, src[2]], dt, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let voice = a.emitters.get("1:0:0").and_then(|s| s.voice).expect("river emitter voice started");
        // Wait for async load decode to fill the Pending voice before measuring PCM!
        while mixer.lock().unwrap().pending(voice) && wall.elapsed().as_secs() < 30 {
            a.host_area_tick([src[0] + 2.0, 0.0, src[2]], dt, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!mixer.lock().unwrap().pending(voice), "river emitter voice finished async decode");
        // Settle fade-in (1.5 s)
        for _ in 0..90 {
            a.host_area_tick([src[0] + 2.0, 0.0, src[2]], dt, Some(1));
            let mut buf = vec![0.0f32; 800 * 2];
            mixer.lock().unwrap().render(&mut buf, 2);
        }
        let mut levels = Vec::new();
        // emitter_object_river_hd uses Falloff 3 (mindistance = 750 px ~= 75 HD; 3.5x reject ~= 260 HD).
        for d in [75.0f32, 100.0, 125.0, 150.0] {
            let at = [src[0] + d, 0.0, src[2]];
            // One tick to update matrix via place_update() + ramp block, then measure steady-state RMS.
            a.host_area_tick(at, dt, Some(1));
            let mut warm = vec![0.0f32; 800 * 2];
            mixer.lock().unwrap().render(&mut warm, 2);
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _ in 0..10 {
                a.host_area_tick(at, dt, Some(1));
                let mut buf = vec![0.0f32; 800 * 2];
                mixer.lock().unwrap().render(&mut buf, 2);
                for &s in &buf {
                    sum_sq += f64::from(s) * f64::from(s);
                    n += 1;
                }
            }
            let mat = mixer.lock().unwrap().matrix_of(voice);
            let rms = (sum_sq / n as f64).sqrt();
            eprintln!("emitter distance d={d} HD -> rms={rms:.5} matrix={mat:?}");
            levels.push((d, rms));
        }
        assert!(levels[0].1 > 1e-4, "near emitter audible: {:?}", levels[0]);
        for w in levels.windows(2) {
            assert!(w[0].1 > w[1].1, "3D attenuation must decrease monotonically with distance: {levels:?}");
        }
        a.host_area_tick(src, dt, None);
        publish_emitters(vec![]);
    }

    #[test]
    fn host_terror_ambience_changes_in_place_and_clears_on_exit() {
        use d2r_audio::music as director;

        let _serial = serial();
        struct Restore(bool, bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                director::set_terror_zone(self.0);
                director::set_music_enabled(self.1);
            }
        }
        let _restore = Restore(director::terror_zone(), director::music_enabled());
        director::set_terror_zone(false);
        director::set_music_enabled(false);
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer)).unwrap();
        let at = [1000.0, 0.0, 1000.0];
        let dt = 1.0 / 60.0;
        for phase in [Phase::Day, Phase::Night] {
            a.phase = phase;
            let base = t::area_ambience(&a.levels, &a.envs, 2, phase).unwrap();
            let overlay = t::area_ambience_override(
                &a.levels, &a.envs, 2, Some("ESOUNDENVIRON_INHERIT_DESECRATED"), phase,
            ).unwrap();
            assert_eq!(overlay.env, director::TERROR_ENV);
            assert_eq!(overlay.ambience.as_deref(), Some("scene_mesa"));
            assert_eq!(overlay.event.as_deref(), Some("event_catacombs_hd_5"));
            assert_eq!(overlay.event_delay, 300);
            for active in [false, true, true, false] {
                director::set_terror_zone(active);
                a.host_area_tick(at, dt, Some(2));
                let actual = &a.area.as_ref().unwrap().plan;
                let expected = if active { &overlay } else { &base };
                assert_eq!(actual.env, expected.env);
                assert_eq!(actual.ambience, expected.ambience);
                assert_eq!(actual.event, expected.event);
                assert_eq!(actual.event_delay, expected.event_delay);
            }
        }
        director::set_terror_zone(true);
        a.host_area_tick(at, dt, Some(2));
        director::set_terror_zone(false);
        a.host_area_tick(at, dt, None);
        assert!(a.area.is_none());
        a.host_area_tick(at, dt, Some(2));
        assert_ne!(a.area.as_ref().unwrap().plan.env, director::TERROR_ENV);
    }

    /// Entering an HD `AudioEnvironmentOverrideComponent` box switches SoundEnv from
    /// ESOUNDENVIRON_TOWN_1 (outdoor) to ESOUNDENVIRON_ACT1_COTTAGE (Indoors = 1, 250-tick wild event) and back.
    #[test]
    fn host_area_tick_indoor_override_switches_sound_env() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        *ENV_OVERRIDES.lock().unwrap() = vec![EnvOverrideBox::aabb(
            "ESOUNDENVIRON_ACT1_COTTAGE",
            [100.0, -5.0, 100.0],
            [130.0, 15.0, 130.0],
        )];
        let dt = 1.0f32 / 60.0;
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_TOWN_1"));
        a.host_area_tick([115.0, 0.0, 115.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_ACT1_COTTAGE"));
        assert_eq!(a.area.as_ref().map(|x| x.plan.event_delay), Some(250));
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_TOWN_1"));
        ENV_OVERRIDES.lock().unwrap().clear();
    }

    /// Connected skill missile sounds on host_area_tick: Immolation Arrow (27: amazon_firearrow_1,
    /// explosion_medium_1, object_fire_loop_magic) and Lightning Fury (35: amazon_lightning_1, sorceress_lightning_1)
    /// start and render non-zero mixed PCM on the host mixer.
    #[test]
    fn host_area_tick_plays_immolation_arrow_and_lightning_fury_pcm() {
        use d2r_render::map_particles::castapi as api;
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        {
            let mut m = mixer.lock().unwrap();
            m.set_channel_multiplier("music", 0.0);
            m.set_channel_multiplier("sfx/ambient/scene-2d_hd", 0.0);
            m.set_channel_multiplier("sfx/ambient/event-2d_hd", 0.0);
        }
        let _ = (api::take_life_events(), api::take_hit_events(), api::take_missile_events());
        HISTORY.lock().unwrap().clear();
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;
        api::push_life(api::LifeEvent { skill: 27, missile: "immolationarrow".into(), program: "ia".into(), after_cast_s: 0.0, life_s: 1.6, world: [1004.0, 0.0, 1000.0], live_end: false });
        api::push_hit(api::HitEvent { skill: "Immolation Arrow".into(), missile: "immolationarrow".into(), hit_sound: Some("explosion_medium_1".into()), after_cast_s: 0.1, world: [1006.0, 0.0, 1000.0], wall: false });
        api::push_life(api::LifeEvent { skill: 27, missile: "immolationfire".into(), program: "if".into(), after_cast_s: 0.1, life_s: 2.0, world: [1006.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 35, missile: "lightningfury".into(), program: "lf".into(), after_cast_s: 0.0, life_s: 1.0, world: [1004.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 35, missile: "furylightning".into(), program: "fl".into(), after_cast_s: 0.1, life_s: 1.6, world: [1006.0, 0.0, 1000.0], live_end: false });
        let mut peak = 0.0f32;
        let wall = std::time::Instant::now();
        // Advance 10 ticks at real-time pace so all 5 cues queue, then pump/render until cold CASC FLAC decode completes.
        for _ in 0..10 {
            a.host_area_tick(p, dt, Some(1));
        }
        while wall.elapsed().as_secs() < 30 {
            a.host_area_tick(p, 0.0, Some(1));
            let mut buf = vec![0.0f32; 800 * 2];
            mixer.lock().unwrap().render(&mut buf, 2);
            for s in buf {
                peak = peak.max(s.abs());
            }
            let have_all = {
                let h = HISTORY.lock().unwrap();
                h.iter().any(|(_, _, s, _)| s.starts_with("amazon_firearrow"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("explosionmed"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("object_fire_loop_magic"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("amazon_lightning"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("sorceress_lightning"))
            };
            if have_all && peak > 1e-3 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let started: Vec<String> = HISTORY.lock().unwrap().iter().map(|(_, _, s, _)| s.clone()).collect();
        eprintln!("Immolation Arrow 27 + Lightning Fury 35 host_area_tick started={started:?} peak_pcm={peak:.5}");
        assert!(started.iter().any(|s| s.starts_with("amazon_firearrow")), "Immolation Arrow TravelSound missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("explosionmed")), "Immolation Arrow HitSound missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("object_fire_loop_magic")), "Immolation Fire loop missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("amazon_lightning")), "Lightning Fury TravelSound missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("sorceress_lightning")), "Fury Lightning TravelSound missing: {started:?}");
        assert!(peak > 1e-3, "skill missile audio must produce non-zero mixed PCM (peak={peak})");
    }

    /// real `d2r-client realm` -> Game 1 (MIXER_2) -> Bestiary open/close
    /// -> Leave Game 1 (drop MIXER_2!) -> Game 2 (MIXER_3, Act II Lut Gholein) must rebind `AUDIO` onto the live
    /// MIXER_3 and output non-zero audible stereo PCM for BOTH town music (`town2_hd.flac`) and desert ambience
    /// (`desertday_hd.flac`) with zero underruns.
    #[test]
    fn host_area_tick_rebinds_across_realm_game_mixers_and_bestiary_pause() {
        let _serial = serial();
        let _ = d2r_assets::gamefiles::init_from_env();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mk_mixer = || -> Shared {
            let mut m = Mixer::new(48_000, [4, 40]);
            m.steal = true;
            Arc::new(Mutex::new(m))
        };
        let pull_rms = |mixer: &Shared, secs: f32, level: i64| -> (f32, u64, usize) {
            let steps = (secs * 60.0) as usize;
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _ in 0..steps {
                host_area_tick([0.0, 0.0, 0.0], 1.0 / 60.0, Some(level));
                std::thread::sleep(std::time::Duration::from_millis(2));
                if let Ok(mut m) = mixer.lock() {
                    if let Ok(buf) = m.pull(800) {
                        for &s in &buf {
                            sum_sq += f64::from(s) * f64::from(s);
                            n += 1;
                        }
                    }
                }
            }
            let (underruns, active) = mixer.lock().map(|m| (m.stats.underrun_frames, m.active())).unwrap_or((0, 0));
            let rms = if n > 0 { (sum_sq / n as f64).sqrt() as f32 } else { 0.0 };
            (rms, underruns, active)
        };
        // Reset thread-local AUDIO before starting clean realm sequence.
        AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);
        // 1. Character Select (MIXER_1) -> Game 1 (MIXER_2, Act I Rogue Encampment).
        let mixer1 = mk_mixer();
        host(Some(mixer1.clone()));
        let mixer2 = mk_mixer();
        host(Some(mixer2.clone()));
        let (rms_g1, u_g1, act_g1) = pull_rms(&mixer2, 1.5, 1);
        assert!(rms_g1 > 1e-4 && act_g1 >= 2 && u_g1 == 0, "Game 1 Act I must be audible on MIXER_2: rms={rms_g1} active={act_g1} underruns={u_g1}");
        // 2. Open and close Bestiary while in Game 1: town ambience + music must survive.
        overlay_audio(true, true, 1);
        overlay_audio(true, false, 2);
        let (rms_post_bestiary, u_pb, act_pb) = pull_rms(&mixer2, 0.8, 1);
        assert!(rms_post_bestiary > 1e-4 && act_pb >= 2 && u_pb == 0, "Post-Bestiary Act I must stay audible: rms={rms_post_bestiary} active={act_pb} underruns={u_pb}");
        // 3. Leave Game 1 -> return to Character Select (MIXER_1) -> drop MIXER_2 -> Join Game 2 (MIXER_3, Act II Lut Gholein).
        host_area_tick([0.0, 0.0, 0.0], 1.0 / 60.0, None);
        host(Some(mixer1.clone()));
        drop(mixer2);
        let mixer3 = mk_mixer();
        host(Some(mixer3.clone()));
        let (rms_g2, u_g2, act_g2) = pull_rms(&mixer3, 1.8, 40);
        eprintln!("realm->Game1->Bestiary->Leave->Game2 PCM proof OK: Game1 rms={rms_g1:.4} (active={act_g1}), postBestiary rms={rms_post_bestiary:.4} (active={act_pb}), Game2 Act2 rms={rms_g2:.4} (active={act_g2}), underruns={u_g2}");
        assert!(rms_g2 > 1e-4 && act_g2 >= 2 && u_g2 == 0, "Game 2 Act II Lut Gholein must be audible on MIXER_3 after MIXER_2 dropped: rms={rms_g2} active={act_g2} underruns={u_g2}");
        // Clean up HOST/AUDIO for any subsequent test in the same binary.
        AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);
        if let Ok(mut h) = HOST.lock() {
            *h = (false, None);
        }
    }

    /// ord19 (Checklist #38): Acts I–V indoor/outdoor `soundenviron.txt` switching, Day/Night cross-fades,
    /// nested box smallest-volume priority, rotated OBB containment, zero-delay event guard, and wind bed recovery.
    #[test]
    fn indoor_outdoor_soundenviron_all_acts_pcm() {
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        {
            let mut m = mixer.lock().unwrap();
            m.set_channel_multiplier("music", 0.0);
        }
        let dt = 1.0f32 / 60.0;

        // Place indoor override boxes across Acts I–V + nested Act III box (TOWN_3_INDOOR_SMALL inside TOWN_3_INDOOR)
        // + 45-degree rotated Act I cottage OBB.
        let cos45 = std::f32::consts::FRAC_1_SQRT_2;
        let sin45 = std::f32::consts::FRAC_1_SQRT_2;
        let rot_box = EnvOverrideBox {
            env_handle: "ESOUNDENVIRON_ACT1_COTTAGE".into(),
            world_min: [170.0, -5.0, 170.0],
            world_max: [230.0, 15.0, 230.0],
            local_min: [-10.0, -5.0, -5.0],
            local_max: [10.0, 15.0, 5.0],
            inv_linear: Some([[cos45, 0.0, -sin45], [0.0, 1.0, 0.0], [sin45, 0.0, cos45]]),
            origin: [200.0, 0.0, 200.0],
            volume: 20.0 * 20.0 * 10.0,
        };
        *ENV_OVERRIDES.lock().unwrap() = vec![
            EnvOverrideBox::aabb("ESOUNDENVIRON_ACT1_COTTAGE", [100.0, -5.0, 100.0], [130.0, 15.0, 130.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_ACT1_TOWER_ENTRANCE", [300.0, -5.0, 300.0], [360.0, 15.0, 360.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_ACT1_INDOOR_TOWER", [315.0, -5.0, 315.0], [345.0, 15.0, 345.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_TOWN_2_BAR", [400.0, -5.0, 400.0], [440.0, 15.0, 440.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_TOWN_2_PALACE", [460.0, -5.0, 460.0], [500.0, 15.0, 500.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_TOWN_3_INDOOR", [500.0, -5.0, 500.0], [600.0, 15.0, 600.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_TOWN_3_INDOOR_SMALL", [530.0, -5.0, 530.0], [560.0, 15.0, 560.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_TOWN_4_INDOOR_FORT", [700.0, -5.0, 700.0], [740.0, 15.0, 740.0]),
            EnvOverrideBox::aabb("ESOUNDENVIRON_XTOWN_INDOOR", [800.0, -5.0, 800.0], [840.0, 15.0, 840.0]),
            rot_box,
        ];

        // 1. Act I Town <-> Cottage (Indoors=1, same bed preserved seamlessly) + rotated OBB accuracy.
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.indoors, x.plan.event_delay)), Some(("ESOUNDENVIRON_TOWN_1", false, 500)));
        let bed_town1 = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|(_, id)| *id)).expect("town1 bed");
        a.host_area_tick([115.0, 0.0, 115.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.indoors, x.plan.event_delay)), Some(("ESOUNDENVIRON_ACT1_COTTAGE", true, 250)));
        assert_eq!(a.area.as_ref().and_then(|x| x.bed.as_ref().map(|(_, id)| *id)), Some(bed_town1), "shared wilderness bed must not hiccup on cottage entry");
        // Rotated OBB: center [200,0,200] is inside; corner [212,0,188] is inside AABB but OUTSIDE 45° OBB!
        assert_eq!(env_override_at([200.0, 0.0, 200.0]).as_deref(), Some("ESOUNDENVIRON_ACT1_COTTAGE"));
        assert_eq!(env_override_at([212.0, 0.0, 188.0]), None, "point outside rotated OBB must not trigger indoor override");

        // 2. Act I Wilderness -> Tower Entrance -> nested Indoor Tower (scene_crypt cross-fade!) -> back outdoors (wind resumes!).
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(2));
        assert_eq!(a.area.as_ref().map(|x| x.plan.ambience.as_deref()), Some(Some("scene_wilderness_day")));
        a.host_area_tick([305.0, 0.0, 305.0], dt, Some(2));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.indoors)), Some(("ESOUNDENVIRON_ACT1_TOWER_ENTRANCE", true)));
        a.host_area_tick([330.0, 0.0, 330.0], dt, Some(2));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.indoors, x.plan.ambience.as_deref(), x.plan.event.as_deref())),
            Some(("ESOUNDENVIRON_ACT1_INDOOR_TOWER", true, Some("scene_crypt"), None)));
        let crypt_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|(_, id)| *id)).expect("crypt bed");
        // Walk back outdoors -> wind bed cross-fades back in (new voice id, never dropped!).
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(2));
        assert_eq!(a.area.as_ref().map(|x| x.plan.ambience.as_deref()), Some(Some("scene_wilderness_day")));
        let outdoor_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|(_, id)| *id)).expect("outdoor wind resumed");
        assert_ne!(outdoor_bed, crypt_bed);

        // 3. Bed auto-recovery: if the bed voice is unexpectedly stopped, next tick recovers it so wind never drops permanently!
        mixer.lock().unwrap().stop(outdoor_bed);
        for _ in 0..40 {
            let mut tmp = vec![0.0f32; 960 * 2];
            mixer.lock().unwrap().render(&mut tmp, 2);
        }
        assert!(!mixer.lock().unwrap().playing(outdoor_bed), "old bed voice faded out");
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(2));
        let recovered_bed = a.area.as_ref().and_then(|x| x.bed.as_ref().map(|(_, id)| *id)).expect("recovered wind bed");
        assert_ne!(recovered_bed, outdoor_bed);
        assert!(mixer.lock().unwrap().playing(recovered_bed), "recovered bed must be playing");

        // 4. Day <-> Night cross-fade & event swap.
        a.phase = Phase::Night;
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(1));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.ambience.as_deref(), x.plan.event.as_deref())),
            Some((Some("scene_wilderness_night"), Some("event_town_1_night_hd"))));
        a.phase = Phase::Day;

        // 5. Act II Bar/Palace, Act III nested Indoor/Indoor Small, Act IV Fort, Act V Harrogath Indoor & Ice Cave dungeon.
        a.host_area_tick([420.0, 0.0, 420.0], dt, Some(40));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.event_delay)), Some(("ESOUNDENVIRON_TOWN_2_BAR", 100)));
        a.host_area_tick([480.0, 0.0, 480.0], dt, Some(40));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.event_delay)), Some(("ESOUNDENVIRON_TOWN_2_PALACE", 100)));
        a.host_area_tick([510.0, 0.0, 510.0], dt, Some(75));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_TOWN_3_INDOOR"));
        a.host_area_tick([545.0, 0.0, 545.0], dt, Some(75));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_TOWN_3_INDOOR_SMALL"), "nested smaller box must win");
        a.host_area_tick([720.0, 0.0, 720.0], dt, Some(103));
        assert_eq!(a.area.as_ref().map(|x| x.plan.env_handle.as_str()), Some("ESOUNDENVIRON_TOWN_4_INDOOR_FORT"));
        a.host_area_tick([820.0, 0.0, 820.0], dt, Some(109));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.event.as_deref())), Some(("ESOUNDENVIRON_XTOWN_INDOOR", None)));
        // Dungeon entrance transition: Act V Harrogath (109) -> Crystalline Passage (113, ESOUNDENVIRON_ICECAVE1, Indoors=1, scene_cave).
        a.host_area_tick([50.0, 0.0, 50.0], dt, Some(113));
        assert_eq!(a.area.as_ref().map(|x| (x.plan.env_handle.as_str(), x.plan.indoors, x.plan.ambience.as_deref())),
            Some(("ESOUNDENVIRON_ICECAVE1", true, Some("scene_cave"))));

        // 6. Zero-delay guard on AmbientSchedule (never flat-loops!).
        let mut sched = AmbientSchedule::default();
        assert!(!sched.due(100, Some("event_wild_day_1"), 0, &mut a.sel.lcg), "zero delay must never flat-loop");

        // 7. Render mixed 48 kHz stereo PCM to prove the cross-faded indoor dungeon bed loads off-thread and is audible.
        let mut peak = 0.0f32;
        let wall = std::time::Instant::now();
        while wall.elapsed().as_secs() < 15 {
            a.host_area_tick([50.0, 0.0, 50.0], dt, Some(113));
            let mut buf = vec![0.0f32; 800 * 2];
            mixer.lock().unwrap().render(&mut buf, 2);
            for s in buf {
                peak = peak.max(s.abs());
            }
            if peak > 1e-4 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(peak > 1e-4, "cross-faded indoor ambience bed must produce non-zero 48 kHz stereo PCM (peak={peak})");
        a.host_area_tick([50.0, 0.0, 50.0], dt, None);
        ENV_OVERRIDES.lock().unwrap().clear();
    }

    /// verify Lightning Strike (34), Fire Blast (251), Shock Web (256), Blade Fury (266), Lightning Sentry (313),
    /// Death Sentry CE (312), Meteor (56), and Hurricane (250) all flow through `host_cast_missiles` on the host
    /// 48 kHz stereo mixer, and that looping missile voices (`assassin_staticfield`, `druid_hurricane`,
    /// `object_fire_loop_magic`) stop cleanly when their `life_s` expires (zero leaked voices!).
    #[test]
    fn host_area_tick_plays_six_class_missiles_and_traps_pcm() {
        use d2r_render::map_particles::castapi as api;
        let _serial = serial();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mixer: Shared = Arc::new(Mutex::new(d2r_audio::mix::Mixer::new(48_000, [4, 40])));
        let mut a = Audio::open(Kind::Host(mixer.clone())).unwrap();
        a.pause_gameplay(true);
        {
            let mut m = mixer.lock().unwrap();
            m.set_channel_multiplier("music", 0.0);
            m.set_channel_multiplier("sfx/ambient/scene-2d_hd", 0.0);
            m.set_channel_multiplier("sfx/ambient/event-2d_hd", 0.0);
        }
        let _ = (api::take_life_events(), api::take_hit_events(), api::take_missile_events());
        HISTORY.lock().unwrap().clear();
        let p = [1000.0f32, 0.0, 1000.0];
        let dt = 1.0f32 / 60.0;

        // Amazon Lightning Strike (34), Assassin Fire Blast (251), Shock Web (256, Loop=1), Blade Fury (266),
        // Lightning Sentry (313), Death Sentry CE (312), Sorceress Meteor (56), Druid Hurricane (250, Loop=1).
        api::push_life(api::LifeEvent { skill: 34, missile: "lightningstrike".into(), program: "ls".into(), after_cast_s: 0.0, life_s: 0.4, world: [1004.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 251, missile: "bomb explosion".into(), program: "fb".into(), after_cast_s: 0.0, life_s: 0.4, world: [1005.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 256, missile: "shock field on ground".into(), program: "sw".into(), after_cast_s: 0.0, life_s: 0.5, world: [1006.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 266, missile: "bladefragment2".into(), program: "bf".into(), after_cast_s: 0.0, life_s: 0.4, world: [1004.0, 0.0, 1002.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 313, missile: "sentrylightningbolt".into(), program: "sentl".into(), after_cast_s: 0.0, life_s: 0.4, world: [1008.0, 0.0, 1000.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 312, missile: "explodingarrowexp".into(), program: "dsce".into(), after_cast_s: 0.0, life_s: 0.4, world: [1007.0, 0.0, 1000.0], live_end: false });
        api::push_hit(api::HitEvent { skill: "mon death sentry".into(), missile: "corpseexplosion".into(), hit_sound: Some("necromancer_corpseexp_1".into()), after_cast_s: 0.0, world: [1007.0, 0.0, 1000.0], wall: false });
        api::push_life(api::LifeEvent { skill: 56, missile: "meteorexplode".into(), program: "me".into(), after_cast_s: 0.0, life_s: 0.5, world: [1005.0, 0.0, 1003.0], live_end: false });
        api::push_life(api::LifeEvent { skill: 250, missile: "hurricaneswoosh".into(), program: "hur".into(), after_cast_s: 0.0, life_s: 0.5, world: [1002.0, 0.0, 1000.0], live_end: false });

        let mut peak = 0.0f32;
        let wall = std::time::Instant::now();
        for _ in 0..5 {
            a.host_area_tick(p, dt, Some(1));
        }
        while wall.elapsed().as_secs() < 30 {
            a.host_area_tick(p, 0.0, Some(1));
            let mut buf = vec![0.0f32; 800 * 2];
            mixer.lock().unwrap().render(&mut buf, 2);
            for s in buf {
                peak = peak.max(s.abs());
            }
            let have_all = {
                let h = HISTORY.lock().unwrap();
                h.iter().any(|(_, _, s, _)| s.starts_with("sorceress_lightning"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("sorceress_firebolt_impact"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("assassin_staticfield"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("assassin_bladefury_throw"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("explosionmed"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("necromancer_corpseexp"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("sorceress_meteorimpact"))
                    && h.iter().any(|(_, _, s, _)| s.starts_with("druid_hurricane"))
            };
            if have_all && peak > 1e-3 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let started: Vec<String> = HISTORY.lock().unwrap().iter().map(|(_, _, s, _)| s.clone()).collect();
        eprintln!("ord20 host_area_tick started={started:?} peak_pcm={peak:.5}");
        assert!(started.iter().any(|s| s.starts_with("sorceress_lightning")), "Lightning Strike/Sentry missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("sorceress_firebolt_impact")), "Fire Blast explosion missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("assassin_staticfield")), "Shock Web ground missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("assassin_bladefury_throw")), "Blade Fury missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("explosionmed")), "Death Sentry CE blast missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("necromancer_corpseexp")), "Death Sentry CE prgsound missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("sorceress_meteorimpact")), "Meteor ProgSound missing: {started:?}");
        assert!(started.iter().any(|s| s.starts_with("druid_hurricane")), "Hurricane loop missing: {started:?}");
        assert!(peak > 1e-3, "ord20 host mixer PCM must be audible (peak={peak})");

        // Advance past all life_s timers (1.5 s total) and verify ZERO looping skill voices leaked!
        for _ in 0..90 {
            a.host_area_tick(p, dt, Some(1));
        }
        assert!(a.travels.is_empty(), "all looping missile travels must stop after life_s: {:?}", a.travels.iter().map(|t| &t.missile).collect::<Vec<_>>());
        a.host_area_tick(p, dt, None);

        // ord26 (Bug #4): leaving the world (`in_world == false`) while a Loop=1 lightning travel voice
        // (`chargedstrikebolt` -> `sorceress_chargedbolt_1`) is still active MUST stop the voice cleanly.
        api::push_life(api::LifeEvent { skill: 24, missile: "chargedstrikebolt".into(), program: "cb".into(), after_cast_s: 0.0, life_s: 3.5, world: [1002.0, 0.0, 1000.0], live_end: false });
        let wall2 = std::time::Instant::now();
        let mut cb_voice = None;
        while wall2.elapsed().as_secs() < 15 {
            a.host_area_tick(p, dt, Some(1));
            if let Some(v) = a.travels.iter().find(|t| t.missile == "chargedstrikebolt").and_then(|t| t.voice) {
                cb_voice = Some(v);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let cb_voice = cb_voice.expect("chargedstrikebolt TravelSound voice must start");
        assert!(mixer.lock().unwrap().playing(cb_voice), "chargedstrikebolt voice must be active before leave");
        a.host_area_tick(p, dt, None);
        assert!(a.travels.is_empty());
        for _ in 0..45 {
            let mut buf = vec![0.0f32; 1920 * 2];
            mixer.lock().unwrap().render(&mut buf, 2);
        }
        assert!(!mixer.lock().unwrap().playing(cb_voice), "ord26: leaving world must stop active Loop=1 chargedstrikebolt voice");
    }

    /// Verifies all 5 Cinematic View acts play original CASC ambient
    /// audio on the hosted client mixer, cleanly suspend gameplay level ambience while active, coexist with monster
    /// audition previews, and cleanly stop/resume across exit, act switch, and reopen with zero leaked voices.
    #[test]
    fn bestiary_cinematic_5act_ambience_switch_exit_reopen_and_coexistence() {
        let _serial = serial();
        let _ = d2r_assets::gamefiles::init_from_env();
        d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("no installed game: {}", e.0));
        let mut m = Mixer::new(48_000, [4, 40]);
        m.steal = true;
        let mixer = Arc::new(Mutex::new(m));
        AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);
        host(Some(mixer.clone()));
        // 1. Start connected Act I gameplay ambience + music.
        for _ in 0..30 {
            host_area_tick([0.0, 0.0, 0.0], 1.0 / 60.0, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
            let _ = mixer.lock().unwrap().pull(800);
        }
        // 2. Open Bestiary Cinematic View and step across all 5 acts (Acts I–V) + monster audition coexistence.
        d2r_audio::music::set_paused(true);
        overlay_audio(true, true, 1);
        for act in 1u8..=5 {
            cinematic_scene(Some(act));
            if act == 2 {
                bestiary_audition("fallen_attack_1");
            }
            let mut sum_sq = 0.0f64;
            let mut samples = 0usize;
            for _ in 0..240 {
                tick([0.0, 0.0, 0.0], 1.0 / 60.0);
                host_area_tick([0.0, 0.0, 0.0], 1.0 / 60.0, Some(1));
                std::thread::sleep(std::time::Duration::from_millis(10));
                if let Ok(buf) = mixer.lock().unwrap().pull(800) {
                    for &s in &buf {
                        sum_sq += f64::from(s) * f64::from(s);
                        samples += 1;
                    }
                }
                if samples >= 4800 && (sum_sq / samples as f64).sqrt() > 1e-4 {
                    break;
                }
            }
            let rms = (sum_sq / samples.max(1) as f64).sqrt();
            assert!(rms > 1e-4, "Cinematic Act {act} must produce audible CASC ambience: rms={rms}");
            AUDIO.with(|s| {
                if let State::On(a) = &*s.borrow() {
                    assert_eq!(a.cinematic.act, Some(act), "active cinematic act must match");
                    assert!(a.area.is_none(), "gameplay level ambience must stay suspended during Cinematic Act {act}");
                }
            });
        }
        // 3. Close Bestiary -> cinematic voices stop cleanly, gameplay ambience resumes cleanly.
        d2r_audio::music::set_paused(false);
        overlay_audio(false, false, 2);
        AUDIO.with(|s| {
            if let State::On(a) = &*s.borrow() {
                assert_eq!(a.cinematic.act, None, "cinematic ambience must stop on Bestiary exit");
                assert!(a.cinematic.is_stopped(), "zero leaked cinematic state on exit");
            }
        });
        for _ in 0..30 {
            host_area_tick([0.0, 0.0, 0.0], 1.0 / 60.0, Some(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
            let _ = mixer.lock().unwrap().pull(800);
        }
        AUDIO.with(|s| {
            if let State::On(a) = &*s.borrow() {
                assert!(a.area.is_some(), "gameplay level ambience must resume after Bestiary exit");
            }
        });
        // 4. Reopen Bestiary on Act V -> resumes cleanly and stops cleanly again.
        d2r_audio::music::set_paused(true);
        overlay_audio(true, true, 3);
        cinematic_scene(Some(5));
        for _ in 0..20 {
            tick([0.0, 0.0, 0.0], 1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(2));
            let _ = mixer.lock().unwrap().pull(800);
        }
        AUDIO.with(|s| {
            if let State::On(a) = &*s.borrow() {
                assert_eq!(a.cinematic.act, Some(5), "cinematic Act V must resume on reopen");
            }
        });
        d2r_audio::music::set_paused(false);
        overlay_audio(false, false, 4);
        AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);
        if let Ok(mut h) = HOST.lock() {
            *h = (false, None);
        }
    }

    #[test]
    fn bestiary_audio_rapid_switch_and_close_discard_stale_cues() {
        let _serial = serial();
        AUDIO.with(|s| *s.borrow_mut() = State::Unstarted);

        overlay_audio(true, true, 10);
        bestiary_audition("fallen_attack_1");
        bestiary_skill_frame(Some(10));
        bestiary_skill_sound(10, BestiarySkillSound::OneShot { name: "skill_fireball".into(), world: [0., 0., 0.] });
        bestiary_skill_sound(10, BestiarySkillSound::StartTravel { token: 1, name: "skill_fireball_travel".into(), world: [0., 0., 0.] });
        // Stale serial must be ignored.
        bestiary_skill_sound(9, BestiarySkillSound::OneShot { name: "stale".into(), world: [0., 0., 0.] });
        let rev_after_10 = {
            let ui = BESTIARY_AUDIO.lock().unwrap();
            assert!(ui.open);
            assert_eq!(ui.serial, 10);
            assert_eq!(ui.audition.as_deref(), Some("fallen_attack_1"));
            assert_eq!(ui.skill_selection, Some(10));
            assert_eq!(ui.skills.len(), 2);
            ui.skill_revision
        };

        // Rapid monster switch discards queued audition, skill cues, and selection.
        overlay_audio(true, true, 11);
        let rev_after_11 = {
            let ui = BESTIARY_AUDIO.lock().unwrap();
            assert!(ui.open);
            assert_eq!(ui.serial, 11);
            assert!(ui.audition.is_none());
            assert!(ui.skill_selection.is_none());
            assert!(ui.skills.is_empty());
            assert!(!ui.nova_puffs);
            assert_ne!(ui.skill_revision, rev_after_10);
            ui.skill_revision
        };
        assert!(PREVIEW_UNIT.lock().unwrap().is_none());

        // Switching animation mode within the same page serial via bestiary_skill_frame clears stale cues.
        bestiary_skill_frame(Some(11));
        bestiary_skill_sound(11, BestiarySkillSound::OneShot { name: "attack".into(), world: [0., 0., 0.] });
        bestiary_skill_frame(Some(12));
        {
            let ui = BESTIARY_AUDIO.lock().unwrap();
            assert_eq!(ui.skill_selection, Some(12));
            assert!(ui.skills.is_empty());
            assert_ne!(ui.skill_revision, rev_after_11);
        }

        // Closing Bestiary clears all pending audio requests and ignores post-close auditions/cues.
        overlay_audio(false, false, 12);
        bestiary_audition("post_close_leak");
        bestiary_skill_sound(12, BestiarySkillSound::OneShot { name: "post_close_skill".into(), world: [0., 0., 0.] });
        {
            let ui = BESTIARY_AUDIO.lock().unwrap();
            assert!(!ui.open);
            assert!(ui.audition.is_none());
            assert!(ui.skill_selection.is_none());
            assert!(ui.skills.is_empty());
        }
    }

    #[test]
    fn far_emitters_match_rejected_set() {
        let f = t::Falloffs {
            minimum: vec![100.0, 200.0, 400.0, 750.0],
            rolloff: 1.0,
            listener: [0.0, 280.0, 0.0],
            max_audible_distance: 2500.0,
            hd_emitter_fade_in_ticks: 50,
            hd_emitter_fade_out_ticks: 13,
        };
        let listener = [10_000.0f32, 0.0, 10_200.0];
        let mut places = Vec::new();
        for x in -100..=100 {
            for z in -100..=100 {
                places.push([listener[0] + x as f32 * 3.5, 1.0, listener[2] + z as f32 * 3.5]);
            }
        }
        places.push([f32::NAN, 0.0, 0.0]);
        let full = |at: [f32; 3]| t::voice_matrix_hd(at, listener, &f, 0, 0, 2).ok().map_or(f32::INFINITY, |(_, [x, y, z], _)| (x * x + y * y + z * z).sqrt());
        for min in &f.minimum {
            let reject = d2r_audio::spatial::reject_distance(*min);
            let (mut far, mut near) = (0, 0);
            for at in &places {
                let rejected = full(*at) > reject;
                if emitter_far(*at, listener, reject) {
                    assert!(rejected, "{at:?} at {reject}: culled although audible");
                    far += 1;
                } else {
                    assert!(!rejected || full(*at).is_infinite(), "{at:?} at {reject}: far but not culled");
                    near += 1;
                }
            }
            assert!(far > 0 && near > 0, "both kinds at {reject}: {far} far, {near} near");
        }
    }
}

#[cfg(test)]
mod lut_host;
