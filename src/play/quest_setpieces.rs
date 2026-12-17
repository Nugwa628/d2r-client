//! Act I-V scripted quest setpiece orchestration in connected gameplay.
//!
//! Strictly grounded in installed D2R 3.4 game data (`objects.txt`, `missiles.txt`, `sounds.txt`,
//! `vis_event_map.json`, `combined.timelines`) and 1.14d gameplay packets (`S2C 0x0E`, `0x51`,
//! `0x53`, `0x89`, `0x28`/`0x29`/`0x5E`, monster death/cast events):
//! - Act I: Cairn Stones lightning storm (`0x89` event 1, single `cairn_success` + storm thunder),
//!   Den of Evil darkness (`VisEvent::DenOfEvil`) and clear light shaft (`0x89` event 0,
//!   `FX_light_beams_missiles.particles` + `quest_raiders_light_shaft`), Burning Tristram
//!   (level 38) Deckard Cain gibbet (`objects.txt` 26, `mode == 0`) proximity cry
//!   (`cain_act1_help` -> `cain_act1_help_hd`, `act1\cain\cain_help3.flac`, localized subtitle
//!   `DeckardCain` / `cain_help3`).
//! - Act II: Tainted Sun solar eclipse lighting (`0x53` `eclipse` -> `VisEvent::TaintedSun`),
//!   Claw Viper Altar burst (`0x89` event 6, `quest_tainted_sun_flash_1` + bounded
//!   `quest_tainted_sun_ball_1`), Horadric Staff orifice beam (`0x89` event 3, `music_quest_horadric`
//!   stinger, `HORADRIC_STAFF` shake at 6000 ms, bounded `quest_horadric_staff_spin`,
//!   `monster_lightning_1`, `quest_horadric_staff_light`).
//! - Act III: Compelling Orb smash (`music_quest_compelling` stinger on monster `compellingorb`
//!   death or object 404 mode 1/2).
//! - Act IV: Hellforge anvil smash (`0x89` event 14, `music_quest_forge` stinger, `HELLFORGE` shake,
//!   Soulstone shard + rising soul bursts, `quest_hellforge_smash` / `quest_radament_holybolt_1` /
//!   `quest_hellforge_flash_1` / `quest_hellforge_soul_1`), Chaos Sanctuary Diablo spawn (`0x89`
//!   event 12, `VisEvent::DiabloAppeared` crimson lighting, `DIABLO_APPEARS` shake,
//!   `monster_diablo_taunt_1`).
//! - Act V: Anya ice prison thaw (`0x89` event 16, `ANYA_CENTER` shake, `anya icemagic`/`anyasteam1`
//!   burst, `quest_anyasteam` + `sorceress_glacialspike_1` + bounded `quest_anyaicevent`), Arreat
//!   Summit Worldstone shake (`0x89` event 19, `WORLDSTONE` shake, `vfx_ancientbarb_ancientCore`,
//!   `quest_ancients_statue` + bounded `quest_ancients_cloud`), Baal's Throne wave spawn impact cue
//!   (`baal_summonflash` on skill 286 `Baal Monster Spawn`).
//!
//! Off switch: `D2R_QUEST_SETPIECES=0`.

use std::collections::{HashMap, HashSet};

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{MonsterPacket, mode};
use d2_gs::quest_record::QuestRecord;
use d2_gs::skill_casts::CastPacket;

use crate::monsters::MonsterRegistry;
use crate::wire::quest_events::{Environment, QuestEvent};

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_QUEST_SETPIECES").map_or(true, |v| v.trim() != "0"))
}

const LEVEL_DEN_OF_EVIL: u16 = 8;
const LEVEL_TRISTRAM: u16 = 38;
const LEVEL_CHAOS_SANCTUARY: u16 = 108;
const DEN_QUEST_INDEX: u8 = 1;
const OBJECT_CAIN_GIBBET: u16 = 26;
const OBJECT_COMPELLING_ORB: u16 = 404;
const OBJECT_ANCIENTS_ALTAR: u16 = 546;
const SKILL_BAAL_MONSTER_SPAWN: u32 = 286;
/// Installed `sounds.txt` row (`*Index` 3671 -> `cain_act1_help_hd`, `act1\cain\cain_help3.flac`).
pub const CAIN_GIBBET_CRY_SOUND: &str = "cain_act1_help";
/// Installed `vo.json` subtitle key (`cain_help3` -> "Help!").
pub const CAIN_GIBBET_CRY_VO_KEY: &str = "cain_help3";
/// Installed `npcs.json` speaker key (`DeckardCain` -> "Deckard Cain").
const CAIN_GIBBET_SPEAKER_KEY: &str = "DeckardCain";
/// Classic 1.14d client proximity distance for object 26 (Gibbet): `0x14` = 20 subtiles.
pub const CAIN_GIBBET_CRY_RANGE_SUBTILES: f32 = 20.0;
/// Natural repeat interval while lingering near the closed gibbet in Tristram.
pub const CAIN_GIBBET_CRY_COOLDOWN_MS: u64 = 12_000;
/// Horadric Staff orifice camera shake delay: `missiles.txt` 338 `horadricstaff` Range 440 counts down
/// to client frame 150 (`(440 - 150) * 40 ms = 11600 ms`), shaking through the tomb wall opening (~14.4-15.2 s).
#[cfg(feature = "world")]
const HORADRIC_STAFF_SHAKE_DELAY_MS: u32 = (440 - 150) * 40;
/// `horadriclight` (`missiles.txt` 340, Range 225) onset: `(440 - 225) * 40 ms = 8600 ms`.
const HORADRIC_STAFF_LIGHT_DELAY_MS: u64 = (440 - 225) * 40;
/// `horadriclightning` (`missiles.txt` 339) onset: classic frame 165 remaining (`(440 - 165) * 40 ms = 11000 ms`).
const HORADRIC_STAFF_LIGHTNING_DELAY_MS: u64 = (440 - 165) * 40;
/// Bounded `quest_horadric_staff_spin` loop span until the tomb wall cracks open.
const HORADRIC_STAFF_SPIN_DURATION_MS: u64 = 15_200;
/// Cairn Stones lightning storm opening delay (`missiles.txt` 288 `Param1`/`CltParam1` = 40 frames at 25 Hz = 1600 ms):
/// `cairn_success` rings over the glowing stones first; at 1600 ms the lightning storm begins and stone loops fade out.
const CAIRN_STORM_OPEN_DELAY_MS: u64 = 40 * 40;
/// Diablo spawn taunt delay: `missiles.txt` 372 `diablo appears` (`Range = 300` at 25 Hz) plays
/// `monster_diablo_taunt_1` non-positionally at client frame 50 remaining (`(300 - 50) * 40 ms = 10000 ms`),
/// after the 5th-seal earthquake while Diablo has not yet materialized at the Chaos Sanctuary star (~16 s).
pub const DIABLO_APPEARS_TAUNT_DELAY_MS: u64 = (300 - 50) * 40;
/// Installed `monsters.json` speaker key for Diablo's pre-spawn taunt subtitle.
const DIABLO_SPEAKER_KEY: &str = "Diablo";

struct ScheduledCue {
    at_ms: u64,
    sound: &'static str,
    pos: Option<[f32; 2]>,
}

struct BoundedLoop {
    sound: &'static str,
    pos: Option<[f32; 2]>,
    from_ms: u64,
    until_ms: u64,
    voice: Option<(u64, String, String)>,
    done: bool,
}

#[derive(Clone, Copy, Debug)]
struct CainGibbetState {
    guid: u32,
    pos: [f32; 2],
    mode: u32,
    last_cry_ms: Option<u64>,
}

#[derive(Default)]
pub struct QuestSetpieces {
    last_event_serial: u64,
    cues: Vec<ScheduledCue>,
    loops: Vec<BoundedLoop>,
    /// Tracked `CompellingOrb` (objects.txt 404) GUIDs in the current act.
    compelling_orb_guids: HashSet<u32>,
    /// Tracked Burning Tristram `Gibbet` (objects.txt 26) for Cain's proximity help cry.
    cain_gibbet: Option<CainGibbetState>,
    /// Last known server subtile positions of quest objects keyed by objects.txt class id.
    object_positions: HashMap<u16, [f32; 2]>,
    compelling_stinger_fired: bool,
    den_cleared: bool,
    eclipse_seen: bool,
    tainted_sun_vis: bool,
    den_of_evil_vis: bool,
    diablo_appeared_vis: bool,
    /// Scheduled timestamp (`now_ms + 1600`) to silence `cairn_stone_1..5` mode-2 loops when the lightning storm starts.
    cairn_stones_silence_at_ms: Option<u64>,
}

impl QuestSetpieces {
    /// Stops all active bounded looping voices and clears scheduled cues and act-scoped state.
    pub fn reset_act(&mut self, sounds: &mut crate::item_sounds::ItemSounds) {
        for lp in &mut self.loops {
            if let Some((voice, ..)) = lp.voice.take() {
                sounds.stop_voice(voice);
            }
        }
        self.loops.clear();
        self.cues.clear();
        self.compelling_orb_guids.clear();
        self.cain_gibbet = None;
        self.object_positions.clear();
        self.eclipse_seen = false;
        self.tainted_sun_vis = false;
        self.den_of_evil_vis = false;
        self.diablo_appeared_vis = false;
        self.cairn_stones_silence_at_ms = None;
        #[cfg(feature = "world")]
        d2r_render::world_host::vis_event::clear_live();
    }

    /// Observe live `WorldEvent` packets (object spawns/mode updates, monster deaths, Baal wave casts).
    pub fn on_world_event(
        &mut self,
        event: &WorldEvent,
        monsters: &MonsterRegistry,
        sounds: &mut crate::item_sounds::ItemSounds,
        now_ms: u64,
    ) {
        if !on() {
            return;
        }
        match event {
            WorldEvent::ActLoaded { .. } => {
                self.reset_act(sounds);
            }
            WorldEvent::Object(assign) => {
                let pos = [f32::from(assign.position.x), f32::from(assign.position.y)];
                self.object_positions.insert(assign.class, pos);
                if assign.class == OBJECT_COMPELLING_ORB {
                    self.compelling_orb_guids.insert(assign.guid);
                } else if assign.class == OBJECT_CAIN_GIBBET {
                    let prev_cry = self
                        .cain_gibbet
                        .filter(|g| g.guid == assign.guid)
                        .and_then(|g| g.last_cry_ms);
                    self.cain_gibbet = Some(CainGibbetState {
                        guid: assign.guid,
                        pos,
                        mode: u32::from(assign.mode),
                        last_cry_ms: prev_cry,
                    });
                }
            }
            WorldEvent::Cast(CastPacket::ObjectState { unit_type: 2, unit_id, anim_mode, .. }) => {
                if self.compelling_orb_guids.contains(unit_id) && matches!(anim_mode, 1 | 2) {
                    self.trigger_compelling_stinger();
                }
                if let Some(gibbet) = self.cain_gibbet.as_mut()
                    && gibbet.guid == *unit_id
                {
                    gibbet.mode = *anim_mode;
                }
            }
            WorldEvent::Cast(CastPacket::AtPoint { unit_type: 1, skill, x, y, .. }) if *skill == SKILL_BAAL_MONSTER_SPAWN => {
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + 700,
                    sound: "baal_summonflash",
                    pos: Some([f32::from(*x), f32::from(*y)]),
                });
            }
            WorldEvent::Cast(CastPacket::OnUnit { unit_type: 1, unit_id, skill, .. }) if u32::from(*skill) == SKILL_BAAL_MONSTER_SPAWN => {
                let pos = monsters
                    .get(d2_gs::monsters::ServerUnitId(*unit_id))
                    .map(|u| [f32::from(u.position.x), f32::from(u.position.y)]);
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + 700,
                    sound: "baal_summonflash",
                    pos,
                });
            }
            WorldEvent::Monster(packet)
                if !matches!(packet, MonsterPacket::Assign(_) | MonsterPacket::Removed { .. })
                    && packet.modes().first() == Some(&mode::DEATH) =>
            {
                let Some(unit) = monsters.get(packet.unit_id()) else { return };
                let mid = unit.class.id.as_deref().unwrap_or("");
                if unit.class.class.0 == 366 || mid.eq_ignore_ascii_case("compellingorb") {
                    self.trigger_compelling_stinger();
                } else if unit.class.class.0 == 243 || mid.eq_ignore_ascii_case("diablo") {
                    self.set_diablo_appeared_vis(false);
                }
            }
            _ => {}
        }
    }

    /// Process a newly received `S2C 0x89` `QuestEvent` once per serial.
    pub fn on_quest_event(
        &mut self,
        last_event: Option<(u64, QuestEvent)>,
        sounds: &mut crate::item_sounds::ItemSounds,
        now_ms: u64,
    ) {
        if !on() {
            return;
        }
        let Some((serial, ev)) = last_event else { return };
        if serial == self.last_event_serial {
            return;
        }
        self.last_event_serial = serial;

        match ev {
            QuestEvent::DenOfEvilLightReset => {
                self.den_cleared = true;
                self.set_den_of_evil_vis(false);
                #[cfg(feature = "world")]
                d2r_render::world_host::object_fx::trigger_den_of_evil_light();
                sounds.play_resolved("quest_raiders_light_shaft");
            }
            QuestEvent::CairnStonesPortal => {
                #[cfg(feature = "world")]
                d2r_render::world_host::object_fx::trigger_cairn_stones_portal();
                sounds.play_resolved("cairn_success");
                self.cairn_stones_silence_at_ms = Some(now_ms + CAIRN_STORM_OPEN_DELAY_MS);
                let pos = self.object_positions.get(&17).copied();
                // Active storm window: `1600 ms .. 10400 ms` (`missiles.txt` 288 `Range = 300`, `Param1 = 40`).
                for i in 0..16u64 {
                    self.cues.push(ScheduledCue {
                        at_ms: now_ms + CAIRN_STORM_OPEN_DELAY_MS + i * 550,
                        sound: "amazon_lightning_1",
                        pos,
                    });
                }
            }
            QuestEvent::PlaceHoradricStaff => {
                #[cfg(feature = "world")]
                {
                    d2r_render::world_host::object_fx::trigger_horadric_staff();
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(
                        d2r_render::camera::shake::HORADRIC_STAFF,
                        HORADRIC_STAFF_SHAKE_DELAY_MS,
                    );
                }
                let _ = d2r_audio::music::quest_fx(3);
                let pos = self.object_positions.get(&152).copied();
                self.loops.push(BoundedLoop {
                    sound: "quest_horadric_staff_spin",
                    pos,
                    from_ms: now_ms,
                    until_ms: now_ms + HORADRIC_STAFF_SPIN_DURATION_MS,
                    voice: None,
                    done: false,
                });
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + HORADRIC_STAFF_LIGHT_DELAY_MS,
                    sound: "quest_horadric_staff_light",
                    pos,
                });
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + HORADRIC_STAFF_LIGHTNING_DELAY_MS,
                    sound: "monster_lightning_1",
                    pos,
                });
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + 13_500,
                    sound: "monster_lightning_1",
                    pos,
                });
            }
            QuestEvent::RestoreTaintedSun => {
                self.set_tainted_sun_vis(false, false);
                #[cfg(feature = "world")]
                d2r_render::world_host::object_fx::trigger_tainted_sun();
                let pos = self.object_positions.get(&149).copied();
                sounds.play_resolved("quest_tainted_sun_flash_1");
                self.loops.push(BoundedLoop {
                    sound: "quest_tainted_sun_ball_1",
                    pos,
                    from_ms: now_ms + 200,
                    until_ms: now_ms + 5000,
                    voice: None,
                    done: false,
                });
            }
            QuestEvent::DiabloSpawn => {
                self.set_diablo_appeared_vis(true);
                self.cues.push(ScheduledCue {
                    at_ms: now_ms + DIABLO_APPEARS_TAUNT_DELAY_MS,
                    sound: "monster_diablo_taunt_1",
                    pos: None,
                });
                #[cfg(feature = "world")]
                {
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(
                        d2r_render::camera::shake::DIABLO_APPEARS,
                        d2r_render::camera::shake::diablo_appears_delay_ms(),
                    );
                }
            }
            QuestEvent::HoradricForge => {
                #[cfg(feature = "world")]
                {
                    d2r_render::world_host::object_fx::trigger_hellforge_smash();
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(d2r_render::camera::shake::HELLFORGE, 0);
                }
                let _ = d2r_audio::music::quest_fx(14);
                let pos = self.object_positions.get(&376).copied();
                sounds.play_resolved("quest_hellforge_smash");
                // `quest_radament_holybolt_1` is `Loop=1` in `sounds.txt`; play it as a bounded loop so it never leaks.
                self.loops.push(BoundedLoop {
                    sound: "quest_radament_holybolt_1",
                    pos,
                    from_ms: now_ms,
                    until_ms: now_ms + 3000,
                    voice: None,
                    done: false,
                });
                for offset_ms in [400u64, 1000, 1600] {
                    self.cues.push(ScheduledCue { at_ms: now_ms + offset_ms, sound: "quest_hellforge_flash_1", pos });
                }
                for offset_ms in [800u64, 1800, 2800] {
                    self.cues.push(ScheduledCue { at_ms: now_ms + offset_ms, sound: "quest_hellforge_soul_1", pos });
                }
            }
            QuestEvent::FreeAnya => {
                #[cfg(feature = "world")]
                {
                    d2r_render::world_host::object_fx::trigger_free_anya();
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(d2r_render::camera::shake::ANYA_CENTER, 0);
                }
                let pos = self.object_positions.get(&558).copied();
                sounds.play_resolved("quest_anyasteam");
                // `sorceress_glacialspike_1` is `Loop=1` in `sounds.txt`; bound each burst so it stops cleanly.
                for offset_ms in [400u64, 1200] {
                    self.loops.push(BoundedLoop {
                        sound: "sorceress_glacialspike_1",
                        pos,
                        from_ms: now_ms + offset_ms,
                        until_ms: now_ms + offset_ms + 600,
                        voice: None,
                        done: false,
                    });
                }
                self.loops.push(BoundedLoop {
                    sound: "quest_anyaicevent",
                    pos,
                    from_ms: now_ms,
                    until_ms: now_ms + 5000,
                    voice: None,
                    done: false,
                });
            }
            QuestEvent::NihlathakTransformation => {
                sounds.play_resolved("quest_nihlathakdeath");
            }
            QuestEvent::WorldstoneShake => {
                // `S2C 0x89` event 19 fires on Baal's death in Worldstone Chamber as well as Worldstone quakes.
                // Always arm the WORLDSTONE camera shake, but only emit Arreat Summit Ancients VFX/audio when
                // `ancients_altar` (rec 546) is actually present in the current area.
                #[cfg(feature = "world")]
                {
                    d2r_render::camera::shake::viewer::world_shown();
                    d2r_render::camera::shake::viewer::arm(d2r_render::camera::shake::WORLDSTONE, 0);
                }
                if let Some(&pos) = self.object_positions.get(&OBJECT_ANCIENTS_ALTAR) {
                    #[cfg(feature = "world")]
                    d2r_render::world_host::object_fx::trigger_worldstone_shake();
                    sounds.play_resolved("quest_ancients_statue");
                    self.loops.push(BoundedLoop {
                        sound: "quest_ancients_cloud",
                        pos: Some(pos),
                        from_ms: now_ms + 400,
                        until_ms: now_ms + 6000,
                        voice: None,
                        done: false,
                    });
                }
            }
            QuestEvent::NoHandler(18) => {
                // `S2C 0x89` event 18 fires when an Ancient is defeated on Arreat Summit.
                if let Some(&pos) = self.object_positions.get(&OBJECT_ANCIENTS_ALTAR) {
                    #[cfg(feature = "world")]
                    d2r_render::world_host::object_fx::trigger_worldstone_shake();
                    self.loops.push(BoundedLoop {
                        sound: "quest_ancients_cloud",
                        pos: Some(pos),
                        from_ms: now_ms,
                        until_ms: now_ms + 4000,
                        voice: None,
                        done: false,
                    });
                }
            }
            QuestEvent::GameEndCountdown | QuestEvent::NoHandler(_) | QuestEvent::Unknown(_) => {}
        }
    }

    /// Synchronize level/quest visual events (`TaintedSun`, `DenOfEvil`, `DiabloAppeared`) with
    /// confirmed server state (`0x53` `ActTimer`, level id, `0x28`/`0x29`/`0x5E` quest flags).
    pub fn sync_vis_events(
        &mut self,
        level: Option<u16>,
        environment: Option<Environment>,
        picks: Option<&[u8]>,
        game_flags: Option<&QuestRecord>,
        player_record: Option<&QuestRecord>,
    ) {
        if !on() {
            return;
        }
        // Act II Tainted Sun solar eclipse (`S2C 0x53`).
        if let Some(env) = environment {
            let instant = !self.eclipse_seen;
            self.eclipse_seen = true;
            self.set_tainted_sun_vis(env.eclipse, instant);
        }

        // Act I Den of Evil uncleared darkness (`VisEvent::DenOfEvil`).
        let den_dark = level == Some(LEVEL_DEN_OF_EVIL)
            && !self.den_cleared
            && den_quest_uncleared(picks, game_flags, player_record);
        self.set_den_of_evil_vis(den_dark);

        // Act IV DiabloAppeared crimson shift ends if the player leaves Chaos Sanctuary.
        if self.diablo_appeared_vis && level.is_some_and(|l| l != LEVEL_CHAOS_SANCTUARY) {
            self.set_diablo_appeared_vis(false);
        }
    }

    /// Returns `true` once when the Cairn Stones opening delay expires and `cairn_stone_1..5` loops should fade out.
    pub fn take_cairn_stones_silence(&mut self, now_ms: u64) -> bool {
        if self.cairn_stones_silence_at_ms.is_some_and(|at| now_ms >= at) {
            self.cairn_stones_silence_at_ms = None;
            true
        } else {
            false
        }
    }

    /// Advance due scheduled one-shot cues and bounded looping setpiece voices.
    pub fn tick(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        listener: Option<Position>,
        now_ms: u64,
    ) {
        if self.cues.is_empty() && self.loops.is_empty() {
            return;
        }
        let listener_pos = listener.map(|p| [f32::from(p.x), f32::from(p.y)]);

        let mut remaining = Vec::with_capacity(self.cues.len());
        for cue in self.cues.drain(..) {
            if cue.at_ms <= now_ms {
                match (cue.pos, listener_pos) {
                    (Some(at), Some(here)) => sounds.play_at(cue.sound, at, here),
                    _ => sounds.play_resolved(cue.sound),
                }
            } else {
                remaining.push(cue);
            }
        }
        self.cues = remaining;

        for lp in &mut self.loops {
            if lp.done || now_ms < lp.from_ms {
                continue;
            }
            if now_ms >= lp.until_ms {
                if let Some((voice, ..)) = lp.voice.take() {
                    sounds.stop_voice(voice);
                }
                lp.done = true;
            } else if let Some(here) = listener_pos {
                let at = lp.pos.unwrap_or(here);
                match &lp.voice {
                    None => lp.voice = sounds.play_loop_at(lp.sound, at, here),
                    Some((voice, member, path)) => {
                        if !sounds.place_voice(*voice, member, path, at, here) {
                            lp.voice = None;
                        }
                    }
                }
            }
        }
        self.loops.retain(|lp| !lp.done);
    }

    /// Check Deckard Cain's proximity cry in Burning Tristram (level 38) while his gibbet
    /// (`objects.txt` 26) is still closed (`mode == 0`).
    ///
    /// Plays positioned `cain_act1_help` (`sounds.txt` 3671 -> `cain_act1_help_hd`,
    /// `act1\cain\cain_help3.flac`) when `play_audio` is enabled and returns the `vo.json`
    /// subtitle key (`cain_help3`) whenever a cry fires.
    pub fn tick_cain_gibbet_cry(
        &mut self,
        level: Option<u16>,
        listener: Option<Position>,
        sounds: &mut crate::item_sounds::ItemSounds,
        play_audio: bool,
        now_ms: u64,
    ) -> Option<&'static str> {
        if !on() || level != Some(LEVEL_TRISTRAM) {
            return None;
        }
        let gibbet = self.cain_gibbet.as_mut()?;
        if gibbet.mode != 0 {
            return None;
        }
        let listener = listener?;
        let here = [f32::from(listener.x), f32::from(listener.y)];
        let dx = gibbet.pos[0] - here[0];
        let dy = gibbet.pos[1] - here[1];
        if dx * dx + dy * dy > CAIN_GIBBET_CRY_RANGE_SUBTILES * CAIN_GIBBET_CRY_RANGE_SUBTILES {
            return None;
        }
        if gibbet
            .last_cry_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < CAIN_GIBBET_CRY_COOLDOWN_MS)
        {
            return None;
        }
        gibbet.last_cry_ms = Some(now_ms);
        if play_audio {
            sounds.play_at(CAIN_GIBBET_CRY_SOUND, gibbet.pos, here);
        }
        Some(CAIN_GIBBET_CRY_VO_KEY)
    }

    fn trigger_compelling_stinger(&mut self) {
        if !self.compelling_stinger_fired {
            self.compelling_stinger_fired = true;
            let _ = d2r_audio::music::compelling_orb_died(true);
        }
    }

    fn set_tainted_sun_vis(&mut self, active: bool, instant: bool) {
        if self.tainted_sun_vis == active {
            return;
        }
        self.tainted_sun_vis = active;
        #[cfg(feature = "world")]
        {
            use d2r_map::vis_event::VisEvent::TaintedSun;
            if active {
                d2r_render::world_host::vis_event::request_start(TaintedSun, instant);
            } else {
                d2r_render::world_host::vis_event::request_stop(TaintedSun, instant);
            }
        }
        #[cfg(not(feature = "world"))]
        let _ = instant;
    }

    fn set_den_of_evil_vis(&mut self, active: bool) {
        if self.den_of_evil_vis == active {
            return;
        }
        self.den_of_evil_vis = active;
        #[cfg(feature = "world")]
        {
            use d2r_map::vis_event::VisEvent::DenOfEvil;
            if active {
                d2r_render::world_host::vis_event::request_start(DenOfEvil, false);
            } else {
                d2r_render::world_host::vis_event::request_stop(DenOfEvil, false);
            }
        }
    }

    fn set_diablo_appeared_vis(&mut self, active: bool) {
        if self.diablo_appeared_vis == active {
            return;
        }
        self.diablo_appeared_vis = active;
        #[cfg(feature = "world")]
        {
            use d2r_map::vis_event::VisEvent::DiabloAppeared;
            if active {
                d2r_render::world_host::vis_event::request_start(DiabloAppeared, false);
            } else {
                d2r_render::world_host::vis_event::request_stop(DiabloAppeared, false);
            }
        }
    }
}

/// Format Deckard Cain's localized gibbet help subtitle ("Deckard Cain says: Help!") from
/// installed `ui.json`, `npcs.json`, and `vo.json` tables.
pub fn cain_gibbet_subtitle(vo_key: &str) -> Option<String> {
    let strings = crate::wire::strings::ClassicStrings::installed();
    let format = strings.key("DialogSpeakerFormatString");
    let speaker = strings.key(CAIN_GIBBET_SPEAKER_KEY)?;
    cain_gibbet_line(d2_mod::global_hooks(), format, speaker, vo_key, crate::hero_speech::vo_strings().key(vo_key))
}

/// [`cain_gibbet_subtitle`] from explicit texts and hooks: the line goes through the `ui.subtitle` hooks.
fn cain_gibbet_line(
    hooks: &d2_mod::HookRegistry,
    format: Option<&str>,
    speaker: &str,
    vo_key: &str,
    vo_text: Option<&str>,
) -> Option<String> {
    crate::hero_speech::subtitle_line(hooks, format, speaker, Some(vo_key), vo_text)
}

/// Format Diablo's localized pre-spawn taunt subtitle ("Diablo says: Not even death can save you from me…")
/// from installed `ui.json`, `monsters.json`, and `vo.json` tables.
pub fn diablo_taunt_subtitle(vo_key: &str) -> Option<String> {
    let strings = crate::wire::strings::ClassicStrings::installed();
    let speaker = strings.key(DIABLO_SPEAKER_KEY).unwrap_or(DIABLO_SPEAKER_KEY);
    crate::play::taunt_chat::line(speaker, vo_key)
}

/// Whether the Den of Evil (quest index 1) is still uncleared in this game.
pub fn den_quest_uncleared(
    picks: Option<&[u8]>,
    game_flags: Option<&QuestRecord>,
    player_record: Option<&QuestRecord>,
) -> bool {
    // If 0x5E explicitly marks the quest unavailable (0), it is already cleared in this game.
    if let Some(p) = picks
        && p.get(usize::from(DEN_QUEST_INDEX)).copied() == Some(0)
    {
        return false;
    }
    if let Some(g) = game_flags
        && (g.flag(DEN_QUEST_INDEX, 0) == Some(true) || g.flag(DEN_QUEST_INDEX, 13) == Some(true))
    {
        return false;
    }
    if let Some(r) = player_record
        && (r.flag(DEN_QUEST_INDEX, 0) == Some(true) || r.flag(DEN_QUEST_INDEX, 1) == Some(true))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quest_events_schedule_cues_loops_and_stingers_once_per_serial() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let _ = d2r_audio::music::take_stinger_requests();

        // Act II Horadric Staff: stinger + bounded spin loop + lightning/light cues.
        qs.on_quest_event(Some((1, QuestEvent::PlaceHoradricStaff)), &mut sounds, 1000);
        // Re-sending the same serial must be a no-op.
        qs.on_quest_event(Some((1, QuestEvent::PlaceHoradricStaff)), &mut sounds, 1040);
        let stingers: Vec<&str> = d2r_audio::music::take_stinger_requests().into_iter().map(|s| s.event).collect();
        assert_eq!(stingers, vec!["horadric"]);
        assert_eq!(qs.loops.len(), 1);
        assert_eq!(qs.loops[0].sound, "quest_horadric_staff_spin");
        assert_eq!(qs.loops[0].until_ms, 1000 + HORADRIC_STAFF_SPIN_DURATION_MS);
        assert_eq!(qs.cues.len(), 3);
        assert!(qs.cues.iter().any(|c| c.sound == "quest_horadric_staff_light" && c.at_ms == 1000 + HORADRIC_STAFF_LIGHT_DELAY_MS));
        assert!(qs.cues.iter().any(|c| c.sound == "monster_lightning_1" && c.at_ms == 1000 + HORADRIC_STAFF_LIGHTNING_DELAY_MS));

        // Act IV Hellforge: stinger + bounded holybolt loop + flash/soul cues.
        qs.on_quest_event(Some((2, QuestEvent::HoradricForge)), &mut sounds, 2000);
        let stingers: Vec<&str> = d2r_audio::music::take_stinger_requests().into_iter().map(|s| s.event).collect();
        assert_eq!(stingers, vec!["forge"]);
        assert!(qs.loops.iter().any(|l| l.sound == "quest_radament_holybolt_1" && l.until_ms == 5000));
        assert!(qs.cues.iter().any(|c| c.sound == "quest_hellforge_flash_1"));
        assert!(qs.cues.iter().any(|c| c.sound == "quest_hellforge_soul_1"));

        // Act V FreeAnya: bounded icevent + bounded glacialspike loops (never untracked Loop=1 one-shots).
        qs.on_quest_event(Some((3, QuestEvent::FreeAnya)), &mut sounds, 3000);
        assert!(qs.loops.iter().any(|l| l.sound == "quest_anyaicevent"));
        assert_eq!(qs.loops.iter().filter(|l| l.sound == "sorceress_glacialspike_1").count(), 2);
        assert!(!qs.cues.iter().any(|c| c.sound == "sorceress_glacialspike_1"));

        // Act V WorldstoneShake without Ancients Altar (Worldstone Chamber Baal death) must not play Ancients cloud.
        qs.on_quest_event(Some((4, QuestEvent::WorldstoneShake)), &mut sounds, 4000);
        assert!(!qs.loops.iter().any(|l| l.sound == "quest_ancients_cloud"));

        // With Ancients Altar (rec 546) present on Arreat Summit, WorldstoneShake and event 18 schedule Ancients cloud.
        let monsters = MonsterRegistry::new(None);
        qs.on_world_event(
            &WorldEvent::Object(d2_gs::world_objects::ObjectAssign {
                guid: 546,
                class: OBJECT_ANCIENTS_ALTAR,
                position: Position { x: 200, y: 200 },
                mode: 0,
                interact_type: 0,
            }),
            &monsters,
            &mut sounds,
            4100,
        );
        qs.on_quest_event(Some((5, QuestEvent::WorldstoneShake)), &mut sounds, 4200);
        assert!(qs.loops.iter().any(|l| l.sound == "quest_ancients_cloud" && l.from_ms == 4600));
        qs.on_quest_event(Some((6, QuestEvent::NoHandler(18))), &mut sounds, 5000);
        assert!(qs.loops.iter().any(|l| l.sound == "quest_ancients_cloud" && l.from_ms == 5000 && l.until_ms == 9000));
    }

    #[test]
    fn vis_events_track_tainted_sun_den_of_evil_and_diablo_spawn() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let picks = [1u8; 37];

        // Entering uncleared Den of Evil enables DenOfEvil vis; 0x89 event 0 clears it.
        qs.sync_vis_events(Some(LEVEL_DEN_OF_EVIL), None, Some(&picks), None, None);
        assert!(qs.den_of_evil_vis);
        qs.on_quest_event(Some((1, QuestEvent::DenOfEvilLightReset)), &mut sounds, 100);
        assert!(!qs.den_of_evil_vis);
        assert!(qs.den_cleared);

        // Eclipse 0x53 toggles TaintedSun vis on and off.
        qs.sync_vis_events(Some(40), Some(Environment { cycle_index: 2, ticks: 0, eclipse: true }), Some(&picks), None, None);
        assert!(qs.tainted_sun_vis);
        qs.sync_vis_events(Some(40), Some(Environment { cycle_index: 2, ticks: 0, eclipse: false }), Some(&picks), None, None);
        assert!(!qs.tainted_sun_vis);

        // DiabloSpawn turns on DiabloAppeared vis; leaving Chaos Sanctuary turns it off.
        qs.on_quest_event(Some((2, QuestEvent::DiabloSpawn)), &mut sounds, 200);
        assert!(qs.diablo_appeared_vis);
        qs.sync_vis_events(Some(103), None, Some(&picks), None, None);
        assert!(!qs.diablo_appeared_vis);
    }

    #[test]
    fn compelling_orb_object_smash_requests_stinger_once() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let monsters = MonsterRegistry::new(None);
        let _ = d2r_audio::music::take_stinger_requests();

        let assign = WorldEvent::Object(d2_gs::world_objects::ObjectAssign {
            guid: 77,
            class: OBJECT_COMPELLING_ORB,
            position: Position { x: 100, y: 100 },
            mode: 0,
            interact_type: 0,
        });
        qs.on_world_event(&assign, &monsters, &mut sounds, 100);
        let smash = WorldEvent::Cast(CastPacket::ObjectState {
            unit_type: 2,
            unit_id: 77,
            message: 3,
            targetable: false,
            anim_mode: 1,
        });
        qs.on_world_event(&smash, &monsters, &mut sounds, 200);
        qs.on_world_event(&smash, &monsters, &mut sounds, 240);
        let stingers: Vec<&str> = d2r_audio::music::take_stinger_requests().into_iter().map(|s| s.event).collect();
        assert_eq!(stingers, vec!["compelling"]);
    }

    #[test]
    fn cairn_stones_portal_delays_thunder_and_silences_stone_loops_at_storm_onset() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");

        qs.on_quest_event(Some((1, QuestEvent::CairnStonesPortal)), &mut sounds, 5000);
        assert_eq!(qs.cues.len(), 16);
        assert_eq!(qs.cues[0].sound, "amazon_lightning_1");
        assert_eq!(qs.cues[0].at_ms, 5000 + CAIRN_STORM_OPEN_DELAY_MS);
        assert!(!qs.take_cairn_stones_silence(5000));
        assert!(!qs.take_cairn_stones_silence(5000 + CAIRN_STORM_OPEN_DELAY_MS - 1));
        assert!(qs.take_cairn_stones_silence(5000 + CAIRN_STORM_OPEN_DELAY_MS));
        assert!(!qs.take_cairn_stones_silence(5000 + CAIRN_STORM_OPEN_DELAY_MS + 100));
    }

    #[test]
    fn cain_gibbet_cry_gates_on_tristram_proximity_cooldown_and_closed_mode() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let monsters = MonsterRegistry::new(None);

        let assign = WorldEvent::Object(d2_gs::world_objects::ObjectAssign {
            guid: 42,
            class: OBJECT_CAIN_GIBBET,
            position: Position { x: 25130, y: 5140 },
            mode: 0,
            interact_type: 0,
        });
        qs.on_world_event(&assign, &monsters, &mut sounds, 100);

        // Wrong level (Rogue Encampment) or too far (> 20 subtiles) stays silent.
        assert_eq!(qs.tick_cain_gibbet_cry(Some(1), Some(Position { x: 25130, y: 5140 }), &mut sounds, true, 1000), None);
        assert_eq!(qs.tick_cain_gibbet_cry(Some(LEVEL_TRISTRAM), Some(Position { x: 25155, y: 5140 }), &mut sounds, true, 1000), None);
        assert!(sounds.resolved_sounds().is_empty());

        // Entering range in Burning Tristram (level 38) triggers immediately.
        let near = Some(Position { x: 25140, y: 5145 });
        assert_eq!(qs.tick_cain_gibbet_cry(Some(LEVEL_TRISTRAM), near, &mut sounds, true, 2000), Some(CAIN_GIBBET_CRY_VO_KEY));
        assert_eq!(sounds.resolved_sounds(), &[CAIN_GIBBET_CRY_SOUND]);

        // Cooldown prevents frame spam until CAIN_GIBBET_CRY_COOLDOWN_MS elapses.
        assert_eq!(qs.tick_cain_gibbet_cry(Some(LEVEL_TRISTRAM), near, &mut sounds, true, 2000 + CAIN_GIBBET_CRY_COOLDOWN_MS - 1), None);
        assert_eq!(sounds.resolved_sounds().len(), 1);

        // Text-only mode (`play_audio = false`) still emits the subtitle key without starting voice audio.
        assert_eq!(qs.tick_cain_gibbet_cry(Some(LEVEL_TRISTRAM), near, &mut sounds, false, 2000 + CAIN_GIBBET_CRY_COOLDOWN_MS), Some(CAIN_GIBBET_CRY_VO_KEY));
        assert_eq!(sounds.resolved_sounds().len(), 1);

        // Opening the gibbet (`0x0E` mode != 0) stops cries permanently.
        let open = WorldEvent::Cast(CastPacket::ObjectState {
            unit_type: 2,
            unit_id: 42,
            message: 3,
            targetable: false,
            anim_mode: 1,
        });
        qs.on_world_event(&open, &monsters, &mut sounds, 20_000);
        assert_eq!(qs.tick_cain_gibbet_cry(Some(LEVEL_TRISTRAM), near, &mut sounds, true, 50_000), None);
        assert_eq!(sounds.resolved_sounds().len(), 1);
    }

    #[test]
    fn cain_gibbet_subtitle_runs_the_ui_subtitle_hooks() {
        use d2_mod::hooks::UiSubtitle;
        use d2_mod::{HookFlow, HookRegistry, Phase};
        let f = Some("%s says: %s");
        let hooks = HookRegistry::new();
        assert_eq!(
            cain_gibbet_line(&hooks, f, "Deckard Cain", CAIN_GIBBET_CRY_VO_KEY, Some("Help!")).as_deref(),
            Some("Deckard Cain says: Help!")
        );
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            assert_eq!(p.voice_key.as_deref(), Some(CAIN_GIBBET_CRY_VO_KEY));
            assert_eq!(p.speaker.as_deref(), Some("Deckard Cain"));
            p.text = "Deckard Cain says: Over here!".to_owned();
            HookFlow::Continue
        });
        assert_eq!(
            cain_gibbet_line(&hooks, f, "Deckard Cain", CAIN_GIBBET_CRY_VO_KEY, Some("Help!")).as_deref(),
            Some("Deckard Cain says: Over here!")
        );
        let suppress = HookRegistry::new();
        suppress.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            p.suppress = true;
            HookFlow::Continue
        });
        assert_eq!(cain_gibbet_line(&suppress, f, "Deckard Cain", CAIN_GIBBET_CRY_VO_KEY, Some("Help!")), None);
    }

    #[test]
    fn cain_gibbet_cry_installed_assets_resolve_audio_and_subtitle() {
        let files = d2r_assets::gamefiles::require();
        let bank = d2r_audio::tables::Bank::load(&|p| files.read(p).map_err(|e| e.to_string())).expect("sounds bank");
        let resolved = bank.resolve(CAIN_GIBBET_CRY_SOUND).expect("cain_act1_help row");
        let row = &bank.rows[resolved.base];
        assert_eq!(row.sound, "cain_act1_help_hd");
        assert!(row.paths().iter().any(|p| files.read(p).is_ok()), "installed FLAC missing for {:?}", row.paths());

        let mut strings = crate::wire::strings::ClassicStrings::default();
        for f in ["data/local/lng/strings/ui.json", "data/local/lng/strings/npcs.json"] {
            strings.add_table(&files.read(f).expect(f), crate::wire::strings::LANGUAGE).unwrap();
        }
        let mut vo = crate::wire::strings::ClassicStrings::default();
        vo.add_table(&files.read(crate::hero_speech::VO_STRINGS).expect("vo.json"), crate::wire::strings::LANGUAGE).unwrap();
        let line = crate::hero_speech::speech_line(
            strings.key("DialogSpeakerFormatString"),
            strings.key(CAIN_GIBBET_SPEAKER_KEY).expect("DeckardCain"),
            vo.key(CAIN_GIBBET_CRY_VO_KEY),
        );
        assert_eq!(line.as_deref(), Some("Deckard Cain says: Help!"));
    }

    #[test]
    fn diablo_spawn_schedules_taunt_before_spawn_without_double_play() {
        let mut qs = QuestSetpieces::default();
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");

        qs.on_quest_event(Some((1, QuestEvent::DiabloSpawn)), &mut sounds, 5000);
        assert!(qs.diablo_appeared_vis);
        assert!(
            sounds.resolved_sounds().is_empty(),
            "monster_diablo_taunt_1 must wait for the diablo-appears countdown, not fire at seal click"
        );
        assert_eq!(qs.cues.len(), 1);
        assert_eq!(qs.cues[0].sound, "monster_diablo_taunt_1");
        assert_eq!(qs.cues[0].at_ms, 5000 + DIABLO_APPEARS_TAUNT_DELAY_MS);
        assert_eq!(qs.cues[0].pos, None, "Diablo pre-spawn taunt is non-positional");

        qs.tick(&mut sounds, Some(Position { x: 7780, y: 5280 }), 5000 + DIABLO_APPEARS_TAUNT_DELAY_MS - 1);
        assert!(sounds.resolved_sounds().is_empty());

        qs.tick(&mut sounds, Some(Position { x: 7780, y: 5280 }), 5000 + DIABLO_APPEARS_TAUNT_DELAY_MS);
        assert_eq!(sounds.resolved_sounds(), &["monster_diablo_taunt_1"]);
        assert!(qs.cues.is_empty());

        // Standard Act IV Diablo must not double-play on 0xAC / 0x2C taunt.
        assert_eq!(crate::play::monster_sounds::boss_taunt_fallback("diablo"), None);
        assert_eq!(
            crate::play::monster_sounds::boss_taunt_fallback("uberdiablo"),
            Some("monster_diablo_taunt_1")
        );
    }
}
