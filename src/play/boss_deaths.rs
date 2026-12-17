//! Act boss and signature quest boss death-event controls in the connected client.
//!
//! Strictly driven by installed D2R `missiles.txt` / `missiles.json` / `sounds.txt` rows:
//! - Blood Raven (`bloodraven`): `brdeathcontrol` lightning bolts/hits, mist/spirit clouds, and
//!   `bloodraven_mist_begin` / bounded `bloodraven_mist_loop` / `bloodraven_mist_end` / `amazon_lightning_1`.
//! - Duriel (`duriel`): `durieldeathcontrol` falling rocks/debris, `andariel_rock_1` impacts, and
//!   `DURIEL_DEATH` camera shake at client frame 75 (3000 ms).
//! - Mephisto (`mephisto`): `mephistodeathcontrol` + `mephistohole*` chasm, firewall trails, flying rocks,
//!   fireball/firebolt impacts, and bounded `object_fire_loop_magic`.
//! - Baal (`baalcrab` / `uberbaal`): `baalfx control` spectral death heads, escaping spirits, falling
//!   Worldstone debris, `baal_deathhead_2..3` / `quest_hellforge_soul_1` / `andariel_rock_1`, and
//!   `WORLDSTONE` camera shake at client frame 40 (1600 ms).
//! - Shenk the Overseer (`overseer1` with SuperUnique `Siege Boss`): `overseercontrol` Act V catapult
//!   bombardment and impact cues.
//! - Izual (`izual` / `uberizual`): HD mist/sparks already play from `izual/death` `combined.timelines`;
//!   this adds the bounded `izual_mist_loop` audio cue (frames 10..180).
//!
//! `D2R_BOSS_DEATHS=0` turns it off.

use std::collections::HashSet;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{MonsterPacket, ServerUnitId, mode};

use crate::monsters::{MonsterInstance, MonsterRegistry};

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BOSS_DEATHS").map_or(true, |v| v.trim() != "0"))
}

const FRAME_MS: u64 = 40;
/// `durieldeathcontrol` counts down from Range 400 and triggers shake at frame 325 (75 frames = 3000 ms).
#[cfg(feature = "world")]
const DURIEL_SHAKE_DELAY_MS: u32 = 75 * 40;
/// Worldstone quake delay during `baalfx control`.
#[cfg(feature = "world")]
const BAAL_SHAKE_DELAY_MS: u32 = 40 * 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BossEventKind {
    BloodRaven,
    Duriel,
    Mephisto,
    Baal,
    Shenk,
    Izual,
}

fn classify_boss(monstats_id: &str, superunique_key: Option<&str>) -> Option<BossEventKind> {
    if monstats_id.eq_ignore_ascii_case("bloodraven") {
        Some(BossEventKind::BloodRaven)
    } else if monstats_id.eq_ignore_ascii_case("duriel") {
        Some(BossEventKind::Duriel)
    } else if monstats_id.eq_ignore_ascii_case("mephisto") {
        Some(BossEventKind::Mephisto)
    } else if monstats_id.eq_ignore_ascii_case("baalcrab") || monstats_id.eq_ignore_ascii_case("uberbaal") {
        Some(BossEventKind::Baal)
    } else if monstats_id.eq_ignore_ascii_case("overseer1")
        && superunique_key.is_some_and(|k| k.eq_ignore_ascii_case("siege boss"))
    {
        Some(BossEventKind::Shenk)
    } else if monstats_id.eq_ignore_ascii_case("izual") || monstats_id.eq_ignore_ascii_case("uberizual") {
        Some(BossEventKind::Izual)
    } else {
        None
    }
}

struct LoopState {
    sound: &'static str,
    from_ms: u64,
    until_ms: u64,
    voice: Option<(u64, String, String)>,
    done: bool,
}

struct Run {
    pos: [f32; 2],
    cues: Vec<(u64, &'static str, [f32; 2])>,
    next: usize,
    loop_state: Option<LoopState>,
}

#[derive(Default)]
pub struct BossDeaths {
    armed: HashSet<(ServerUnitId, u32)>,
    runs: Vec<Run>,
    baal_died: bool,
    pending_tyrael_wings: Option<[f32; 2]>,
}

impl BossDeaths {
    /// Stops all active boss-death looping voices and clears scheduled runs (called on act change).
    pub fn stop_all_loops(&mut self, sounds: &mut crate::item_sounds::ItemSounds) {
        for run in &mut self.runs {
            if let Some(lp) = &mut run.loop_state
                && let Some((voice, ..)) = lp.voice.take()
            {
                sounds.stop_voice(voice);
            }
        }
        self.runs.clear();
        self.baal_died = false;
        self.pending_tyrael_wings = None;
    }

    /// Returns `(unit, spawn, kind)` on the first confirmed DEATH transition of a matching boss spawn.
    /// Already-dead corpses sent via `Assign` never trigger.
    /// Also arms Tyrael's wing descent sound cue when `tyrael3` (class 521) spawns after a live Baal death.
    pub fn died(
        &mut self,
        monsters: &MonsterRegistry,
        event: &WorldEvent,
    ) -> Option<(ServerUnitId, u32, BossEventKind)> {
        if let WorldEvent::ActLoaded { .. } = event {
            self.armed.clear();
            self.baal_died = false;
            self.pending_tyrael_wings = None;
            return None;
        }
        let WorldEvent::Monster(packet) = event else { return None };
        if let MonsterPacket::Assign(assign) = packet {
            if self.baal_died {
                let is_tyrael3 = assign.class.0 == 521
                    || monsters
                        .get(assign.id)
                        .and_then(|u| u.class.id.as_deref())
                        .is_some_and(|id| id.eq_ignore_ascii_case("tyrael3"));
                if is_tyrael3 {
                    self.baal_died = false;
                    self.pending_tyrael_wings = Some([f32::from(assign.position.x), f32::from(assign.position.y)]);
                }
            }
            return None;
        }
        if matches!(packet, MonsterPacket::Removed { .. }) {
            return None;
        }
        if packet.modes().first() != Some(&mode::DEATH) {
            return None;
        }
        let id = packet.unit_id();
        let unit = monsters.get(id)?;
        let mid = unit.class.id.as_deref()?;
        let superunique_key = match &unit.instance {
            MonsterInstance::Special { superunique, .. } => superunique.as_ref().and_then(|su| su.key.as_deref()),
            _ => None,
        };
        let kind = classify_boss(mid, superunique_key)?;
        if self.armed.insert((id, unit.spawn)) {
            if kind == BossEventKind::Baal {
                self.baal_died = true;
            }
            Some((id, unit.spawn, kind))
        } else {
            None
        }
    }

    /// Starts the boss death VFX control (under `world` feature), camera shake, and scheduled audio cues.
    pub fn start(
        &mut self,
        monsters: &MonsterRegistry,
        id: ServerUnitId,
        kind: BossEventKind,
        now_ms: u64,
    ) {
        let Some(unit) = monsters.get(id) else { return };
        let pos = [f32::from(unit.position.x), f32::from(unit.position.y)];

        if kind == BossEventKind::Shenk {
            // Request the Act V Shenk quest completion music stinger (`music_quest_shenk`, SuperUnique id 42).
            let _ = d2r_audio::music::superunique_killed(42);
        }
        if kind == BossEventKind::Izual {
            // HD death particles already play from `izual/death` `combined.timelines`; schedule bounded mist loop.
            self.runs.push(Run {
                pos,
                cues: Vec::new(),
                next: 0,
                loop_state: Some(LoopState {
                    sound: "izual_mist_loop",
                    from_ms: now_ms + 10 * FRAME_MS,
                    until_ms: now_ms + 180 * FRAME_MS,
                    voice: None,
                    done: false,
                }),
            });
            return;
        }

        #[cfg(feature = "world")]
        {
            use d2r_render::map_particles::castapi::boss_deaths as fx;
            let fx_kind = match kind {
                BossEventKind::BloodRaven => fx::BossDeathKind::BloodRaven,
                BossEventKind::Duriel => fx::BossDeathKind::Duriel,
                BossEventKind::Mephisto => fx::BossDeathKind::Mephisto,
                BossEventKind::Baal => fx::BossDeathKind::Baal,
                BossEventKind::Shenk => fx::BossDeathKind::Shenk,
                BossEventKind::Izual => return,
            };
            let seed = fx::seed_for(id.0);
            fx::push_death(fx::BossDeath { kind: fx_kind, monster: id.0, seed });
            let sched = fx::schedule(fx_kind, seed);
            let mut cues: Vec<(u64, &'static str, [f32; 2])> = sched
                .cues
                .into_iter()
                .map(|c| (now_ms + u64::from(c.frame) * FRAME_MS, c.sound, c.offset))
                .collect();
            cues.sort_by_key(|c| c.0);
            let loop_state = sched.loop_cue.map(|lp| LoopState {
                sound: lp.sound,
                from_ms: now_ms + u64::from(lp.start_frame) * FRAME_MS,
                until_ms: now_ms + u64::from(lp.end_frame) * FRAME_MS,
                voice: None,
                done: false,
            });
            match kind {
                BossEventKind::Duriel => {
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(d2r_render::camera::shake::DURIEL_DEATH, DURIEL_SHAKE_DELAY_MS);
                }
                BossEventKind::Baal => {
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(d2r_render::camera::shake::WORLDSTONE, BAAL_SHAKE_DELAY_MS);
                }
                _ => {}
            }
            self.runs.push(Run { pos, cues, next: 0, loop_state });
        }
        #[cfg(not(feature = "world"))]
        let _ = (pos, now_ms);
    }

    /// Advances due boss death audio cues and bounded loop voices each frame.
    pub fn tick(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        listener: Option<Position>,
        now_ms: u64,
    ) {
        if let Some(pos) = self.pending_tyrael_wings.take() {
            self.runs.push(Run {
                pos,
                cues: vec![
                    (now_ms, "npc_tyrael_wings_hd2", [0.0; 2]),
                    (now_ms + 2_800, "npc_tyrael_wings_hd2", [0.0; 2]),
                ],
                next: 0,
                loop_state: None,
            });
        }
        if self.runs.is_empty() {
            return;
        }
        let listener = listener.map(|p| [f32::from(p.x), f32::from(p.y)]);
        for run in &mut self.runs {
            let at = |o: [f32; 2]| [run.pos[0] + o[0], run.pos[1] + o[1]];
            while run.next < run.cues.len() && run.cues[run.next].0 <= now_ms {
                let (_, sound, offset) = run.cues[run.next];
                run.next += 1;
                if let Some(l) = listener {
                    sounds.play_at(sound, at(offset), l);
                }
            }
            if let Some(lp) = &mut run.loop_state
                && !lp.done
                && now_ms >= lp.from_ms
            {
                if now_ms >= lp.until_ms {
                    if let Some((voice, ..)) = lp.voice.take() {
                        sounds.stop_voice(voice);
                    }
                    lp.done = true;
                } else if let Some(l) = listener {
                    match &lp.voice {
                        None => lp.voice = sounds.play_loop_at(lp.sound, run.pos, l),
                        Some((voice, member, path)) => {
                            if !sounds.place_voice(*voice, member, path, run.pos, l) {
                                lp.voice = None;
                            }
                        }
                    }
                }
            }
        }
        self.runs.retain(|r| r.next < r.cues.len() || r.loop_state.as_ref().is_some_and(|lp| !lp.done));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_supported_bosses_and_filters_shenk_superunique() {
        assert_eq!(classify_boss("bloodraven", None), Some(BossEventKind::BloodRaven));
        assert_eq!(classify_boss("duriel", None), Some(BossEventKind::Duriel));
        assert_eq!(classify_boss("mephisto", None), Some(BossEventKind::Mephisto));
        assert_eq!(classify_boss("baalcrab", None), Some(BossEventKind::Baal));
        assert_eq!(classify_boss("uberbaal", None), Some(BossEventKind::Baal));
        assert_eq!(classify_boss("izual", None), Some(BossEventKind::Izual));
        assert_eq!(classify_boss("uberizual", None), Some(BossEventKind::Izual));
        assert_eq!(classify_boss("overseer1", Some("Siege Boss")), Some(BossEventKind::Shenk));
        // Generic Act V overseers must not trigger Shenk's siege bombardment.
        assert_eq!(classify_boss("overseer1", None), None);
        assert_eq!(classify_boss("overseer1", Some("Eldritch")), None);
        assert_eq!(classify_boss("andariel", None), None);
        assert_eq!(classify_boss("diablo", None), None);
    }

    #[test]
    fn shenk_death_requests_music_stinger() {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket};
        let mut reg = MonsterRegistry::new(None);
        let id = ServerUnitId(901);
        reg.apply(&MonsterPacket::Assign(MonsterAssign {
            id,
            class: MonsterClassId(479),
            position: Position { x: 120, y: 120 },
            life: Life128(128),
            bits: Vec::new(),
        }));
        let _ = d2r_audio::music::take_stinger_requests();
        let mut bd = BossDeaths::default();
        bd.start(&reg, id, BossEventKind::Shenk, 1000);
        let stingers: Vec<&str> = d2r_audio::music::take_stinger_requests().into_iter().map(|s| s.event).collect();
        assert_eq!(stingers, vec!["shenk"]);
    }

    #[test]
    fn tyrael3_arrival_after_baal_death_arms_wing_sound_once() {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket};
        let reg = MonsterRegistry::new(None);
        let tyrael_id = ServerUnitId(5210);
        let mut bd = BossDeaths::default();
        let tyrael_assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: tyrael_id,
            class: MonsterClassId(521),
            position: Position { x: 195, y: 195 },
            life: Life128(128),
            bits: Vec::new(),
        }));
        // Spawning tyrael3 before Baal dies must not arm arrival wing sound.
        assert_eq!(bd.died(&reg, &tyrael_assign), None);
        assert!(bd.pending_tyrael_wings.is_none());

        // After a confirmed live Baal death, tyrael3 Assign arms the wing descent cue once.
        bd.baal_died = true;
        assert_eq!(bd.died(&reg, &tyrael_assign), None);
        assert_eq!(bd.pending_tyrael_wings, Some([195.0, 195.0]));
        assert!(!bd.baal_died);

        // A second Assign does not re-arm the arrival cue.
        bd.pending_tyrael_wings = None;
        assert_eq!(bd.died(&reg, &tyrael_assign), None);
        assert!(bd.pending_tyrael_wings.is_none());
    }
}
