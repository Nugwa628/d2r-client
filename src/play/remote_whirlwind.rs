//! Another connected player's Whirlwind (`skills.txt` 151) audio, 3D at the spinning unit, with the same
//! lifecycle the local spin has (`whirlwind_sound.rs`).
//!
//! SOURCES:
//! - Installed `skills.txt` row 151: `stsound` `barbarian_whirlwind`, `aurastate` `whirlwind` (states.txt 174).
//! - Installed `sounds.txt`: `barbarian_whirlwind` -> `barbarian_whirlwind_hd`, `Loop 0`, `Fade Out 6`, `Stop Inst 1`,
//!   `Tracking 1` (the voice follows its unit), a 3.286 s clip.
//! - `wire::state_cues` keeps every known unit's confirmed state set (0xA7 / 0xA8 / 0xA9 / 0xAA), drops a unit's
//!   set at its 0x0A and every set at an act load.
//!
//! Follow the remote spin state to stop short spins promptly and restart the clip during long spins.
//! - The cast packet starts the voice at the unit's drawn point (stopping that unit's previous spin voice).
//! - A unit that shows confirmed state 174 without a voice (it entered view mid-spin) starts one.
//! - While state 174 holds, the clip restarts after [`RETRIGGER_MS`]; the voice follows the drawn point.
//! - The voice stops (row `Fade Out`) when state 174 ends after it was seen, when the unit leaves the other-player
//!   list (0x0A, a removed or out-of-view player), and at an act load or world leave ([`RemoteWhirlwind::reset`]).
//! - A spin whose state never arrives keeps the earlier one-shot behaviour: the clip plays out once.
//!
//! Attach `stsound` to the caster. Whether retail uses the same mode and state cues for
//! local and remote spins remains uncertain.
//! Off switch: `D2R_REMOTE_WHIRLWIND_SOUND=0` (the cast packet's one-shot returns).

use std::collections::BTreeMap;

use crate::item_sounds::ItemSounds;

pub const WHIRLWIND_SKILL: u32 = 151;
/// states.txt `whirlwind`.
pub const WHIRLWIND_STATE: u16 = 174;
/// Restart before the 3.286 s clip ends while the spin state holds.
pub const RETRIGGER_MS: u64 = 2_900;
/// The installed clip length: a spin without a confirmed state is forgotten after it.
pub const CLIP_MS: u64 = 3_286;
pub const ENV: &str = "D2R_REMOTE_WHIRLWIND_SOUND";

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// The voice operations the tracker needs (the item sound player in the client, a fake in unit tests).
pub trait VoiceHost {
    /// Start `row` 3D at `emitter` for `listener` (subtiles): (voice, member, path) while it plays.
    fn start(&mut self, row: &str, emitter: [f32; 2], listener: [f32; 2]) -> Option<(u64, String, String)>;
    /// Re-place a started voice; false when it no longer plays.
    fn place(&mut self, voice: &(u64, String, String), emitter: [f32; 2], listener: [f32; 2]) -> bool;
    /// Stop a voice with its row's `Fade Out`.
    fn stop(&mut self, voice: u64);
}

impl VoiceHost for ItemSounds {
    fn start(&mut self, row: &str, emitter: [f32; 2], listener: [f32; 2]) -> Option<(u64, String, String)> {
        self.play_loop_at(row, emitter, listener)
    }
    fn place(&mut self, voice: &(u64, String, String), emitter: [f32; 2], listener: [f32; 2]) -> bool {
        self.place_voice(voice.0, &voice.1, &voice.2, emitter, listener)
    }
    fn stop(&mut self, voice: u64) {
        self.stop_voice(voice);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Spin {
    row: String,
    voice: Option<(u64, String, String)>,
    started_ms: u64,
    /// Confirmed state 174 was seen on the unit since this spin's voice started.
    state_seen: bool,
    /// Confirmed server stop (`0xA5 QueueSkillStop` for skill 151) ended this spin while state 174
    /// may still linger briefly before `0xA9`. Suppresses a stray restart until state 174 clears.
    ended_by_stop: bool,
}

/// The remote spins with their voices, keyed by player GUID.
#[derive(Debug, Default)]
pub struct RemoteWhirlwind {
    spins: BTreeMap<u32, Spin>,
}

impl RemoteWhirlwind {
    /// The players with a tracked spin (tests and logs).
    pub fn tracked(&self) -> Vec<u32> {
        self.spins.keys().copied().collect()
    }

    /// The live voice of `guid`'s spin.
    pub fn voice(&self, guid: u32) -> Option<u64> {
        self.spins.get(&guid).and_then(|s| s.voice.as_ref()).map(|v| v.0)
    }

    /// A remote 0x4C / 0x4D Whirlwind cast of `guid` drawn at `emitter`.
    pub fn on_cast(&mut self, host: &mut impl VoiceHost, row: &str, guid: u32, emitter: [f32; 2], listener: [f32; 2], now_ms: u64) {
        let state_seen = self.spins.get(&guid).is_some_and(|s| s.state_seen && !s.ended_by_stop);
        self.stop(host, guid);
        let voice = host.start(row, emitter, listener);
        self.spins.insert(guid, Spin { row: row.to_owned(), voice, started_ms: now_ms, state_seen, ended_by_stop: false });
    }

    /// A confirmed server stop (`0xA5 QueueSkillStop` for skill 151) of remote player `guid`:
    /// retire its active voice immediately and latch against a stray restart while state 174 clears.
    pub fn on_stop(&mut self, host: &mut impl VoiceHost, guid: u32) {
        if let Some(spin) = self.spins.get_mut(&guid) {
            if let Some(v) = spin.voice.take() {
                host.stop(v.0);
            }
            if spin.state_seen {
                spin.ended_by_stop = true;
            } else {
                self.spins.remove(&guid);
            }
        }
    }

    /// Once per network pass. `at(guid)`: the other player's drawn point while it is in the other-player list;
    /// `spinning(guid)`: its confirmed state 174; `spinners`: every other player with confirmed state 174.
    pub fn sync(
        &mut self,
        host: &mut impl VoiceHost,
        default_row: Option<&str>,
        at: impl Fn(u32) -> Option<[f32; 2]>,
        spinning: impl Fn(u32) -> bool,
        spinners: impl IntoIterator<Item = u32>,
        listener: Option<[f32; 2]>,
        now_ms: u64,
    ) {
        let Some(listener) = listener else { return };
        for guid in spinners {
            if let Some(row) = default_row
                && !self.spins.contains_key(&guid)
                && let Some(p) = at(guid)
            {
                let voice = host.start(row, p, listener);
                self.spins.insert(guid, Spin { row: row.to_owned(), voice, started_ms: now_ms, state_seen: true, ended_by_stop: false });
            }
        }
        let guids: Vec<u32> = self.spins.keys().copied().collect();
        for guid in guids {
            let Some(p) = at(guid) else {
                self.stop(host, guid);
                continue;
            };
            let spin_now = spinning(guid);
            let Some(spin) = self.spins.get_mut(&guid) else { continue };
            spin.state_seen |= spin_now;
            if spin.ended_by_stop {
                if !spin_now {
                    self.spins.remove(&guid);
                }
                continue;
            }
            if spin.state_seen && !spin_now {
                self.stop(host, guid);
                continue;
            }
            let elapsed = now_ms.saturating_sub(spin.started_ms);
            if spin_now && elapsed >= RETRIGGER_MS {
                if let Some(v) = spin.voice.take() {
                    host.stop(v.0);
                }
                spin.voice = host.start(&spin.row, p, listener);
                spin.started_ms = now_ms;
                continue;
            }
            if let Some(v) = &spin.voice
                && !host.place(v, p, listener)
            {
                spin.voice = None;
            }
            if !spin_now && spin.voice.is_none() && elapsed >= CLIP_MS.min(RETRIGGER_MS) {
                self.spins.remove(&guid);
            }
        }
    }

    /// Stop every remote spin voice (act load, world leave, off switch).
    pub fn reset(&mut self, host: &mut impl VoiceHost) {
        for (_, spin) in std::mem::take(&mut self.spins) {
            if let Some(v) = spin.voice {
                host.stop(v.0);
            }
        }
    }

    fn stop(&mut self, host: &mut impl VoiceHost, guid: u32) {
        if let Some(spin) = self.spins.remove(&guid)
            && let Some(v) = spin.voice
        {
            host.stop(v.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        next: u64,
        live: Vec<u64>,
        started: Vec<(u64, [f32; 2])>,
        rows: Vec<String>,
        placed: Vec<(u64, [f32; 2])>,
        stopped: Vec<u64>,
    }

    impl VoiceHost for Fake {
        fn start(&mut self, row: &str, emitter: [f32; 2], _listener: [f32; 2]) -> Option<(u64, String, String)> {
            self.next += 1;
            self.live.push(self.next);
            self.started.push((self.next, emitter));
            self.rows.push(row.to_owned());
            Some((self.next, String::new(), String::new()))
        }
        fn place(&mut self, voice: &(u64, String, String), e: [f32; 2], _l: [f32; 2]) -> bool {
            self.placed.push((voice.0, e));
            self.live.contains(&voice.0)
        }
        fn stop(&mut self, voice: u64) {
            self.live.retain(|v| *v != voice);
            self.stopped.push(voice);
        }
    }

    const ROW: &str = "barbarian_whirlwind";
    const L: Option<[f32; 2]> = Some([10.0, 10.0]);

    #[test]
    fn remote_whirlwind_stops_on_state_end_and_restarts_while_spinning() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        let at = |g: u32| (g == 7).then_some([12.0, 10.0]);
        t.on_cast(&mut h, ROW, 7, [12.0, 10.0], [10.0, 10.0], 0);
        assert_eq!(t.voice(7), Some(1));
        // State arrives, holds past the retrigger: one clean restart, the old voice stopped first.
        t.sync(&mut h, Some(ROW), at, |_| true, [7], L, 100);
        assert_eq!(t.voice(7), Some(1));
        t.sync(&mut h, Some(ROW), at, |_| true, [7], L, RETRIGGER_MS + 1);
        assert_eq!(h.stopped, vec![1]);
        assert_eq!(t.voice(7), Some(2));
        // State ends: the voice stops at once (no 3.3 s tail).
        t.sync(&mut h, Some(ROW), at, |_| false, [], L, RETRIGGER_MS + 400);
        assert_eq!(h.stopped, vec![1, 2]);
        assert!(t.tracked().is_empty());
        assert!(h.live.is_empty(), "no remote Whirlwind voice may outlive its spin");
    }

    #[test]
    fn remote_whirlwind_stops_on_unit_removal_and_act_load() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        t.on_cast(&mut h, ROW, 7, [12.0, 10.0], [10.0, 10.0], 0);
        t.on_cast(&mut h, ROW, 8, [14.0, 10.0], [10.0, 10.0], 0);
        // 0x0A removes player 7 (gone from the other-player list): only its voice stops.
        t.sync(&mut h, Some(ROW), |g| (g == 8).then_some([14.0, 10.0]), |_| true, [8], L, 50);
        assert_eq!(h.stopped, vec![1]);
        assert_eq!(t.tracked(), vec![8]);
        // Act load / world leave: everything stops.
        t.reset(&mut h);
        assert!(h.live.is_empty());
        assert!(t.tracked().is_empty());
    }

    #[test]
    fn remote_whirlwind_starts_mid_spin_and_keeps_one_voice_per_unit() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        let at = |g: u32| (g == 9).then_some([20.0, 20.0]);
        // Entered view already spinning: one voice at its drawn point.
        t.sync(&mut h, Some(ROW), at, |_| true, [9], L, 0);
        t.sync(&mut h, Some(ROW), at, |_| true, [9], L, 40);
        assert_eq!(h.started, vec![(1, [20.0, 20.0])]);
        // A recast replaces the voice instead of stacking a second one.
        t.on_cast(&mut h, ROW, 9, [20.0, 20.0], [10.0, 10.0], 80);
        assert_eq!(h.live, vec![2]);
        assert_eq!(h.stopped, vec![1]);
    }

    #[test]
    fn remote_whirlwind_without_state_plays_the_clip_once() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        let at = |g: u32| (g == 7).then_some([12.0, 10.0]);
        t.on_cast(&mut h, ROW, 7, [12.0, 10.0], [10.0, 10.0], 0);
        t.sync(&mut h, Some(ROW), at, |_| false, [], L, 1_000);
        assert_eq!(t.voice(7), Some(1), "no state seen yet: the cast's clip keeps playing");
        h.live.clear(); // the clip ended by itself
        t.sync(&mut h, Some(ROW), at, |_| false, [], L, CLIP_MS + 10);
        assert!(t.tracked().is_empty());
        assert!(h.stopped.is_empty(), "no restart and no stop without a confirmed spin state");
    }

    #[test]
    fn remote_whirlwind_stops_on_queue_skill_stop_without_stray_restart() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        let at = |g: u32| (g == 7).then_some([12.0, 10.0]);
        t.on_cast(&mut h, ROW, 7, [12.0, 10.0], [10.0, 10.0], 0);
        t.sync(&mut h, Some(ROW), at, |_| true, [7], L, 50);
        assert_eq!(t.voice(7), Some(1));
        // Confirmed 0xA5 stop arrives before 0xA9 clears state 174.
        t.on_stop(&mut h, 7);
        assert_eq!(h.stopped, vec![1]);
        assert_eq!(t.voice(7), None);
        // Lingering state 174 must not start a fresh voice.
        t.sync(&mut h, Some(ROW), at, |_| true, [7], L, 51);
        assert_eq!(t.voice(7), None);
        assert_eq!(h.started.len(), 1);
        // Once state 174 clears, a subsequent spin starts cleanly.
        t.sync(&mut h, Some(ROW), at, |_| false, [], L, 52);
        assert!(t.tracked().is_empty());
        t.sync(&mut h, Some(ROW), at, |_| true, [7], L, 100);
        assert_eq!(t.voice(7), Some(2));
    }

    #[test]
    fn remote_whirlwind_custom_row_lives_without_a_default_row() {
        let mut h = Fake::default();
        let mut t = RemoteWhirlwind::default();
        t.on_cast(&mut h, "custom_spin", 7, [12.0, 10.0], [10.0, 10.0], 0);
        t.sync(&mut h, None, |_| Some([13.0, 10.0]), |_| true, [7, 8], L, 100);
        assert_eq!(h.placed, vec![(1, [13.0, 10.0])]);
        assert_eq!(t.tracked(), vec![7], "no unseen spinner starts without a default row");
        t.sync(&mut h, None, |_| Some([13.0, 10.0]), |_| true, [7], L, RETRIGGER_MS + 1);
        assert_eq!(h.rows, ["custom_spin", "custom_spin"]);
        assert_eq!(h.stopped, vec![1]);
        t.sync(&mut h, None, |_| Some([13.0, 10.0]), |_| false, [], L, RETRIGGER_MS + 40);
        assert_eq!(h.stopped, vec![1, 2]);
        assert!(t.tracked().is_empty());
        assert!(h.live.is_empty());
    }
}
