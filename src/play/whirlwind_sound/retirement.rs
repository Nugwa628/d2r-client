use super::*;
use crate::play::owner_whirlwind::{OwnerScope, OwnerWhirlwind, ReassignKind, WrittenCast};
use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
use d2_gs::unit_states::{SendWidth, StateMessage, StateStat};
use d2r_audio::mix::{Clip, Mixer, Source, VoiceSpec};
use std::sync::Arc;

// Device-free mixer with a shared synthetic one-shot and the row's six-tick fade.
struct Audio {
    mixer: Mixer,
    clip: Arc<Clip>,
}

impl Audio {
    fn new(cap: usize) -> Self {
        let clip = Clip {
            path: "test".into(),
            rate: 8_000,
            source_channels: 2,
            frames: vec![[0.25; 2]; 3_286 * 8].into_boxed_slice(),
        };
        Self { mixer: Mixer::new(8_000, [cap, cap]), clip: Arc::new(clip) }
    }
}

impl SpinAudio for Audio {
    fn start_spin(&mut self, _skill: Option<u16>) -> Option<u64> {
        self.mixer.start(
            Source::Clip(self.clip.clone()),
            VoiceSpec {
                gain: 1.0,
                pitch_percent: 100,
                fade_in_ticks: 0,
                fade_out_ticks: 6,
                looped: false,
                loop_start: 0,
                is_2d: true,
                bus: None,
            },
        )
    }

    fn stop_spin(&mut self, voice: u64) {
        self.mixer.stop(voice);
    }
}

// The reducer emits StoppedFollowing on the local 0xA5, before any state-off event.
fn receipts(write: u64) -> (Receipt, Receipt) {
    let scope = OwnerScope { connection: 1, world: 1, player: 1, assignment: 1, placement: 1 };
    let mut owner = OwnerWhirlwind::default();
    assert_eq!(owner.bind(write - 1, Some(scope)), None);
    let cast = WrittenCast::PointWhirlwind { skill: 151, origin: Position { x: 10, y: 10 }, aim: Position { x: 30, y: 10 } };
    assert_eq!(owner.written(scope, write, cast), None);
    let width = |stat: u16| {
        let bits = match stat {
            350 => 9,
            351 => 8,
            _ => return None,
        };
        Some(SendWidth { bits, param_bits: 0, signed: false })
    };
    let mut observe = |offset: u64, event: WorldEvent| {
        owner.observe(scope, write + offset, &event, None, ReassignKind::Unclassified, width)
    };
    assert_eq!(observe(1, WorldEvent::UnitState(vec![0xa7, 0, 1, 0, 0, 0, 18])), None);
    assert_eq!(observe(2, WorldEvent::UnitState(vec![0xa7, 0, 1, 0, 0, 0, 54])), None);
    let spin = StateMessage::Set {
        unit_type: 0,
        unit_id: 1,
        state: 174,
        stats: vec![StateStat { stat: 350, param: 0, value: 151 }, StateStat { stat: 351, param: 0, value: 1 }],
    };
    let admitted = observe(3, WorldEvent::UnitState(spin.to_server_message(width).unwrap().encode())).unwrap();
    assert_eq!(admitted.fact, Fact::Admitted);
    let stop = |unit| decode_world_typed(&[0xa5, 0, unit, 0, 0, 0, 151, 0]).unwrap().unwrap().0;
    assert_eq!(observe(4, stop(2)), None);
    let stopped = observe(5, stop(1)).unwrap();
    assert_eq!(stopped.fact, Fact::StoppedFollowing);
    assert_eq!(stopped.attempt, admitted.attempt);
    (admitted, stopped)
}

#[test]
fn matching_stop_fades_retrigger_and_latches_until_state_off() {
    let (start, stop) = receipts(2);
    let mut sound = WhirlwindSound::default();
    let mut audio = Audio::new(4);
    sound.observe(start, 0, &mut audio);
    let first = sound.voice.unwrap().0;
    sound.observe_state(true, 2_899, &mut audio);
    assert_eq!(sound.voice, Some((first, 0)));
    audio.mixer.pull(2_900 * 8).unwrap();
    sound.observe_state(true, 2_900, &mut audio);
    let second = sound.voice.unwrap().0;
    assert_ne!(first, second);
    assert!(!audio.mixer.joinable(first));
    assert!(audio.mixer.joinable(second));

    sound.observe(stop, 2_901, &mut audio);
    assert!(!audio.mixer.joinable(second));
    assert!(audio.mixer.playing(second));
    assert_eq!(sound.voice, None);
    sound.observe_state(true, 2_902, &mut audio);
    assert_eq!(sound.voice.is_none(), whirlwind_end_latch());
    audio.mixer.pull(250 * 8).unwrap();
    assert!(!audio.mixer.playing(second));
    sound.observe_state(false, 3_152, &mut audio);
    sound.observe_state(true, 3_153, &mut audio);
    assert!(audio.mixer.joinable(sound.voice.unwrap().0));
}

#[test]
fn stale_stop_cannot_retire_a_new_attempt_after_retrigger_or_a_state_only_spin() {
    let (a, stop_a) = receipts(2);
    let (b, stop_b) = receipts(10);
    let mut sound = WhirlwindSound::default();
    let mut audio = Audio::new(4);
    sound.observe(a, 0, &mut audio);
    let old = sound.voice.unwrap().0;
    sound.observe(b, 100, &mut audio);
    assert!(!audio.mixer.joinable(old));
    sound.observe_state(true, 3_000, &mut audio);
    let current = sound.voice.unwrap().0;
    sound.observe(stop_a, 3_001, &mut audio);
    sound.observe(a, 3_002, &mut audio);
    assert_eq!(sound.owner, Some(b.attempt));
    assert_eq!(sound.voice, Some((current, 3_000)));
    assert!(audio.mixer.joinable(current));
    assert!(!sound.ended_by_owner);

    sound.observe_state(false, 3_003, &mut audio);
    assert!(!audio.mixer.joinable(current));
    sound.observe_state(true, 3_004, &mut audio);
    let unowned = sound.voice.unwrap().0;
    sound.observe(stop_b, 3_005, &mut audio);
    assert!(audio.mixer.joinable(unowned));
    assert!(!sound.ended_by_owner);
}

#[test]
fn retry_after_voice_cap_refusal_keeps_the_admitted_owner() {
    let (start, stop) = receipts(2);
    let mut sound = WhirlwindSound::default();
    let mut audio = Audio::new(1);
    audio.mixer.steal = false;
    sound.observe(start, 0, &mut audio);
    sound.observe_state(true, 2_900, &mut audio);
    assert_eq!(sound.voice, None, "the first voice still occupies the slot during its fade");
    audio.mixer.pull(250 * 8).unwrap();
    sound.observe_state(true, 3_150, &mut audio);
    let retry = sound.voice.unwrap().0;
    assert!(audio.mixer.joinable(retry));
    sound.observe(stop, 3_151, &mut audio);
    assert!(!audio.mixer.joinable(retry));
}

#[test]
fn state_only_spin_stops_on_confirmed_stop_and_latches_until_state_off() {
    let mut sound = WhirlwindSound::default();
    let mut audio = Audio::new(4);
    sound.observe_state(true, 100, &mut audio);
    let voice = sound.voice.unwrap().0;
    assert!(audio.mixer.joinable(voice));

    sound.observe_confirmed_stop(&mut audio);
    assert!(!audio.mixer.joinable(voice));
    assert!(audio.mixer.playing(voice));
    assert_eq!(sound.voice, None);

    // State 174 lingering briefly before 0xA9 must not restart the stopped voice.
    sound.observe_state(true, 101, &mut audio);
    assert_eq!(sound.voice.is_none(), whirlwind_end_latch());
    audio.mixer.pull(250 * 8).unwrap();
    assert!(!audio.mixer.playing(voice));

    // Once state 174 turns off, a subsequent spin can start cleanly.
    sound.observe_state(false, 360, &mut audio);
    sound.observe_state(true, 361, &mut audio);
    assert!(audio.mixer.joinable(sound.voice.unwrap().0));
}
