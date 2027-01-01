//! Ambience for the installed character-select scenery used by Cinematic View.

use std::cell::Cell;
use std::collections::HashMap;

use glam::{Mat4, Vec3};
use serde_json::Value;

use super::{AmbientSchedule, Audio, COUNTER_HZ, Emit, Emitter, MapEmitter, Tsv, VoiceScope};

const PRESET: &str = "data/hd/env/preset/ui/frontendact2.json";
const LAYOUT: &str = "data/global/ui/layouts/mainmenupanelhd.json";

thread_local! {
    static REQUESTED_ACT: Cell<Option<u8>> = const { Cell::new(None) };
}

/// Independent of the Bestiary actor serial, which can change inside the same scenery.
pub fn cinematic_scene(act: Option<u8>) {
    REQUESTED_ACT.set(act.filter(|act| (1..=5).contains(act)));
}

pub(super) fn requested_act(paused: bool) -> Option<u8> {
    REQUESTED_ACT.get().filter(|_| paused)
}

pub(super) struct Scene {
    listener: [f32; 3],
    environment: String,
    line: usize,
    bed: String,
    event: String,
    event_delay: i64,
    emitters: Vec<MapEmitter>,
}

#[derive(Default)]
pub(super) struct Playback {
    pub(super) act: Option<u8>,
    time: f64,
    bed: Option<u64>,
    bed_retry: f64,
    event_loop: Option<u64>,
    schedule: AmbientSchedule,
    emitters: HashMap<String, Emitter>,
}

impl Playback {
    pub(super) fn is_stopped(&self) -> bool {
        self.act.is_none() && self.bed.is_none() && self.event_loop.is_none() && self.emitters.is_empty()
    }
}

impl Audio {
    pub(super) fn sync_cinematic_audio(&mut self, act: Option<u8>) {
        if self.cinematic.act == act {
            return;
        }
        let previous = self.cinematic.act;
        if previous.is_some() {
            self.cancel_scope(VoiceScope::Cinematic);
        }
        self.cinematic = Playback { act, ..Playback::default() };
        let sample = self.mixer.lock().map(|m| m.clock).unwrap_or_default();
        if let Some(previous) = previous {
            println!("906 cinematic audio leave Act {previous} frame {} sample {sample}", self.ticks);
        }
        let Some(act) = act else { return };
        let sources = self.cinematic_sources.get_or_insert_with(|| load(&*self.read, &self.envs));
        let scene = match sources {
            Ok(sources) => &sources[usize::from(act - 1)],
            Err(error) => {
                eprintln!("906 cinematic audio Act {act}: {error}");
                return;
            }
        };
        self.cinematic.emitters = scene.emitters.iter().cloned().map(|e| {
            (e.key.clone(), Emitter { e, deadline: None, voice: None, dist: f32::INFINITY, slot: None, reject_px: None })
        }).collect();
        println!(
            "906 cinematic audio enter Act {act} frame {} sample {sample}: {} soundenviron.txt line {}, listener {:?}, bed {}, event {} ({} counter units), {} placed emitters",
            self.ticks, scene.environment, scene.line, scene.listener, scene.bed, scene.event,
            scene.event_delay, scene.emitters.len(),
        );
    }

    pub(super) fn cinematic_audio_tick(&mut self, step: f64) {
        let Some(act) = self.cinematic.act else { return };
        let Some(Ok(scenes)) = &self.cinematic_sources else { return };
        let scene = &scenes[usize::from(act - 1)];
        let listener = scene.listener;
        let time = self.cinematic.time;
        let (bed_alive, event_loop_alive) = self.mixer.lock().map(|m| {
            (
                self.cinematic.bed.is_some_and(|id| m.playing(id)),
                self.cinematic.event_loop.is_some_and(|id| m.playing(id)),
            )
        }).unwrap_or_default();
        let counter = (time * COUNTER_HZ).floor() as u32;
        let due = !event_loop_alive && self.cinematic.schedule.due(
            counter, Some(&scene.event), scene.event_delay, &mut self.sel.lcg,
        );
        let event_delay = scene.event_delay;
        let bed = (!bed_alive && time >= self.cinematic.bed_retry).then(|| scene.bed.clone());
        let event = due.then(|| scene.event.clone());

        let previous = std::mem::replace(&mut self.scope, VoiceScope::Cinematic);
        if let Some(bed) = bed {
            self.cinematic.bed = self.play(&format!("cinematic Act {act} bed"), &bed);
            self.cinematic.bed_retry = time + 1.0;
        }
        if let Some(event) = event {
            self.play_cinematic_event(act, &event, event_delay, counter);
        }
        let emitters = std::mem::take(&mut self.cinematic.emitters);
        self.cinematic.emitters = self.advance_emitters(
            emitters, time, listener, &format!("cinematic Act {act} emitter"),
        );
        self.scope = previous;
        self.cinematic.time += step;
    }

    fn play_cinematic_event(&mut self, act: u8, name: &str, delay: i64, counter: u32) {
        let event = format!("cinematic Act {act} event");
        let choice = match self.sel.select(&self.bank, name) {
            Ok(choice) => choice,
            Err(error) => {
                self.say_once(&event, format!("906 sound {event} {name}: {error}"));
                return;
            }
        };
        let looped = self.bank.rows[choice.row].looped;
        // The scheduler writes its RNG result to the admitted voice as raw audio
        // X/Y with Z = 0. Preview the draw so a refused start leaves the deadline unchanged.
        let mut schedule = self.cinematic.schedule.clone();
        let mut rng = self.sel.lcg;
        let pos = schedule.accepted(counter, delay, &mut rng);
        let emit = Emit::AudioPlane([pos[0] as f32, pos[1] as f32, 0.0]);
        if let Some(id) = self.play_choice(&event, choice, None, Some(emit), 1.0, None, true) {
            if looped {
                self.cinematic.event_loop = Some(id);
            }
            let (last, wait) = schedule.deadline();
            self.cinematic.schedule = schedule;
            self.sel.lcg = rng;
            let sample = self.mixer.lock().map(|m| m.clock).unwrap_or_default();
            println!("906 {event} voice {id} sample {sample} t {:.3}s counter {counter} helper {pos:?} next {last}+{wait}", self.cinematic.time);
        }
    }
}

/// The menu has negative Z islands. Project the authored PlayerMover using the
/// same sub-tile arithmetic as gameplay's listener with signed coordinates.
pub(super) fn emitter_relative(position: [f32; 3], listener: [f32; 3]) -> Option<[f32; 3]> {
    use d2r_audio::spatial::{Rounding, emitter_plane, relative};

    let a = (listener[0] * 16.0).floor() as i32;
    let b = (listener[2] * 16.0).floor() as i32;
    let listener = [(a - b) >> 1, (a + b) >> 2];
    let emitter = emitter_plane([position[0].to_bits(), position[2].to_bits()]).ok()?;
    relative(emitter, listener, Rounding::NearestEven).ok()
}

fn vec3(value: &Value) -> Option<[f32; 3]> {
    let cells = if value.is_array() {
        [&value[0], &value[1], &value[2]]
    } else {
        [&value["x"], &value["y"], &value["z"]]
    };
    let [x, y, z] = cells.map(Value::as_f64);
    let point = [x? as f32, y? as f32, z? as f32];
    point.into_iter().all(f32::is_finite).then_some(point)
}

fn load(read: &dyn Fn(&str) -> Result<Vec<u8>, String>, envs: &Tsv) -> Result<[Scene; 5], String> {
    let layout = read(LAYOUT)?;
    let layout = std::str::from_utf8(layout.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&layout))
        .map_err(|error| format!("{LAYOUT}: {error}"))?;
    let layout = d2r_ui::jsonc::parse(layout)?;
    let widgets = layout["children"].as_array().ok_or("Character-select widgets missing")?;
    let preset = read(PRESET)?;
    let preset: Value = serde_json::from_slice(preset.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&preset))
        .map_err(|error| format!("{PRESET}: {error}"))?;
    let entities = preset["entities"].as_array().ok_or("Character-select entities missing")?;
    let mut scenes = Vec::with_capacity(5);
    for act in 1..=5 {
        let message = format!("CharacterSelect:SelectAct:Act{act}");
        let listener = widgets.iter().find(|w| {
            w["type"] == "PlayerMoverWidget" && w["fields"]["activateOnMessage"] == message
        }).and_then(|w| vec3(&w["fields"]["position"])).ok_or_else(|| format!("Act {act} PlayerMover position missing"))?;
        let environment_entity = format!("SFX_act{act}_audio_environment");
        let (transform, override_component) = entities.iter().find(|e| e["name"] == environment_entity)
            .and_then(|e| {
                let components = e["components"].as_array()?;
                let transform = components.iter().find(|c| c["type"] == "TransformDefinitionComponent")?;
                let volume = components.iter().find(|c| c["type"] == "AudioEnvironmentOverrideComponent")?;
                Some((transform, volume))
            }).ok_or_else(|| format!("Act {act} primary audio environment missing"))?;
        let matrix = d2r_map::generation::stamps::transform_matrix(transform).map_err(|error| error.to_string())?;
        let local = Mat4::from_cols_array_2d(&matrix).inverse().transform_point3(Vec3::from_array(listener));
        let low = vec3(&override_component["min"]).ok_or("Invalid audio volume minimum")?;
        let high = vec3(&override_component["max"]).ok_or("Invalid audio volume maximum")?;
        if !local.to_array().iter().zip(low.into_iter().zip(high)).all(|(p, (lo, hi))| (lo..=hi).contains(p)) {
            return Err(format!("Act {act} PlayerMover outside {environment_entity}"));
        }
        let environment = override_component["overrideEnvironment"].as_str().ok_or("Audio override has no handle")?;
        let (index, row) = envs.rows.iter().enumerate().find(|(_, row)| envs.get(row, "Handle") == environment)
            .ok_or_else(|| format!("soundenviron.txt has no {environment}"))?;
        let bed = envs.get(row, "HD Day Ambience");
        let event = envs.get(row, "HD Day Event");
        let event_delay = envs.int(row, "HD Event Delay");
        if bed.is_empty() || event.is_empty() || event_delay <= 0
            || bed != envs.get(row, "HD Night Ambience") || event != envs.get(row, "HD Night Event")
        {
            return Err(format!("Invalid or phase-dependent Cinematic ambience in {environment}"));
        }
        scenes.push(Scene {
            listener, environment: environment.to_owned(), line: envs.lines[index], bed: bed.to_owned(),
            event: event.to_owned(), event_delay, emitters: Vec::new(),
        });
    }
    for entity in entities {
        let Some(components) = entity["components"].as_array() else { continue };
        let Some(position) = components.iter().find(|c| c["type"] == "TransformDefinitionComponent")
            .and_then(|c| vec3(&c["position"])) else { continue };
        // The five scenery islands share a preset but are separated along Z.
        let scene = scenes.iter_mut().min_by(|a, b| {
            (a.listener[2] - position[2]).abs().total_cmp(&(b.listener[2] - position[2]).abs())
        }).expect("five source environments");
        for (index, component) in components.iter().enumerate().filter(|(_, c)| c["type"] == "AudioEmitterComponent") {
            let Some(audio_id) = component["audioId"].as_str().filter(|id| !id.is_empty()) else { continue };
            let entity_name = entity["name"].as_str().ok_or("Unnamed Cinematic audio emitter")?;
            let delay = &component["randomDelay"];
            let a = delay["x"].as_f64().unwrap_or(0.0) as f32;
            let b = delay["y"].as_f64().unwrap_or(0.0) as f32;
            scene.emitters.push(MapEmitter {
                key: format!("{entity_name}:{index}"),
                audio_id: audio_id.to_owned(),
                delay: [a.min(b), a.max(b)],
                force_no_random: component["forceNoRandom"].as_bool().unwrap_or(false),
                position,
            });
        }
    }
    scenes.try_into().map_err(|_| "Expected five Cinematic audio scenes".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Kind, monster_tests};
    use sha2::{Digest, Sha256};

    // Replay the installed scene rather than comparing to one historical mix.
    #[derive(Debug, PartialEq)]
    struct Frame {
        emitters: Vec<(String, Option<f64>, Option<usize>, Option<u64>)>,
        rng: (u32, u32, u32),
        schedule: (u32, u32),
        starts: Vec<(f64, String, String, Option<[f32; 2]>)>,
        pcm: [u8; 32],
    }

    fn check_entry(a: &Audio, mut seed: u32) {
        let mut emitters: Vec<_> = a.cinematic.emitters.iter().collect();
        emitters.sort_unstable_by_key(|(key, _)| *key);
        for (key, s) in emitters {
            let eligible = a.emitter_reject[&s.e.audio_id].as_ref()
                .is_some_and(|row| s.dist <= d2r_audio::spatial::reject_distance(row.min));
            let expected = eligible.then(|| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let [low, high] = s.e.delay;
                let unit = (seed & 0x7f_ffff) as f32 / 8_388_608.0;
                f64::from(low + unit * (high - low))
            });
            assert_eq!(s.deadline, expected, "initial delay for {key} at tick {}", a.ticks);
            if super::super::event_log() {
                println!("cinematic delay tick {} key {key} seed {seed} deadline {expected:?}", a.ticks);
            }
        }
        assert_eq!(a.emitter_rng, seed);
    }

    #[test]
    #[ignore = "requires installed character-select audio and output path"]
    fn cinematic_all_acts_capture() {
        let _ = d2r_assets::gamefiles::require();
        let wav = std::env::var("D2R_CINEMATIC_AUDIO_PROOF").unwrap();
        let _serial = monster_tests::serial();
        let mut reference = Vec::new();
        exercise(Kind::Capture(wav), |frame| reference.push(frame));
        let mut frames = reference.into_iter().enumerate();
        exercise(Kind::Pull, |frame| {
            let (tick, expected) = frames.next().expect("extra replay tick");
            assert_eq!(frame, expected, "first divergent cinematic tick {tick}");
        });
        assert!(frames.next().is_none(), "short replay");
    }

    fn exercise(kind: Kind, mut observe: impl FnMut(Frame)) {
        let mut audio = Audio::open(kind).unwrap();
        let pcm = audio.mixer.lock().unwrap().tap(16);
        let mut next_frame = 0_u64;
        let mut frame = |a: &mut Audio, act| {
            cinematic_scene(act);
            a.ticks += 1;
            a.sync_cinematic_audio(requested_act(true));
            let seed = a.emitter_rng;
            let entering = act.is_some() && a.cinematic.time == 0.0;
            a.cinematic_audio_tick(0.04);
            if entering {
                check_entry(a, seed);
            }
            a.pump(None, 0.04, None);
            let mut peak = 0.0_f32;
            let mut samples = 0;
            let mut digest = Sha256::new();
            for block in pcm.try_iter() {
                assert_eq!((block.rate, block.channels), (48_000, 2));
                assert_eq!(block.first_frame, next_frame);
                next_frame += (block.samples.len() / 2) as u64;
                digest.update(bytemuck::cast_slice::<f32, u8>(&block.samples));
                for sample in &block.samples {
                    assert!(sample.is_finite());
                    peak = peak.max(sample.abs());
                    samples += 1;
                }
            }
            assert_eq!(samples, 2 * 1_920);
            let mut emitters: Vec<_> = a.cinematic.emitters.iter()
                .map(|(key, s)| (key.clone(), s.deadline, s.slot, s.voice)).collect();
            emitters.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            observe(Frame {
                emitters,
                rng: (a.emitter_rng, a.sel.lcg.low, a.sel.lcg.high),
                schedule: a.cinematic.schedule.deadline(),
                starts: std::mem::take(&mut *monster_tests::HISTORY.lock().unwrap()),
                pcm: digest.finalize().into(),
            });
            peak
        };

        for (act, bed, event, delay, emitters) in [
            (1, "act1_scene_front_end", "event_fe_act_1_windloop_hd", 1000, 2),
            (2, "act2_scene_hd_front_end", "event_fe_act_2_birds_hd1", 500, 9),
            (3, "act3_scene_hd_front_end", "event_fe_act_3_birds_hd1", 500, 18),
            (4, "act4_scene_hd_front_end", "event_fe_act_4_hd1", 900, 1),
            (5, "act5_scene_hd_front_end", "event_fe_act_5_hd1", 900, 4),
        ] {
            let old_bed = audio.cinematic.bed;
            let mut peak = frame(&mut audio, Some(act));
            let scene = &audio.cinematic_sources.as_ref().unwrap().as_ref().unwrap()[usize::from(act - 1)];
            assert_eq!((scene.bed.as_str(), scene.event.as_str(), scene.event_delay, scene.emitters.len()), (bed, event, delay, emitters));
            let bed_voice = audio.cinematic.bed.unwrap();
            assert!(old_bed.is_none_or(|id| !audio.mixer.lock().unwrap().playing(id)));
            let preview = if act == 2 {
                audio.scope = VoiceScope::Bestiary;
                let id = audio.play("cinematic test preview", "fallen_attack_1").unwrap();
                audio.scope = VoiceScope::Gameplay;
                Some(id)
            } else {
                None
            };
            peak = peak.max(frame(&mut audio, Some(act)));
            assert!(preview.is_none_or(|id| audio.mixer.lock().unwrap().playing(id)));
            // Exercise the same scope reset as an actor change within this act.
            audio.close_bestiary();
            assert!(audio.mixer.lock().unwrap().playing(bed_voice));
            assert!(preview.is_none_or(|id| !audio.mixer.lock().unwrap().playing(id)));

            let mut emitter_played = false;
            for _ in 2..1_400 {
                peak = peak.max(frame(&mut audio, Some(act)));
                assert_eq!(audio.cinematic.bed, Some(bed_voice));
                emitter_played |= audio.cinematic.emitters.values().any(|e| e.voice.is_some());
            }
            let (_, wait) = audio.cinematic.schedule.deadline();
            assert!((delay - delay / 3..=delay + delay / 3).contains(&i64::from(wait)));
            assert_ne!(audio.cinematic.schedule.deadline().0, 0);
            assert!(emitter_played, "Act {act} placed emitters never admitted");
            assert!(peak > 0.0, "Act {act} mixed no PCM");
            println!("906 cinematic proof Act {act}: bed {bed_voice}, 56s, peak {peak:.6}");
        }
        assert_eq!(frame(&mut audio, None), 0.0);
        for _ in 0..49 {
            assert_eq!(frame(&mut audio, None), 0.0);
        }
        let mut peak = 0.0_f32;
        for _ in 0..125 {
            peak = peak.max(frame(&mut audio, Some(2)));
        }
        assert!(peak > 0.0);
        let bed_voice = audio.cinematic.bed.unwrap();
        // Leaving Cinematic View also preserves an already playing actor voice.
        audio.scope = VoiceScope::Bestiary;
        let preview = audio.play("cinematic test preview at exit", "fallen_attack_1").unwrap();
        audio.scope = VoiceScope::Gameplay;
        frame(&mut audio, None);
        let mut mixer = audio.mixer.lock().unwrap();
        assert!(!mixer.playing(bed_voice));
        assert!(mixer.playing(preview));
        assert!(mixer.cancel(preview));
        drop(mixer);
        assert_eq!(frame(&mut audio, None), 0.0);
    }
}
