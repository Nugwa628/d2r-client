//! Connected-client cast missile TravelSound / HitSound, frozen Shatter, and Hurricane loop audio.
//!
//! Bridges the `d2r_render::map_particles::castapi` missile lifecycle/contact/shatter queues
//! (`take_life_events`, `take_hit_events`, `shatter::take_audio_shatters`) and confirmed
//! `states.txt` `144` (`hurricane`, `skills.txt` `250` `prgsound = druid_hurricane`) to `ItemSounds` using
//! strictly CASC `missiles.txt` + `sounds.txt` Redirect HD rows (zero custom gain multipliers).
//!
//! Covers connected Necromancer (`Teeth`, `Corpse Explosion`, `Poison Explosion`, `Bone Spear`, `Poison Nova`,
//! `Bone Spirit`), Druid (`Firestorm`, `Molten Boulder`, `Fissure/Eruption`, `Volcano`, `Armageddon`, `Twister`,
//! `Tornado`, `Shock Wave`, `Hurricane`), P6 frozen shatter (`icebreaksmall`/`medium`/`large` -> `impact_shatter_1`),
//! and all other cast skills whose `missiles.txt` rows specify `TravelSound` / `HitSound`.
//!
//! Off switch: `D2R_CLIENT_CAST_MISSILE_SOUNDS=0`.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::item_sounds::ItemSounds;

pub const ENV: &str = "D2R_CLIENT_CAST_MISSILE_SOUNDS";
pub const MISSILES_TXT: &str = "data/global/excel/missiles.txt";

/// Burst deduplication window per `(skill_id, sound_row)` for multi-ray/fan missiles (Teeth, Poison Nova,
/// Firestorm, Fissure, Twister, Armageddon, etc.).
const BURST_DEDUPE_MS: u64 = 120;
/// Cap on simultaneous active bounded looping missile voices so rapid recasts never leak voices.
const MAX_ACTIVE_LOOPS: usize = 24;
/// Per-unit dedupe window for frozen-death shatter audio (`impact_shatter_1`).
const SHATTER_UNIT_DEDUPE_MS: u64 = 1_000;
/// Global burst dedupe window for simultaneous multi-monster frozen shatters.
const SHATTER_GLOBAL_DEDUPE_MS: u64 = 80;
/// Confirmed Hurricane loop sound row (`skills.txt` `250` `prgsound`).
pub const HURRICANE_LOOP_SOUND: &str = "druid_hurricane";
const HURRICANE_STATE: usize = 144;
const ARMAGEDDON_STATE: usize = 145;

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// Sounds already owned by dedicated higher-precision pipelines (`cast_sounds`, `due_throw_travel`,
/// `take_war_cry_travel`, or confirmed `state 144` `hurricane_active`) that must not double-fire from
/// `LifeEvent` / `HitEvent`.
pub(crate) fn owned_elsewhere(sound: &str) -> bool {
    matches!(
        sound.trim().to_ascii_lowercase().as_str(),
        "" | "weapon_bow_1"
            | "weapon_xbow_1"
            | "weapon_throw_1"
            | "barbarian_circle_1"
            | "druid_hurricane"
    )
}

/// Whether `states.txt` row `144` is still named `hurricane`; a repurposed row must not play the loop.
pub(crate) fn states_txt_row_is_hurricane(bytes: &[u8]) -> bool {
    states_txt_row_is(bytes, HURRICANE_STATE, "hurricane")
}

fn states_txt_row_is(bytes: &[u8], id: usize, name: &str) -> bool {
    let t = d2r_audio::tables::Tsv::parse(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    let row = if t.has("*ID") {
        t.rows.iter().find(|r| t.get(r, "*ID").parse() == Ok(id))
    } else {
        t.rows.get(id)
    };
    row.is_some_and(|r| t.get(r, "state").eq_ignore_ascii_case(name))
}

/// Which of the Druid states `[hurricane 144, armageddon 145]` the `states.txt` bytes still name.
pub(crate) fn druid_states_in(bytes: &[u8]) -> [bool; 2] {
    [states_txt_row_is_hurricane(bytes), states_txt_row_is(bytes, ARMAGEDDON_STATE, "armageddon")]
}

fn druid_states() -> [bool; 2] {
    use d2r_assets::item_catalog::CatalogFiles;
    static RETAIL: OnceLock<[bool; 2]> = OnceLock::new();
    // Not cached until the game files are open, so an early call cannot pin the answer.
    let Some(files) = d2r_assets::gamefiles::active() else {
        return [true; 2];
    };
    *RETAIL.get_or_init(|| {
        let path = crate::wire::state_cues::STATES_TXT;
        match CatalogFiles::read(files, path) {
            Ok(bytes) => druid_states_in(&bytes),
            Err(e) => {
                eprintln!("cast missile sounds: assuming retail Druid states ({path}: {e})");
                [true; 2]
            }
        }
    })
}

fn hurricane_state_is_retail() -> bool {
    druid_states()[0]
}

/// Whether state `state` still carries its Druid meaning (true for every other state).
pub(crate) fn druid_state_is_retail(state: u16) -> bool {
    match usize::from(state) {
        HURRICANE_STATE => druid_states()[0],
        ARMAGEDDON_STATE => druid_states()[1],
        _ => true,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CastMissileTables {
    /// lowercase `missiles.txt` `Missile` -> `TravelSound`
    travel: HashMap<String, String>,
    /// lowercase `missiles.txt` `Missile` -> `HitSound`
    hit: HashMap<String, String>,
}

impl CastMissileTables {
    pub fn parse(missiles_bytes: &[u8]) -> Result<Self, String> {
        let mt = d2r_audio::tables::Tsv::parse(missiles_bytes);
        if !mt.has("Missile") {
            return Err(format!("{MISSILES_TXT}: missing Missile column"));
        }
        let has_ts = mt.has("TravelSound");
        let has_hs = mt.has("HitSound");
        let mut travel = HashMap::new();
        let mut hit = HashMap::new();
        for r in &mt.rows {
            let name = mt.get(r, "Missile").trim();
            if name.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if has_ts {
                let ts = mt.get(r, "TravelSound").trim();
                if !ts.is_empty() {
                    travel.insert(lower.clone(), ts.to_owned());
                }
            }
            if has_hs {
                let hs = mt.get(r, "HitSound").trim();
                if !hs.is_empty() {
                    hit.insert(lower, hs.to_owned());
                }
            }
        }
        Ok(Self { travel, hit })
    }

    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static TABLES: OnceLock<Option<CastMissileTables>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        TABLES
            .get_or_init(|| {
                let bytes = match CatalogFiles::read(files, MISSILES_TXT) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("cast missile sounds: silent ({MISSILES_TXT}: {e})");
                        return None;
                    }
                };
                match Self::parse(&bytes) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        eprintln!("cast missile sounds: silent ({e})");
                        None
                    }
                }
            })
            .as_ref()
    }

    pub fn travel(&self, missile: &str) -> Option<&str> {
        self.travel.get(&missile.trim().to_ascii_lowercase()).map(String::as_str)
    }

    pub fn hit(&self, missile: &str) -> Option<&str> {
        self.hit.get(&missile.trim().to_ascii_lowercase()).map(String::as_str)
    }
}

#[derive(Clone, Debug)]
struct PendingCue {
    due_at: Instant,
    skill: u32,
    sound: String,
    emitter: [f32; 2],
    duration: Duration,
}

#[derive(Clone, Debug)]
struct ActiveLoop {
    skill: u32,
    sound: String,
    voice: u64,
    expires: Instant,
}

#[derive(Default)]
pub struct CastMissileSounds {
    pending: Vec<PendingCue>,
    active_loops: Vec<ActiveLoop>,
    recent_burst: HashMap<(u32, String), Instant>,
    recent_shatter_unit: HashMap<u64, Instant>,
    last_shatter_global: Option<Instant>,
    hurricane_voice: Option<u64>,
}

#[cfg(feature = "world")]
#[inline]
fn world_hd_to_subtiles(world: [f32; 3]) -> [f32; 2] {
    [
        world[0] / d2r_game::units::HD_UNITS_PER_SUBTILE,
        world[2] / d2r_game::units::HD_UNITS_PER_SUBTILE,
    ]
}

impl CastMissileSounds {
    /// Stop all active looping voices (including Hurricane) and clear pending schedules (act load / leave).
    pub fn reset_act(&mut self, sounds: &mut ItemSounds) {
        for active in self.active_loops.drain(..) {
            sounds.stop_voice(active.voice);
        }
        if let Some(voice) = self.hurricane_voice.take() {
            sounds.stop_voice(voice);
        }
        self.pending.clear();
        self.recent_burst.clear();
        self.recent_shatter_unit.clear();
        self.last_shatter_global = None;
    }

    /// Sync the confirmed Druid Hurricane (`state 144`) continuous loop (`skills.txt` `250` `prgsound = druid_hurricane`).
    pub fn sync_hurricane(&mut self, sounds: &mut ItemSounds, active: bool) {
        self.sync_hurricane_for(sounds, active, hurricane_state_is_retail());
    }

    pub fn sync_hurricane_for(&mut self, sounds: &mut ItemSounds, active: bool, state_is_hurricane: bool) {
        if !on() {
            if let Some(voice) = self.hurricane_voice.take() {
                sounds.stop_voice(voice);
            }
            return;
        }
        match (active && state_is_hurricane, self.hurricane_voice) {
            (true, None) => {
                self.hurricane_voice = sounds.play_loop(HURRICANE_LOOP_SOUND);
            }
            (false, Some(voice)) => {
                self.hurricane_voice = None;
                sounds.stop_voice(voice);
            }
            _ => {}
        }
    }

    /// Schedule one missile travel or impact sound cue (pure intake helper; plays immediately when `delay_s <= 0`).
    #[allow(clippy::too_many_arguments)]
    pub fn schedule_cue(
        &mut self,
        sounds: &mut ItemSounds,
        listener: Option<[f32; 2]>,
        now: Instant,
        skill: u32,
        sound: &str,
        emitter: [f32; 2],
        delay_s: f32,
        life_s: f32,
    ) {
        if !on() || owned_elsewhere(sound) {
            return;
        }
        let delay = Duration::from_secs_f32(delay_s.clamp(0.0, 12.0));
        let duration = Duration::from_secs_f32(life_s.clamp(0.25, 10.0));
        if delay.is_zero() {
            self.play_one(sounds, listener, now, skill, sound, emitter, duration);
        } else {
            if self.pending.len() >= 512 {
                self.pending.remove(0);
            }
            self.pending.push(PendingCue {
                due_at: now + delay,
                skill,
                sound: sound.to_owned(),
                emitter,
                duration,
            });
        }
    }

    /// Play a deduplicated frozen-death shatter sound (`impact_shatter_1`) for `unit` at `emitter`.
    pub fn play_shatter(
        &mut self,
        sounds: &mut ItemSounds,
        listener: Option<[f32; 2]>,
        now: Instant,
        unit: u64,
        sound: &str,
        emitter: [f32; 2],
    ) {
        if !on() || owned_elsewhere(sound) {
            return;
        }
        if self.recent_shatter_unit.len() > 256 {
            self.recent_shatter_unit.retain(|_, &mut t| now.saturating_duration_since(t) < Duration::from_millis(SHATTER_UNIT_DEDUPE_MS * 2));
        }
        if let Some(&prev) = self.recent_shatter_unit.get(&unit)
            && now.saturating_duration_since(prev) < Duration::from_millis(SHATTER_UNIT_DEDUPE_MS)
        {
            return;
        }
        if let Some(prev) = self.last_shatter_global
            && now.saturating_duration_since(prev) < Duration::from_millis(SHATTER_GLOBAL_DEDUPE_MS)
        {
            return;
        }
        self.recent_shatter_unit.insert(unit, now);
        self.last_shatter_global = Some(now);
        match listener {
            Some(li) => sounds.play_at(sound, emitter, li),
            None => sounds.play_resolved(sound),
        }
    }

    fn play_one(
        &mut self,
        sounds: &mut ItemSounds,
        listener: Option<[f32; 2]>,
        now: Instant,
        skill: u32,
        sound: &str,
        emitter: [f32; 2],
        duration: Duration,
    ) {
        let lower = sound.trim().to_ascii_lowercase();
        if self.recent_burst.len() > 256 {
            self.recent_burst.retain(|_, &mut t| now.saturating_duration_since(t) < Duration::from_millis(BURST_DEDUPE_MS * 4));
        }
        let burst_key = (skill, lower.clone());
        if let Some(&prev) = self.recent_burst.get(&burst_key)
            && now.saturating_duration_since(prev) < Duration::from_millis(BURST_DEDUPE_MS)
        {
            return;
        }
        self.recent_burst.insert(burst_key, now);

        if sounds.is_looped(sound) {
            let new_expires = now + duration;
            if let Some(existing) = self.active_loops.iter_mut().find(|l| l.skill == skill && l.sound == lower) {
                if new_expires > existing.expires {
                    existing.expires = new_expires;
                }
                return;
            }
            if self.active_loops.len() >= MAX_ACTIVE_LOOPS {
                let oldest = self.active_loops.remove(0);
                sounds.stop_voice(oldest.voice);
            }
            let voice = match listener {
                Some(li) => sounds.play_loop_at(sound, emitter, li).map(|(v, _, _)| v),
                None => sounds.play_loop(sound),
            };
            if let Some(voice) = voice {
                self.active_loops.push(ActiveLoop { skill, sound: lower, voice, expires: new_expires });
            }
            return;
        }

        match listener {
            Some(li) => sounds.play_at(sound, emitter, li),
            None => sounds.play_resolved(sound),
        }
    }

    /// Advance pending delayed cues and stop expired bounded looping missile voices.
    pub fn tick_due(&mut self, sounds: &mut ItemSounds, listener: Option<[f32; 2]>, now: Instant) {
        let mut l = 0;
        while l < self.active_loops.len() {
            if now >= self.active_loops[l].expires {
                let expired = self.active_loops.swap_remove(l);
                sounds.stop_voice(expired.voice);
            } else {
                l += 1;
            }
        }
        if self.pending.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].due_at <= now {
                ready.push(self.pending.swap_remove(i));
            } else {
                i += 1;
            }
        }
        for cue in ready {
            self.play_one(sounds, listener, now, cue.skill, &cue.sound, cue.emitter, cue.duration);
        }
    }

    /// Drain frozen shatter cues (and fallback `castapi` missile events only when `audio::host_cast_missiles`
    /// is explicitly disabled via `D2R_HOST_MISSILE_AUDIO=0`) and advance timers.
    ///
    /// In normal `world` connected mode, `audio::host_cast_missiles` on the host mixer is the single
    /// owner of `take_life_events()` / `take_hit_events()` (exact viewer-world 3D listener coordinates +
    /// `missile_ends()` stops), avoiding any dual-drain race between the Play thread and the Window thread. Frozen
    /// shatter cues (`impact_shatter_1`) play 2D via `play_resolved` because `sh.origin` is in viewer-world coordinates
    /// whereas `listener` is in server-subtile coordinates.
    pub fn drain_and_tick(
        &mut self,
        sounds: &mut ItemSounds,
        listener: Option<[f32; 2]>,
        alive: bool,
        hurricane_active: bool,
        now: Instant,
    ) {
        self.sync_hurricane(sounds, alive && hurricane_active);
        if !alive {
            for active in self.active_loops.drain(..) {
                sounds.stop_voice(active.voice);
            }
            self.pending.clear();
        }
        #[cfg(feature = "world")]
        {
            use d2r_render::map_particles::castapi::{
                state::shatter::take_audio_shatters,
                take_hit_events,
                take_life_events,
            };
            let host_owns_missiles = std::env::var("D2R_HOST_MISSILE_AUDIO").map_or(true, |v| v.trim() != "0");
            let shatters = take_audio_shatters();
            let (lives, hits) = if host_owns_missiles {
                (Vec::new(), Vec::new())
            } else {
                (take_life_events(), take_hit_events())
            };
            if on() && alive && (!lives.is_empty() || !hits.is_empty() || !shatters.is_empty()) {
                if let Some(tables) = CastMissileTables::installed() {
                    for ev in lives {
                        if let Some(sound) = tables.travel(&ev.missile) {
                            let emitter = world_hd_to_subtiles(ev.world);
                            self.schedule_cue(sounds, listener, now, ev.skill, sound, emitter, ev.after_cast_s, ev.life_s);
                        }
                    }
                    for ev in hits {
                        let sound = ev
                            .hit_sound
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| tables.hit(&ev.missile));
                        if let Some(sound) = sound {
                            let emitter = world_hd_to_subtiles(ev.world);
                            self.schedule_cue(sounds, listener, now, 0, sound, emitter, ev.after_cast_s, 0.6);
                        }
                    }
                    for sh in shatters {
                        let sound = tables.travel(&sh.missile).unwrap_or("impact_shatter_1");
                        self.play_shatter(sounds, None, now, sh.unit, sound, world_hd_to_subtiles(sh.origin));
                    }
                }
            }
        }
        self.tick_due(sounds, listener, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINI_MISSILES: &[u8] = b"Missile\tTravelSound\tHitSound\n\
teeth\tnecromancer_teeth_1\tpaladin_holybolt_impact_1\n\
bonespear\tnecromancer_bonespear_1\tpaladin_holybolt_impact_1\n\
bonespirit\tnecromancer_bonespirit_1\tpaladin_holybolt_impact_1\n\
poisonnova\tnecromancer_poisonnova\t\n\
poisonexplosioncloud\tobject_poison_loop\t\n\
explodingarrowexp\texplosion_medium_1\t\n\
shockwave\tdruid_shockwave\t\n\
moltenboulder\tdruid_boulderloop\t\n\
moltenboulderexplode\tdruid_boulderexplode_1\t\n\
icebreaksmall\timpact_shatter_1\t\n";

    #[test]
    fn parses_travel_and_hit_columns() {
        let t = CastMissileTables::parse(MINI_MISSILES).expect("parse");
        assert_eq!(t.travel("Teeth"), Some("necromancer_teeth_1"));
        assert_eq!(t.hit("Teeth"), Some("paladin_holybolt_impact_1"));
        assert_eq!(t.travel("bonespear"), Some("necromancer_bonespear_1"));
        assert_eq!(t.travel("bonespirit"), Some("necromancer_bonespirit_1"));
        assert_eq!(t.travel("poisonnova"), Some("necromancer_poisonnova"));
        assert_eq!(t.travel("poisonexplosioncloud"), Some("object_poison_loop"));
        assert_eq!(t.travel("explodingarrowexp"), Some("explosion_medium_1"));
        assert_eq!(t.travel("shockwave"), Some("druid_shockwave"));
        assert_eq!(t.travel("icebreaksmall"), Some("impact_shatter_1"));
    }

    #[test]
    fn burst_dedupe_suppresses_simultaneous_multi_ray_spam() {
        let mut tracker = CastMissileSounds::default();
        let mut sounds = ItemSounds::silent("test");
        let t0 = Instant::now();
        for _ in 0..8 {
            tracker.schedule_cue(&mut sounds, Some([10.0, 10.0]), t0, 67, "necromancer_teeth_1", [12.0, 10.0], 0.0, 1.0);
        }
        assert_eq!(sounds.resolved_sounds(), ["necromancer_teeth_1"]);
        // After burst window passes, next cast plays again.
        let t1 = t0 + Duration::from_millis(BURST_DEDUPE_MS + 10);
        tracker.schedule_cue(&mut sounds, Some([10.0, 10.0]), t1, 67, "necromancer_teeth_1", [12.0, 10.0], 0.0, 1.0);
        assert_eq!(sounds.resolved_sounds(), ["necromancer_teeth_1", "necromancer_teeth_1"]);
    }

    #[test]
    fn delayed_cue_fires_on_due_tick_and_skips_owned_elsewhere() {
        let mut tracker = CastMissileSounds::default();
        let mut sounds = ItemSounds::silent("test");
        let t0 = Instant::now();
        tracker.schedule_cue(&mut sounds, Some([10.0, 10.0]), t0, 243, "druid_shockwave", [11.0, 10.0], 0.2, 1.0);
        tracker.schedule_cue(&mut sounds, Some([10.0, 10.0]), t0, 250, "druid_hurricane", [11.0, 10.0], 0.0, 1.0);
        tracker.schedule_cue(&mut sounds, Some([10.0, 10.0]), t0, 0, "weapon_bow_1", [11.0, 10.0], 0.0, 1.0);
        assert!(sounds.resolved_sounds().is_empty());
        tracker.tick_due(&mut sounds, Some([10.0, 10.0]), t0 + Duration::from_millis(100));
        assert!(sounds.resolved_sounds().is_empty());
        tracker.tick_due(&mut sounds, Some([10.0, 10.0]), t0 + Duration::from_millis(250));
        assert_eq!(sounds.resolved_sounds(), ["druid_shockwave"]);
    }

    #[test]
    fn shatter_dedupes_same_unit_and_hurricane_syncs_cleanly() {
        let mut tracker = CastMissileSounds::default();
        let mut sounds = ItemSounds::silent("test");
        let t0 = Instant::now();
        tracker.play_shatter(&mut sounds, Some([10.0, 10.0]), t0, 42, "impact_shatter_1", [12.0, 12.0]);
        tracker.play_shatter(&mut sounds, Some([10.0, 10.0]), t0 + Duration::from_millis(200), 42, "impact_shatter_1", [12.0, 12.0]);
        tracker.play_shatter(&mut sounds, Some([10.0, 10.0]), t0 + Duration::from_millis(200), 43, "impact_shatter_1", [12.0, 12.0]);
        assert_eq!(sounds.resolved_sounds(), ["impact_shatter_1", "impact_shatter_1"]);

        tracker.sync_hurricane(&mut sounds, true);
        assert_eq!(sounds.resolved_sounds().last().map(String::as_str), Some("druid_hurricane"));
        tracker.reset_act(&mut sounds);
        assert!(tracker.hurricane_voice.is_none());
    }

    fn states_txt(name_144: Option<&str>, id_column: bool, bom: bool) -> Vec<u8> {
        let mut text = String::from(if bom { "\u{feff}" } else { "" });
        text.push_str(if id_column { "state\t*ID\n" } else { "state\n" });
        for id in 0..HURRICANE_STATE + usize::from(name_144.is_some()) {
            let name = match name_144 {
                Some(name) if id == HURRICANE_STATE => name.to_owned(),
                _ => format!("state_{id}"),
            };
            text.push_str(&name);
            if id_column {
                text.push_str(&format!("\t{id}"));
            }
            text.push('\n');
        }
        text.into_bytes()
    }

    #[test]
    fn states_txt_row_144_name_decides_hurricane() {
        for id_column in [false, true] {
            for bom in [false, true] {
                let check = |name| states_txt_row_is_hurricane(&states_txt(name, id_column, bom));
                assert!(check(Some("hurricane")));
                assert!(check(Some(" Hurricane ")));
                assert!(!check(Some("custom_buff")));
                assert!(!check(None));
            }
        }
    }

    #[test]
    fn repurposed_hurricane_state_never_loops_and_stops_an_active_voice() {
        let mut tracker = CastMissileSounds::default();
        let mut sounds = ItemSounds::silent("test");

        tracker.sync_hurricane_for(&mut sounds, true, false);
        assert!(tracker.hurricane_voice.is_none());
        assert!(sounds.resolved_sounds().is_empty());

        tracker.hurricane_voice = Some(7);
        tracker.sync_hurricane_for(&mut sounds, true, false);
        assert!(tracker.hurricane_voice.is_none());
        assert!(sounds.resolved_sounds().is_empty());

        tracker.sync_hurricane_for(&mut sounds, true, true);
        assert_eq!(sounds.resolved_sounds(), [HURRICANE_LOOP_SOUND]);
    }

    #[test]
    fn installed_casc_necro_shatter_druid_missiles_and_hd_pcm_decode() {
        let mut game = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let missiles_bytes = game.read_raw(MISSILES_TXT).expect("installed missiles.txt");
        let tables = CastMissileTables::parse(&missiles_bytes).expect("parse missiles.txt");
        // Verify exact missiles.txt TravelSound / HitSound for Priority 1 (Necro), Priority 2 (P6 Shatter), Priority 3 (Druid).
        let expected_travel = [
            ("teeth", "necromancer_teeth_1"),
            ("bonespear", "necromancer_bonespear_1"),
            ("bonespirit", "necromancer_bonespirit_1"),
            ("poisonnova", "necromancer_poisonnova"),
            ("poisonexplosioncloud", "object_poison_loop"),
            ("explodingarrowexp", "explosion_medium_1"),
            ("firesmall", "object_fire_loop_magic"),
            ("moltenboulderemerge", "druid_bouldereremerge"),
            ("moltenboulder", "druid_boulderloop"),
            ("moltenboulderexplode", "druid_boulderexplode_1"),
            ("moltenboulderfirepath", "object_fire_loop_house"),
            ("erruption crack 1", "sorceress_inferno"),
            ("volcano", "druid_volcano"),
            ("volcano small fire", "andariel_fire_loop"),
            ("twister", "druid_twister"),
            ("tornado", "druid_tornado"),
            ("armageddonexplosion", "druid_meteor_explode_1"),
            ("shockwave", "druid_shockwave"),
            ("icebreaksmall", "impact_shatter_1"),
            ("icebreakmedium", "impact_shatter_1"),
            ("icebreaklarge", "impact_shatter_1"),
        ];
        for (missile, want) in expected_travel {
            assert_eq!(tables.travel(missile), Some(want), "missiles.txt TravelSound for {missile}");
        }
        for (missile, want) in [
            ("teeth", "paladin_holybolt_impact_1"),
            ("bonespear", "paladin_holybolt_impact_1"),
            ("bonespirit", "paladin_holybolt_impact_1"),
            ("twister", "sorceress_blizzard_impact_1"),
            ("tornado", "sorceress_blizzard_impact_1"),
        ] {
            assert_eq!(tables.hit(missile), Some(want), "missiles.txt HitSound for {missile}");
        }

        // Verify every Priority 1/2/3 sounds.txt row resolves through real CASC Redirect HD -> ItemPlayer -> 48 kHz stereo Mixer PCM!
        use std::sync::{Arc, Mutex};
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::mix::Mixer;
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item tables");
        let all_cues = [
            // Priority 1: Necromancer Bone Wall / Bone Prison / Corpse / Bone / Poison
            "skeleton_raise_1",
            "necromancer_bonewall_death",
            "diablo_boneprison_rise",
            "diablo_boneprison_death_1",
            "necromancer_teeth_1",
            "necromancer_bonespear_1",
            "necromancer_bonespirit_1",
            "paladin_holybolt_impact_1",
            "necromancer_corpseexp_1",
            "explosion_medium_1",
            "necromancer_poisonnova",
            "object_poison_loop",
            // Priority 2: P6 Monster/Actor States & Procs
            "impact_poison_1",
            "impact_shatter_1",
            "impact_bluemotize_1",
            "impact_double_1",
            // Priority 3: Druid Elemental / Shapeshift / Spirits
            "druid_firecast_a",
            "druid_firecast_b",
            "druid_windcast",
            "druid_summon",
            "object_fire_loop_magic",
            "druid_bouldereremerge",
            "druid_boulderloop",
            "druid_boulderexplode_1",
            "object_fire_loop_house",
            "druid_volcano",
            "andariel_fire_loop",
            "sorceress_inferno",
            "druid_arcticblast",
            "druid_cyclonearmor",
            "druid_twister",
            "druid_tornado",
            "sorceress_blizzard_impact_1",
            "druid_hurricane",
            "druid_meteor_explode_1",
            "druid_morph",
            "druid_shockwave",
        ];
        for cue in all_cues {
            let played = player.play_at(cue, [4.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
            let (hd_name, vid) = match played {
                Played::Started { voice, member, .. } => (member, voice),
                other => panic!("ord25 cue {cue} did not start cleanly: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..10 {
                let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
                for &s in &pcm {
                    peak = peak.max(s.abs());
                }
            }
            mixer.lock().unwrap().cancel(vid);
            let _ = mixer.lock().unwrap().pull(480);
            assert!(peak > 1e-4, "ord25 cue {cue} -> {hd_name} rendered silent 48 kHz PCM (peak={peak})");
        }
    }

    #[test]
    fn druid_states_are_named_per_row() {
        let table = |hurricane: &str, armageddon: &str| {
            format!("state\t*ID\n{hurricane}\t144\n{armageddon}\t145\n").into_bytes()
        };
        assert_eq!(druid_states_in(&table("hurricane", "armageddon")), [true, true]);
        assert_eq!(druid_states_in(&table("rathmastwin", "queenofbladesstate")), [false, false]);
        assert_eq!(druid_states_in(&table("rathmastwin", "Armageddon")), [false, true]);
    }
}
