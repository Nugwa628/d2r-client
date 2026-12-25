//! Incoming monster impact sounds, MonSounds voices
//! (Attack1/Weapon1, Attack2/Weapon2, HitSound, DeathSound, Skill1..4), and monster skill cast `stsound`
//! (e.g. Fallen Shaman `Resurrect` skill 181 -> `fallenshaman_resurrect_cast`).
//!
//! On entry to mode 0 (DT), 3 (GH) or 13 (KB), play the impact pair selected by hit class
//! and mode at the unit without delay, followed by
//! the monster's `monsounds.txt` HitSound / DeathSound voice (resolved via `monstats.txt` `*hcIdx` -> `MonSound`).
//! Entering Attack1/Attack2 plays `Attack1`/`Weapon1` or `Attack2`/`Weapon2`; entering Skill1..4 plays
//! `Skill1..4` (e.g. resurrected Fallen `Skill1 = fallenshaman_resurrect`, `Skill2 = fallen_warcry_1`).
//! Monster casts (`0x4C`/`0x4D`, `unit_type == 1`) play `skills.txt` `stsound` (e.g. skill 181 `Resurrect` ->
//! `fallenshaman_resurrect_cast`).
//!
//! Server authority: hit class, mode transitions, and monster casts come directly from server packets
//! (`0x67`..`0x6D`, `0x4C`, `0x4D`). `0xAC` initial spawns do not trigger mode-change sounds so walking past
//! existing corpses stays silent.
//!
//! Off switches: `D2R_CLIENT_IMPACT_SOUNDS=0` (impacts), `D2R_CLIENT_MONSTER_VOICES=0` (voices/casts).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use d2_gs::d2gs::WorldEvent;
use d2_gs::monsters::{MonsterPacket, ServerUnitId, mode};
use d2_gs::skill_casts::CastPacket;

pub const ENV: &str = "D2R_CLIENT_IMPACT_SOUNDS";
pub const VOICES_ENV: &str = "D2R_CLIENT_MONSTER_VOICES";
pub const SOUNDS_TXT: &str = d2r_audio::tables::SOUNDS_TXT;
pub const MONSTATS_TXT: &str = "data/global/excel/monstats.txt";
pub const MONSOUNDS_TXT: &str = "data/global/excel/monsounds.txt";
pub const SKILLS_TXT: &str = "data/global/excel/skills.txt";

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// Suppress impact pairs, hit and death voices and scripted death follow-ups while the
/// monster has `invis` (states.txt 146). Retail HD sound behavior remains unverified.
/// Off: `D2R_UNIT_INVIS_SOUND=0`.
pub fn invis_sound_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UNIT_INVIS_SOUND").map_or(true, |v| v.trim() != "0"))
}

/// Whether the monster sound of a unit with forwarded state `flags` entering `mode` is muted (switch `on`).
pub fn invis_muted(flags: Option<u8>, mode: u8, on: bool) -> bool {
    on && flags.is_some_and(|f| f & d2r_render::map_external_units::EXT_STATE_INVIS != 0)
        && matches!(mode, mode::DEATH | mode::GET_HIT | mode::KNOCKBACK)
}

pub fn voices_on() -> bool {
    std::env::var(VOICES_ENV).map_or(true, |v| v.trim() != "0")
}

/// Rollback switch for the single voice owner below.
pub const VOICE_OWNER_ENV: &str = "D2R_CLIENT_MONSTER_VOICE_OWNER";

/// Leave MonSounds voices and cast `stsound` to `monster_sounds` when enabled. It handles
/// delays, previous modes and superunique overrides. Both modules see the same packets, so
/// dispatching here too would double each voice. Keep the hit-class impact pair here.
/// `D2R_CLIENT_MONSTER_VOICE_OWNER=0` restores the previous double dispatch.
fn voices_ceded(owner_rule: bool, move_on: bool) -> bool {
    owner_rule && move_on
}

/// The unit, the hit class and whether it is a death, when `packet` puts a monster into DT, GH or KB with a hit
/// class byte (the packets whose writer carries one).
pub fn impact_of(packet: &MonsterPacket) -> Option<(ServerUnitId, u8, bool)> {
    let entered = *packet.modes().first()?;
    if ![mode::DEATH, mode::GET_HIT, mode::KNOCKBACK].contains(&entered) {
        return None;
    }
    let (id, hit_class) = match *packet {
        MonsterPacket::Move { id, hit_class, .. }
        | MonsterPacket::MoveToTarget { id, hit_class, .. }
        | MonsterPacket::Action { id, hit_class, .. }
        | MonsterPacket::ActionAt { id, hit_class, .. } => (id, hit_class),
        _ => return None,
    };
    Some((id, hit_class, entered == mode::DEATH))
}

/// sounds.txt `*Index` to `Sound` row name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoundNames {
    names: HashMap<u32, String>,
}

impl SoundNames {
    pub fn parse(sounds: &[u8]) -> Result<Self, String> {
        let t = d2r_audio::tables::Tsv::parse(sounds);
        if !t.has("*Index") || !t.has("Sound") {
            return Err(format!("{SOUNDS_TXT}: no *Index / Sound column"));
        }
        let names = t
            .rows
            .iter()
            .filter_map(|r| {
                let name = t.get(r, "Sound").trim();
                let index = u32::try_from(t.int(r, "*Index")).ok()?;
                (!name.is_empty()).then(|| (index, name.to_owned()))
            })
            .collect();
        Ok(Self { names })
    }

    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static NAMES: OnceLock<Option<SoundNames>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        NAMES
            .get_or_init(|| match CatalogFiles::read(files, SOUNDS_TXT).map_err(|e| format!("{SOUNDS_TXT}: {e}")).and_then(|b| Self::parse(&b)) {
                Ok(names) => Some(names),
                Err(e) => {
                    eprintln!("impact sounds: monster impact sounds silent: {e}");
                    None
                }
            })
            .as_ref()
    }

    /// The sounds.txt rows the impact picker gives for `hit_class`, weapon impact first.
    pub fn rows(&self, hit_class: u8, death: bool) -> Vec<&str> {
        d2r_audio::tables::impact_sounds(i64::from(hit_class), death)
            .into_iter()
            .flatten()
            .filter_map(|id| self.names.get(&id).map(String::as_str))
            .collect()
    }
}

/// One parsed `monsounds.txt` row for monster mode voices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonSoundRow {
    pub attack1: Option<String>,
    pub weapon1: Option<String>,
    pub attack2: Option<String>,
    pub weapon2: Option<String>,
    pub hit: Option<String>,
    pub death: Option<String>,
    pub skills: [Option<String>; 4],
}

/// Asset-driven monster voice + monster skill cast table parsed from `monstats.txt`, `monsounds.txt`, and `skills.txt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonSounds {
    /// `monstats.txt` `*hcIdx` -> `monsounds.txt` `Id` (lowercased).
    by_class: HashMap<u16, String>,
    /// `monsounds.txt` `Id` (lowercased) -> row.
    rows: HashMap<String, MonSoundRow>,
    /// `skills.txt` `*Id` -> `stsound` row name.
    skill_stsound: HashMap<u16, String>,
}

impl MonSounds {
    pub fn parse(monstats: &[u8], monsounds: &[u8], skills: &[u8]) -> Result<Self, String> {
        let non_empty = |s: &str| {
            let trimmed = s.trim();
            (!trimmed.is_empty() && trimmed != "0").then(|| trimmed.to_owned())
        };
        let ms = d2r_audio::tables::Tsv::parse(monstats);
        if !ms.has("*hcIdx") || !ms.has("MonSound") {
            return Err(format!("{MONSTATS_TXT}: no *hcIdx / MonSound column"));
        }
        let mut by_class = HashMap::new();
        for r in &ms.rows {
            let sound_id = ms.get(r, "MonSound").trim();
            let Ok(idx) = u16::try_from(ms.int(r, "*hcIdx")) else { continue };
            if !sound_id.is_empty() {
                by_class.insert(idx, sound_id.to_ascii_lowercase());
            }
        }
        let snd = d2r_audio::tables::Tsv::parse(monsounds);
        if !snd.has("Id") || !snd.has("DeathSound") {
            return Err(format!("{MONSOUNDS_TXT}: no Id / DeathSound column"));
        }
        let mut rows = HashMap::new();
        for r in &snd.rows {
            let id = snd.get(r, "Id").trim();
            if id.is_empty() {
                continue;
            }
            rows.insert(
                id.to_ascii_lowercase(),
                MonSoundRow {
                    attack1: non_empty(snd.get(r, "Attack1")),
                    weapon1: non_empty(snd.get(r, "Weapon1")),
                    attack2: non_empty(snd.get(r, "Attack2")),
                    weapon2: non_empty(snd.get(r, "Weapon2")),
                    hit: non_empty(snd.get(r, "HitSound")),
                    death: non_empty(snd.get(r, "DeathSound")),
                    skills: [
                        non_empty(snd.get(r, "Skill1")),
                        non_empty(snd.get(r, "Skill2")),
                        non_empty(snd.get(r, "Skill3")),
                        non_empty(snd.get(r, "Skill4")),
                    ],
                },
            );
        }
        let sk = d2r_audio::tables::Tsv::parse(skills);
        let mut skill_stsound = HashMap::new();
        if sk.has("*Id") && sk.has("stsound") {
            for r in &sk.rows {
                let Ok(id) = u16::try_from(sk.int(r, "*Id")) else { continue };
                if let Some(st) = non_empty(sk.get(r, "stsound")) {
                    skill_stsound.insert(id, st);
                }
            }
        }
        Ok(Self { by_class, rows, skill_stsound })
    }

    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static TABLE: OnceLock<Option<MonSounds>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        TABLE
            .get_or_init(|| {
                let read = |p: &str| CatalogFiles::read(files, p).map_err(|e| format!("{p}: {e}"));
                match (read(MONSTATS_TXT), read(MONSOUNDS_TXT), read(SKILLS_TXT)) {
                    (Ok(ms), Ok(snd), Ok(sk)) => match Self::parse(&ms, &snd, &sk) {
                        Ok(t) => Some(t),
                        Err(e) => {
                            eprintln!("impact sounds: monster voices silent: {e}");
                            None
                        }
                    },
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        eprintln!("impact sounds: monster voices silent: {e}");
                        None
                    }
                }
            })
            .as_ref()
    }

    pub fn row_for_class(&self, class_id: u16) -> Option<&MonSoundRow> {
        let key = self.by_class.get(&class_id)?;
        self.rows.get(key)
    }

    /// Sound row names to play when monster `class_id` enters `entered_mode`.
    pub fn mode_sounds(&self, class_id: u16, entered_mode: u8) -> Vec<&str> {
        let Some(row) = self.row_for_class(class_id) else { return Vec::new() };
        let mut out = Vec::new();
        match entered_mode {
            mode::DEATH => {
                if let Some(s) = &row.death {
                    out.push(s.as_str());
                }
            }
            mode::GET_HIT | mode::KNOCKBACK => {
                if let Some(s) = &row.hit {
                    out.push(s.as_str());
                }
            }
            mode::ATTACK1 => {
                if let Some(s) = &row.attack1 {
                    out.push(s.as_str());
                }
                if let Some(s) = &row.weapon1 {
                    out.push(s.as_str());
                }
            }
            mode::ATTACK2 => {
                if let Some(s) = &row.attack2 {
                    out.push(s.as_str());
                }
                if let Some(s) = &row.weapon2 {
                    out.push(s.as_str());
                }
            }
            mode::SKILL1..=mode::SKILL4 => {
                if let Some(s) = &row.skills[usize::from(entered_mode - mode::SKILL1)] {
                    out.push(s.as_str());
                }
            }
            _ => {}
        }
        out
    }

    pub fn skill_cast_sound(&self, skill_id: u16) -> Option<&str> {
        self.skill_stsound.get(&skill_id).map(String::as_str)
    }
}

/// Per-client deduplication state for monster death voices and cast+skill1 echo suppression.
#[derive(Default)]
struct VoiceState {
    dead_played: HashSet<(u32, u32)>,
    recent_cast: HashMap<(u32, String), Instant>,
}

impl VoiceState {
    fn clear(&mut self) {
        self.dead_played.clear();
        self.recent_cast.clear();
    }

    /// True if this `(unit_id, spawn)` has not yet played a death voice since its last living mode.
    fn note_death(&mut self, unit_id: u32, spawn: u32) -> bool {
        self.dead_played.insert((unit_id, spawn))
    }

    /// A living / resurrection mode clears the death guard so a resurrected monster plays its death voice again.
    fn clear_death(&mut self, unit_id: u32, spawn: u32) {
        self.dead_played.remove(&(unit_id, spawn));
    }

    /// Suppresses duplicate `sound` on the same monster within 250 ms (e.g. `0x4C` Resurrect + `0x69` SKILL1).
    fn admit_recent(&mut self, unit_id: u32, sound: &str, now: Instant) -> bool {
        const WINDOW: Duration = Duration::from_millis(250);
        self.recent_cast.retain(|_, t| now.saturating_duration_since(*t) < WINDOW);
        let key = (unit_id, sound.to_owned());
        if self.recent_cast.get(&key).is_some_and(|t| now.saturating_duration_since(*t) < WINDOW) {
            return false;
        }
        self.recent_cast.insert(key, now);
        true
    }
}

fn voice_state() -> &'static Mutex<VoiceState> {
    static STATE: OnceLock<Mutex<VoiceState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(VoiceState::default()))
}

fn play_3d_or_2d(sounds: &mut crate::item_sounds::ItemSounds, row: &str, emitter: Option<[f32; 2]>, listener: Option<[f32; 2]>) {
    match (emitter, listener) {
        (Some(emitter), Some(listener)) => sounds.play_at(row, emitter, listener),
        _ => sounds.play_resolved(row),
    }
}

fn observe_voices_with(
    sounds: &mut crate::item_sounds::ItemSounds,
    table: &MonSounds,
    state: &mut VoiceState,
    monsters: &crate::monsters::MonsterRegistry,
    listener: Option<[f32; 2]>,
    event: &WorldEvent,
    now: Instant,
) {
    let at = |p: d2_gs::d2gs::Position| [f32::from(p.x), f32::from(p.y)];
    match event {
        WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete => {
            state.clear();
        }
        WorldEvent::Monster(packet) => {
            let Some(&entered) = packet.modes().first() else { return };
            let id = packet.unit_id();
            let Some(u) = monsters.get(id) else { return };
            if entered == mode::DEATH {
                if !state.note_death(u.id.0, u.spawn) {
                    return;
                }
            } else if entered != mode::DEAD {
                state.clear_death(u.id.0, u.spawn);
            }
            if invis_muted(u.state_flags, entered, invis_sound_on()) {
                return;
            }
            let emitter = Some(at(u.position));
            for row in table.mode_sounds(u.class.class.0, entered) {
                if matches!(entered, mode::SKILL1..=mode::SKILL4) && !state.admit_recent(u.id.0, row, now) {
                    continue;
                }
                play_3d_or_2d(sounds, row, emitter, listener);
            }
        }
        WorldEvent::Cast(CastPacket::OnUnit { unit_type: 1, unit_id, skill, .. }) => {
            let Some(row) = table.skill_cast_sound(*skill) else { return };
            if !state.admit_recent(*unit_id, row, now) {
                return;
            }
            let emitter = monsters.get(ServerUnitId(*unit_id)).map(|u| at(u.position));
            play_3d_or_2d(sounds, row, emitter, listener);
        }
        WorldEvent::Cast(CastPacket::AtPoint { unit_type: 1, unit_id, skill, .. }) => {
            let Ok(skill) = u16::try_from(*skill) else { return };
            let Some(row) = table.skill_cast_sound(skill) else { return };
            if !state.admit_recent(*unit_id, row, now) {
                return;
            }
            let emitter = monsters.get(ServerUnitId(*unit_id)).map(|u| at(u.position));
            play_3d_or_2d(sounds, row, emitter, listener);
        }
        _ => {}
    }
}

/// Extract `(unit, hit_class, death)` from either a monster GH/KB/DT mode packet (`0x67`/`0x68`/`0x69`/`0x6B`)
/// or a non-FHR monster `S2C 0x0C` `UnitHit` packet (carrying Crushing Blow / Critical Strike `0x10`, Poison `0x50`,
/// elemental `0x20`/`0x30`/`0x40`, Goo `0xB0`, and weapon hit classes).
pub fn impact_event_of(event: &WorldEvent) -> Option<(ServerUnitId, u8, bool)> {
    match event {
        WorldEvent::Monster(packet) => impact_of(packet),
        WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit {
            unit_type: 1,
            unit_id,
            hit_class,
            life,
            ..
        }) if *hit_class != 0 => Some((ServerUnitId(*unit_id), *hit_class, *life == 0)),
        _ => None,
    }
}

/// 80 ms per-`(unit, hit_class)` dedupe so a blow that emits both `0x0C` `UnitHit` and `0x68`/`0x69` GH/DT
/// plays its `hit_class` impact pair once.
fn allow_impact_play(id: ServerUnitId, hit_class: u8) -> bool {
    static RECENT: OnceLock<Mutex<HashMap<(u32, u8), Instant>>> = OnceLock::new();
    let map = RECENT.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut guard) = map.lock() else { return true };
    let now = Instant::now();
    if guard.len() > 1024 {
        guard.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(2));
    }
    if guard.get(&(id.0, hit_class)).is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_millis(80)) {
        return false;
    }
    guard.insert((id.0, hit_class), now);
    true
}

/// Plays the impact pair (monster mode or `0x0C` `UnitHit`) and MonSounds voice / monster skill cast `stsound`
/// of an event already applied to `monsters`, 3D at the monster with the local player as listener (2D while the
/// player has no position).
pub fn observe(sounds: &mut crate::item_sounds::ItemSounds, monsters: &crate::monsters::MonsterRegistry, listener: Option<d2_gs::d2gs::Position>, event: &WorldEvent) {
    let at = |p: d2_gs::d2gs::Position| [f32::from(p.x), f32::from(p.y)];
    let listener_pt = listener.map(at);
    if let Some((id, hit_class, death)) = impact_event_of(event)
        && on()
        && allow_impact_play(id, hit_class)
        && let Some(names) = SoundNames::installed()
        // The impact pair belongs to the mode change (or its hit class); muted for an invisible monster.
        && !monsters.get(id).is_some_and(|u| invis_muted(u.state_flags, mode::GET_HIT, invis_sound_on()))
    {
        let emitter = monsters.get(id).map(|u| at(u.position));
        for row in names.rows(hit_class, death) {
            play_3d_or_2d(sounds, row, emitter, listener_pt);
        }
    }
    let owner_rule = std::env::var(VOICE_OWNER_ENV).map_or(true, |v| v.trim() != "0");
    if voices_on()
        && !voices_ceded(owner_rule, super::monster_sounds::on())
        && let Some(table) = MonSounds::installed()
        && let Ok(mut state) = voice_state().lock()
    {
        observe_voices_with(sounds, table, &mut state, monsters, listener_pt, event, Instant::now());
    }
}

/// Which branch played a hero GetHit voice
/// (1 0x0D PlayerHit, 2 0x0F knockback, 3 0x0C UnitHit, 4 0x95 vitals drop, then the remote branches).
fn voice_log(branch: u32) {
    if std::env::var("D2R_HERO_VOICE_LOG").is_ok_and(|v| v.trim() == "1") {
        eprintln!("herovoice GetHit voice from branch {branch}");
    }
}

/// Hero GetHit / Death voice kind (`sounds.txt` `<class>_gethit_1` / `<class>_death_1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeroVoice {
    GetHit,
    Death,
}

/// Class voice row for player class id (`charstats` order 0..=7: Amazon..Assassin + Warlock).
/// Installed `sounds.txt` base rows: `<class>_hit_1` (redirects to `<class>_gethit_hd_*`) and `<class>_death_1`.
pub fn hero_voice_row(class: u8, kind: HeroVoice) -> Option<String> {
    let prefix = ["amazon", "sorceress", "necromancer", "paladin", "barbarian", "druid", "assassin", "warlock"].get(usize::from(class))?;
    let suffix = match kind {
        HeroVoice::GetHit => "hit_1",
        HeroVoice::Death => "death_1",
    };
    Some(format!("{prefix}_{suffix}"))
}

/// Shield block sound for `S2C 0x0D` `MESSAGE_BLOCK` (`0x12`), arrow vs melee by low nibble of `hit_type`.
/// Installed `sounds.txt` base rows: `block_arrow_1` (401 -> `impact_block_arrow_hd_1`) and
/// `block_weapon_1` (398 -> `impact_block_blade_hd_1`).
pub fn block_sound(hit_type: u8) -> &'static str {
    if matches!(hit_type & 0x0F, 0x0A | 0x0B) {
        "block_arrow_1"
    } else {
        "block_weapon_1"
    }
}

/// Off switch for the Level-Up golden pillar presentation overlay (`horadric_light` *ID 182).
pub fn levelup_fx_on() -> bool {
    std::env::var("D2R_LEVELUP_FX").map_or(true, |v| v.trim() != "0")
}

/// Pure decision produced by [`HeroCombatSounds::decide`] (testable without an audio device).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeroCombatDecision {
    pub sounds: Vec<String>,
    pub levelup_vfx: bool,
}

/// Per-remote-player hit/block/voice cooldown tracker (`OtherPlayer`, `unit_type == 0, unit_id != player_id`).
#[derive(Clone, Copy, Default)]
struct RemoteCombatCooldown {
    last_gethit_ms: Option<u64>,
    last_block_ms: Option<u64>,
    last_impact_ms: Option<u64>,
    last_levelup_ms: Option<u64>,
    death_played: bool,
}

/// Pure decision produced by [`HeroCombatSounds::decide_remote`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteCombatDecision {
    pub unit_id: Option<u32>,
    pub emitter: Option<[f32; 2]>,
    pub sounds: Vec<String>,
    pub levelup_vfx: bool,
}

/// The player (true) or monster the server reports as hit or as blocking.
pub fn struck_unit(event: &d2_gs::d2gs::WorldEvent) -> Option<(bool, u32)> {
    use d2_gs::d2gs::WorldEvent;
    use d2_gs::monsters::{MonsterPacket, UNIT_MONSTER};
    use d2_gs::skill_casts::CastPacket;
    match event {
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class: MSG_GET_HIT | MSG_NON_INT_HIT | MSG_BLOCK | MSG_DEATH, .. }) => Some((true, *unit_id)),
        WorldEvent::Movement { unit_type: 0, id, mode: MSG_KNOCKBACK, .. } => Some((true, *id)),
        WorldEvent::Cast(CastPacket::UnitHit { unit_type, unit_id, .. }) if matches!(*unit_type, 0 | UNIT_MONSTER) => Some((*unit_type == 0, *unit_id)),
        WorldEvent::Monster(MonsterPacket::Action { id, action: 6 | 8, .. }) => Some((false, id.0)),
        _ => None,
    }
}

/// Tracks local & remote hero GetHit pain voice, Shield Block sound, Death voice, and post-join Level-Up
/// fanfare + golden pillar VFX (deduplicated between `0x2C` event `2` and `stat::LEVEL` `12` updates).
#[derive(Default)]
pub struct HeroCombatSounds {
    joined: bool,
    last_level: Option<u32>,
    last_levelup_ms: Option<u64>,
    last_gethit_ms: Option<u64>,
    last_block_ms: Option<u64>,
    last_impact_ms: Option<u64>,
    last_life: Option<u32>,
    last_max_life: Option<u32>,
    max_life_dropped_ms: Option<u64>,
    /// The last 0x9D body change of the local player (unequip, swap, drop from a body
    /// slot): its life clamp is no hit ([`GEAR_HP_GUARD_MS`]).
    gear_changed_ms: Option<u64>,
    death_played: bool,
    remote: HashMap<u32, RemoteCombatCooldown>,
}

const STAT_HP: u8 = 6;
const STAT_MAXHP: u8 = 7;
const STAT_LEVEL: u8 = 12;
const MSG_GET_HIT: u8 = 0x06;
const MSG_NEUTRAL: u8 = 0x07;
const MSG_DEATH: u8 = 0x08;
const MSG_DEAD: u8 = 0x09;
const MSG_BLOCK: u8 = 0x12;
const MSG_NON_INT_HIT: u8 = 0x13;
/// `S2C 0x0F` `WorldEvent::Movement` mode byte for Player Knockback (`PlayerMessage::Knockback`).
const MSG_KNOCKBACK: u8 = 0x14;
const GETHIT_COOLDOWN_MS: u64 = 500;
const VITALS_GETHIT_COOLDOWN_MS: u64 = 650;
const MAXHP_DROP_GUARD_MS: u64 = 150;
/// Removing a life bonus can lower 0x95 life before any max-life update. Suppress the GetHit
/// fallback in this window after a body item change. `D2R_GEAR_HP_GUARD=0` disables the guard.
const GEAR_HP_GUARD_MS: u64 = 1000;

fn gear_hp_guard_on() -> bool {
    std::env::var_os("D2R_GEAR_HP_GUARD").is_none_or(|v| v != "0")
}
const BLOCK_COOLDOWN_MS: u64 = 250;
const IMPACT_COOLDOWN_MS: u64 = 200;
const LEVELUP_DEDUPE_MS: u64 = 1000;

impl HeroCombatSounds {
    pub fn reset_act(&mut self) {
        self.last_life = None;
        self.last_max_life = None;
        self.max_life_dropped_ms = None;
        self.gear_changed_ms = None;
        self.death_played = false;
        self.remote.clear();
    }

    pub fn death_played(&self) -> bool {
        self.death_played
    }

    pub fn mark_death_played(&mut self) {
        self.death_played = true;
    }

    pub fn decide(
        &mut self,
        names: Option<&SoundNames>,
        player_id: Option<u32>,
        class: Option<u8>,
        was_alive: bool,
        now_ms: u64,
        event: &d2_gs::d2gs::WorldEvent,
    ) -> HeroCombatDecision {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::skill_casts::CastPacket;
        let mut out = HeroCombatDecision::default();
        match event {
            WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete => {
                self.reset_act();
            }
            WorldEvent::LoadComplete => {
                self.joined = true;
            }
            // Level-up sound packet `0x2C` event 2 (`ItemSounds::unit_event` already plays `cursor_level_up`).
            WorldEvent::UnitSound { unit_type: 0, id, event: 2 } if Some(*id) == player_id => {
                if self.last_levelup_ms.is_none_or(|t| now_ms.saturating_sub(t) >= LEVELUP_DEDUPE_MS) {
                    self.last_levelup_ms = Some(now_ms);
                    out.levelup_vfx = levelup_fx_on();
                }
            }
            // Confirmed `stat::LEVEL` (12) increase after join: plays fanfare + VFX unless `0x2C` event 2 already fired.
            WorldEvent::Attribute { id: STAT_LEVEL, raw } => {
                if !self.joined || self.last_level.is_none() {
                    self.last_level = Some(*raw);
                } else if self.last_level.is_some_and(|prev| *raw > prev) {
                    self.last_level = Some(*raw);
                    if self.last_levelup_ms.is_none_or(|t| now_ms.saturating_sub(t) >= LEVELUP_DEDUPE_MS) {
                        self.last_levelup_ms = Some(now_ms);
                        out.sounds.push("cursor_level_up".to_owned());
                        out.levelup_vfx = levelup_fx_on();
                    }
                }
            }
            // A local gear change (0x9D owned by the player): unequip, swap, auto-unequip, equip, weapon
            // switch, or a bag item (a +life charm) lifted to the cursor or put back; and any item put on the ground
            // (0x9C DropToGround carries no owner; the own drop is the one that lowers the hero's life).
            WorldEvent::Item(p)
                if (p.owner.is_some_and(|o| o.unit_type == 0 && Some(o.unit_id) == player_id)
                    && matches!(
                        p.action,
                        d2_items::items::ItemAction::Unequip
                            | d2_items::items::ItemAction::AutoUnequip
                            | d2_items::items::ItemAction::SwapBodyItem
                            | d2_items::items::ItemAction::IndirectlySwapBodyItem
                            | d2_items::items::ItemAction::Equip
                            | d2_items::items::ItemAction::WeaponSwitch
                            | d2_items::items::ItemAction::RemoveFromContainer
                            | d2_items::items::ItemAction::PutInContainer
                            | d2_items::items::ItemAction::ToCursor
                    ))
                    || p.action == d2_items::items::ItemAction::DropToGround =>
            {
                self.gear_changed_ms = Some(now_ms);
            }
            WorldEvent::Attribute { id: STAT_MAXHP, raw } => {
                let cur = *raw >> 8;
                if self.last_max_life.is_some_and(|prev| cur < prev) {
                    self.max_life_dropped_ms = Some(now_ms);
                }
                self.last_max_life = Some(cur);
            }
            WorldEvent::Attribute { id: STAT_HP, raw } => {
                let cur = *raw >> 8;
                let had_life = self.last_life.is_some_and(|p| p > 0);
                if cur > 0 {
                    self.death_played = false;
                } else if self.joined && !self.death_played && (was_alive || had_life) {
                    self.death_played = true;
                    if let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::Death)) {
                        out.sounds.push(v);
                    }
                }
                self.last_life = Some(cur);
            }
            // Local player `0x8E` Corpse Link fallback when lethal `0x95`/`0x18`/`0x0D` was missed on a death transition.
            // Preserves `j20-corpse2` (joining town with a saved corpse keeps `was_alive == true`, so never fires in town).
            WorldEvent::Motion(d2_gs::movement::ServerMotion::Corpse { assign: true, owner, .. })
                if Some(*owner) == player_id =>
            {
                if self.joined && !was_alive && !self.death_played && self.last_life.is_some_and(|p| p > 0) {
                    self.death_played = true;
                    if let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::Death)) {
                        out.sounds.push(v);
                    }
                }
            }
            // Local player `0x0D` PlayerHit (GetHit 0x06, Non-Interrupting Hit 0x13, Block 0x12, Death 0x08 / Dead 0x09).
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, hit_type, .. })
                if Some(*unit_id) == player_id =>
            {
                match *hit_class {
                    MSG_NEUTRAL => {
                        self.death_played = false;
                    }
                    MSG_BLOCK => {
                        if self.last_block_ms.is_none_or(|t| now_ms.saturating_sub(t) >= BLOCK_COOLDOWN_MS) {
                            self.last_block_ms = Some(now_ms);
                            out.sounds.push(block_sound(*hit_type).to_owned());
                        }
                    }
                    MSG_GET_HIT | MSG_NON_INT_HIT => {
                        if let Some(n) = names
                            && self.last_impact_ms.is_none_or(|t| now_ms.saturating_sub(t) >= IMPACT_COOLDOWN_MS)
                        {
                            let rows = n.rows(*hit_type, false);
                            if !rows.is_empty() {
                                self.last_impact_ms = Some(now_ms);
                                out.sounds.extend(rows.into_iter().map(str::to_owned));
                            }
                        }
                        if d2r_audio::tables::impact_voice_allowed(i64::from(*hit_type))
                            && self.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                            && let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::GetHit))
                        {
                            self.last_gethit_ms = Some(now_ms);
                            out.sounds.push(v);
                            voice_log(1);
                        }
                    }
                    MSG_DEATH | MSG_DEAD if !self.death_played && (was_alive || self.last_life.is_some_and(|p| p > 0)) => {
                        self.death_played = true;
                        if let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::Death)) {
                            out.sounds.push(v);
                        }
                    }
                    _ => {}
                }
            }
            // Local player `0x0F` Knockback (`PlayerMessage::Knockback` = `0x14`) plays hero GetHit pain voice.
            WorldEvent::Movement { unit_type: 0, id, mode: MSG_KNOCKBACK, .. }
                if Some(*id) == player_id && was_alive =>
            {
                if self.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                    && let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::GetHit))
                {
                    self.last_gethit_ms = Some(now_ms);
                    out.sounds.push(v);
                    voice_log(2);
                }
            }
            // Local player `0x0C` UnitHit (non-interrupting hit refresh; life == 0 is lethal).
            WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id, hit_class, life, .. })
                if Some(*unit_id) == player_id =>
            {
                if let Some(n) = names
                    && self.last_impact_ms.is_none_or(|t| now_ms.saturating_sub(t) >= IMPACT_COOLDOWN_MS)
                {
                    let rows = n.rows(*hit_class, *life == 0);
                    if !rows.is_empty() {
                        self.last_impact_ms = Some(now_ms);
                        out.sounds.extend(rows.into_iter().map(str::to_owned));
                    }
                }
                if *life == 0 && !self.death_played && (was_alive || self.last_life.is_some_and(|p| p > 0)) {
                    self.death_played = true;
                    if let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::Death)) {
                        out.sounds.push(v);
                    }
                } else if *life > 0
                    && d2r_audio::tables::impact_voice_allowed(i64::from(*hit_class))
                    && self.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                    && let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::GetHit))
                {
                    self.last_gethit_ms = Some(now_ms);
                    out.sounds.push(v);
                    voice_log(3);
                }
            }
            // Local player `0x95` Vitals HP drop fallback:
            // - audio-burning-hut: allow 1-HP environmental fire ticks (`prev - cur >= 1`), guarded against
            //   max-HP unequip/BO expiry drops (`max_life_dropped_ms`).
            // - hero-death-sound: lethal vitals drop (`cur == 0`) triggers the class death voice immediately
            //   even when 1.14d skips `0x0D` `MSG_DEATH`.
            WorldEvent::Vitals { life, .. } => {
                let cur = u32::from(*life);
                if cur > 0 {
                    self.death_played = false;
                }
                let max_dropped = self.max_life_dropped_ms.is_some_and(|t| now_ms.saturating_sub(t) < MAXHP_DROP_GUARD_MS)
                    || (gear_hp_guard_on() && self.gear_changed_ms.is_some_and(|t| now_ms.saturating_sub(t) < GEAR_HP_GUARD_MS));
                if self.joined && (was_alive || self.last_life.is_some_and(|p| p > 0)) {
                    if cur == 0 && !self.death_played {
                        self.death_played = true;
                        if let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::Death)) {
                            out.sounds.push(v);
                        }
                    } else if was_alive
                        && cur > 0
                        && !max_dropped
                        && let Some(prev) = self.last_life
                        && cur < prev
                        && prev - cur >= 1
                        && self.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= VITALS_GETHIT_COOLDOWN_MS)
                        && let Some(v) = class.and_then(|c| hero_voice_row(c, HeroVoice::GetHit))
                    {
                        self.last_gethit_ms = Some(now_ms);
                        out.sounds.push(v);
                        voice_log(4);
                    }
                }
                self.last_life = Some(cur);
            }
            _ => {}
        }
        out
    }

    pub fn observe(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        player_id: Option<u32>,
        class: Option<u8>,
        was_alive: bool,
        now_ms: u64,
        event: &d2_gs::d2gs::WorldEvent,
    ) -> bool {
        if !on() {
            return false;
        }
        let d = self.decide(SoundNames::installed(), player_id, class, was_alive, now_ms, event);
        for row in &d.sounds {
            sounds.play_hero(row);
        }
        d.levelup_vfx
    }

    /// Pure decision for a remote connected player (`OtherPlayer`, `unit_type == 0, id != player_id`)
    /// receiving `S2C 0x0D` `PlayerHit` (shield block `0x12`, get-hit `0x06`/`0x13`, death `0x08`), `S2C 0x0C`
    /// `UnitHit`, or `S2C 0x2C` level-up (`event == 2`).
    pub fn decide_remote(
        &mut self,
        names: Option<&SoundNames>,
        player_id: Option<u32>,
        lookup: impl Fn(u32) -> Option<(u8, bool, [f32; 2])>,
        now_ms: u64,
        event: &d2_gs::d2gs::WorldEvent,
    ) -> RemoteCombatDecision {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::skill_casts::CastPacket;
        let mut out = RemoteCombatDecision::default();
        match event {
            WorldEvent::UnitSound { unit_type: 0, id, event: 2 } if Some(*id) != player_id => {
                let cd = self.remote.entry(*id).or_default();
                if cd.last_levelup_ms.is_none_or(|t| now_ms.saturating_sub(t) >= LEVELUP_DEDUPE_MS) {
                    cd.last_levelup_ms = Some(now_ms);
                    out.unit_id = Some(*id);
                    out.emitter = lookup(*id).map(|(_, _, p)| p);
                    out.levelup_vfx = levelup_fx_on();
                }
            }
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, x, y, hit_type, .. })
                if Some(*unit_id) != player_id =>
            {
                let Some((class, was_alive, fallback_pos)) = lookup(*unit_id) else { return out };
                let emitter = if *x != 0 || *y != 0 { [f32::from(*x), f32::from(*y)] } else { fallback_pos };
                let cd = self.remote.entry(*unit_id).or_default();
                out.unit_id = Some(*unit_id);
                out.emitter = Some(emitter);
                match *hit_class {
                    MSG_NEUTRAL => {
                        cd.death_played = false;
                    }
                    MSG_BLOCK => {
                        if cd.last_block_ms.is_none_or(|t| now_ms.saturating_sub(t) >= BLOCK_COOLDOWN_MS) {
                            cd.last_block_ms = Some(now_ms);
                            out.sounds.push(block_sound(*hit_type).to_owned());
                        }
                    }
                    MSG_GET_HIT | MSG_NON_INT_HIT => {
                        if let Some(n) = names
                            && cd.last_impact_ms.is_none_or(|t| now_ms.saturating_sub(t) >= IMPACT_COOLDOWN_MS)
                        {
                            let rows = n.rows(*hit_type, false);
                            if !rows.is_empty() {
                                cd.last_impact_ms = Some(now_ms);
                                out.sounds.extend(rows.into_iter().map(str::to_owned));
                            }
                        }
                        if d2r_audio::tables::impact_voice_allowed(i64::from(*hit_type))
                            && cd.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                            && let Some(v) = hero_voice_row(class, HeroVoice::GetHit)
                        {
                            cd.last_gethit_ms = Some(now_ms);
                            out.sounds.push(v);
                        }
                    }
                    MSG_DEATH | MSG_DEAD if was_alive && !cd.death_played => {
                        cd.death_played = true;
                        if let Some(v) = hero_voice_row(class, HeroVoice::Death) {
                            out.sounds.push(v);
                        }
                    }
                    _ => {}
                }
            }
            // Remote player `0x0F` Knockback (`PlayerMessage::Knockback` = `0x14`) plays 3D GetHit pain voice.
            WorldEvent::Movement { unit_type: 0, id, mode: MSG_KNOCKBACK, origin, .. }
                if Some(*id) != player_id =>
            {
                let Some((class, was_alive, fallback_pos)) = lookup(*id) else { return out };
                if !was_alive {
                    return out;
                }
                let emitter = if origin.x != 0 || origin.y != 0 { [f32::from(origin.x), f32::from(origin.y)] } else { fallback_pos };
                let cd = self.remote.entry(*id).or_default();
                out.unit_id = Some(*id);
                out.emitter = Some(emitter);
                if cd.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                    && let Some(v) = hero_voice_row(class, HeroVoice::GetHit)
                {
                    cd.last_gethit_ms = Some(now_ms);
                    out.sounds.push(v);
                }
            }
            WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id, hit_class, life, .. })
                if Some(*unit_id) != player_id =>
            {
                let Some((class, was_alive, emitter)) = lookup(*unit_id) else { return out };
                let cd = self.remote.entry(*unit_id).or_default();
                out.unit_id = Some(*unit_id);
                out.emitter = Some(emitter);
                if let Some(n) = names
                    && cd.last_impact_ms.is_none_or(|t| now_ms.saturating_sub(t) >= IMPACT_COOLDOWN_MS)
                {
                    let rows = n.rows(*hit_class, *life == 0);
                    if !rows.is_empty() {
                        cd.last_impact_ms = Some(now_ms);
                        out.sounds.extend(rows.into_iter().map(str::to_owned));
                    }
                }
                if *life == 0 {
                    if was_alive && !cd.death_played {
                        cd.death_played = true;
                        if let Some(v) = hero_voice_row(class, HeroVoice::Death) {
                            out.sounds.push(v);
                        }
                    }
                } else {
                    cd.death_played = false;
                    if d2r_audio::tables::impact_voice_allowed(i64::from(*hit_class))
                        && cd.last_gethit_ms.is_none_or(|t| now_ms.saturating_sub(t) >= GETHIT_COOLDOWN_MS)
                        && let Some(v) = hero_voice_row(class, HeroVoice::GetHit)
                    {
                        cd.last_gethit_ms = Some(now_ms);
                        out.sounds.push(v);
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// Play 3D positional remote-player combat audio and return `Some(remote_unit_id)` when a remote level-up
    /// golden pillar VFX (`horadric_light`) should also be queued.
    pub fn observe_remote(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        player_id: Option<u32>,
        listener: Option<d2_gs::d2gs::Position>,
        lookup: impl Fn(u32) -> Option<(u8, bool, [f32; 2])>,
        now_ms: u64,
        event: &d2_gs::d2gs::WorldEvent,
    ) -> Option<u32> {
        if !on() {
            return None;
        }
        let d = self.decide_remote(SoundNames::installed(), player_id, lookup, now_ms, event);
        let listen = listener.map(|p| [f32::from(p.x), f32::from(p.y)]);
        for row in &d.sounds {
            match (d.emitter, listen) {
                (Some(e), Some(l)) => sounds.play_at(row, e, l),
                _ => sounds.play_resolved(row),
            }
        }
        d.levelup_vfx.then_some(d.unit_id).flatten()
    }
}

#[cfg(test)]
mod invis_sound_tests {
    use super::*;

    #[test]
    fn invis_mutes_only_hit_and_death() {
        let invis = d2r_render::map_external_units::EXT_STATE_INVIS;
        for m in [mode::DEATH, mode::GET_HIT, mode::KNOCKBACK] {
            assert!(invis_muted(Some(invis), m, true), "mode {m}");
            assert!(invis_muted(Some(invis | 2), m, true), "cold + invis, mode {m}");
            assert!(!invis_muted(Some(invis), m, false), "switch off, mode {m}");
            assert!(!invis_muted(Some(1 | 2 | 4), m, true), "tint bits only, mode {m}");
            assert!(!invis_muted(None, m, true), "no flags, mode {m}");
        }
        for m in [mode::NEUTRAL, mode::WALK, mode::ATTACK1, mode::SKILL1, mode::DEAD] {
            assert!(!invis_muted(Some(invis), m, true), "mode {m} stays");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::Position;
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId};

    fn names() -> SoundNames {
        let text = "Sound\t*Index\tRedirect\nimpact_blunt_1\t329\t\nimpact_blade_swing_1\t341\t\nimpact_stun_1\t382\t\nimpact_bash\t395\t\n";
        SoundNames::parse(text.as_bytes()).unwrap()
    }

    fn mon_table() -> MonSounds {
        let monstats = "Id\t*hcIdx\tMonSound\nfallen1\t19\tfallen\nfallenshaman1\t58\tfallenshaman\nzombie1\t5\tzombie\n";
        let monsounds = concat!(
            "Id\tAttack1\tWeapon1\tAttack2\tWeapon2\tHitSound\tDeathSound\tSkill1\tSkill2\tSkill3\tSkill4\n",
            "fallen\tfallen_attack_1\tweapon_punch_1\tfallen_attack_1\tweapon_punch_1\tfallen_hit_1\tfallen_death_1\tfallenshaman_resurrect\tfallen_warcry_1\t\t\n",
            "fallenshaman\tfallenshaman_attack_1\tweapon_punch_1\t\t\tfallenshaman_hit_1\tfallenshaman_death_1\tfallenshaman_resurrect_cast\t\t\t\n",
            "zombie\tzombie_attack_1\t\tzombie_attack_1\t\tzombie_hit_1\tzombie_death_1\tzombie_raise_1\t\t\t\n",
        );
        let skills = "skill\t*Id\tstsound\nResurrect\t181\tfallenshaman_resurrect_cast\n";
        MonSounds::parse(monstats.as_bytes(), monsounds.as_bytes(), skills.as_bytes()).unwrap()
    }

    #[test]
    fn bash_stun_and_weapon_impacts() {
        let n = names();
        assert_eq!(n.rows(0x78, false), ["impact_blunt_1", "impact_bash"], "Bash with a mace: blunt + bash layer");
        assert_eq!(n.rows(0x63, false), ["impact_blade_swing_1", "impact_stun_1"], "Stun with a sword");
        assert_eq!(n.rows(0x03, false), ["impact_blade_swing_1"], "Double Swing / plain swing");
        assert!(n.rows(0, true).is_empty());
    }

    #[test]
    fn only_dt_gh_kb_packets_carry_an_impact() {
        let p = Position { x: 1, y: 2 };
        let gh = MonsterPacket::Action { id: ServerUnitId(7), action: 6, position: p, mode_data: 0, hit_class: 0x70 };
        assert_eq!(impact_of(&gh), Some((ServerUnitId(7), 0x70, false)));
        let dt = MonsterPacket::Action { id: ServerUnitId(7), action: 8, position: p, mode_data: 2, hit_class: 0x63 };
        assert_eq!(impact_of(&dt).map(|i| i.2), Some(true));
        let walk = MonsterPacket::Move {
            id: ServerUnitId(7), action: 1, position: p, steps_or_distance: 3, hit_class: 0x41, path_type: 0, velocity_percent: 0, max_distance_or_life: 0,
        };
        assert_eq!(impact_of(&walk), None, "a walk keeps its stale hit class silent");
    }

    #[test]
    fn monster_death_hit_attack_and_shaman_revive_voices() {
        let table = mon_table();
        let mut reg = crate::monsters::MonsterRegistry::new(None);
        let p = Position { x: 5000, y: 5000 };
        let assign_mon = |id: u32, class: u16, initial_mode: u8| {
            WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
                id: ServerUnitId(id),
                class: MonsterClassId(class),
                position: p,
                life: Life128(128),
                bits: vec![initial_mode],
            }))
        };
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let mut state = VoiceState::default();
        let now = Instant::now();
        // Existing corpse spawned in DEAD/DEATH stays silent!
        let ev_spawn_fallen = assign_mon(10, 19, mode::NEUTRAL);
        let ev_spawn_shaman = assign_mon(20, 58, mode::NEUTRAL);
        let ev_spawn_corpse = assign_mon(30, 5, mode::DEAD);
        for ev in [&ev_spawn_fallen, &ev_spawn_shaman, &ev_spawn_corpse] {
            if let WorldEvent::Monster(pkt) = ev {
                reg.apply(pkt);
            }
            observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), ev, now);
        }
        assert!(sounds.take_resolved().is_empty(), "0xAC spawns must stay silent");

        // Fallen gets hit, then dies (repeated death deduped!)
        let hit = WorldEvent::Monster(MonsterPacket::Action { id: ServerUnitId(10), action: 6, position: p, mode_data: 0, hit_class: 0 });
        let die = WorldEvent::Monster(MonsterPacket::Action { id: ServerUnitId(10), action: 8, position: p, mode_data: 0, hit_class: 0 });
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &hit, now);
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &die, now);
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &die, now);
        assert_eq!(sounds.take_resolved(), ["fallen_hit_1", "fallen_death_1"]);

        // Fallen Shaman casts Resurrect (0x4C skill 181) AND enters SKILL1 -> deduped to ONE cast sound!
        let cast_revive = WorldEvent::Cast(CastPacket::OnUnit {
            queued: false,
            unit_type: 1,
            unit_id: 20,
            skill: 181,
            level: 1,
            target_type: 1,
            target_id: 10,
            item_effect: 0,
        });
        let shaman_s1 = WorldEvent::Monster(MonsterPacket::Action { id: ServerUnitId(20), action: 12, position: p, mode_data: 0, hit_class: 0 });
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &cast_revive, now);
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &shaman_s1, now);
        assert_eq!(sounds.take_resolved(), ["fallenshaman_resurrect_cast"]);

        // Resurrected Fallen plays SKILL1 (`fallenshaman_resurrect`) and can die again!
        let fallen_revive = WorldEvent::Monster(MonsterPacket::Action { id: ServerUnitId(10), action: 12, position: p, mode_data: 0, hit_class: 0 });
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &fallen_revive, now);
        observe_voices_with(&mut sounds, &table, &mut state, &reg, Some([5000., 5000.]), &die, now);
        assert_eq!(sounds.take_resolved(), ["fallenshaman_resurrect", "fallen_death_1"]);
    }

    /// Installed sounds.txt names every id the picker can return, and installed monstats/monsounds/skills resolve
    /// Fallen, Fallen Shaman, Zombie, Skeleton and Resurrect (181).
    #[test]
    fn installed_impact_rows() {
        let files = d2r_assets::gamefiles::require();
        let bytes = files.read(SOUNDS_TXT).unwrap();
        let n = SoundNames::parse(&bytes).unwrap();
        for class in 0u8..=0xdf {
            for death in [false, true] {
                let ids: Vec<u32> = d2r_audio::tables::impact_sounds(i64::from(class), death).into_iter().flatten().collect();
                assert_eq!(n.rows(class, death).len(), ids.len(), "hit class {class:#04x}: {ids:?}");
            }
        }
        assert_eq!(n.rows(0x70, false), ["impact_bash"]);
        assert_eq!(n.rows(0x60, false), ["impact_stun_1"]);

        let mt = MonSounds::parse(
            &files.read(MONSTATS_TXT).unwrap(),
            &files.read(MONSOUNDS_TXT).unwrap(),
            &files.read(SKILLS_TXT).unwrap(),
        )
        .unwrap();
        assert_eq!(mt.mode_sounds(19, mode::DEATH), ["fallen_death_1"]);
        assert_eq!(mt.mode_sounds(19, mode::SKILL1), ["fallenshaman_resurrect"]);
        assert_eq!(mt.mode_sounds(58, mode::DEATH), ["fallenshaman_death_1"]);
        assert_eq!(mt.mode_sounds(5, mode::DEATH), ["zombie_death_1"]);
        assert_eq!(mt.mode_sounds(0, mode::DEATH), ["skeleton_death_1"]);
        assert_eq!(mt.skill_cast_sound(181), Some("fallenshaman_resurrect_cast"));
    }

    #[test]
    fn hero_block_gethit_death_and_levelup() {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::skill_casts::CastPacket;
        let n = names();
        let mut h = HeroCombatSounds::default();
        // Join seeds level 10 silently.
        assert_eq!(h.decide(Some(&n), Some(1), Some(4), true, 100, &WorldEvent::Attribute { id: 12, raw: 10 }), HeroCombatDecision::default());
        assert_eq!(h.decide(Some(&n), Some(1), Some(4), true, 120, &WorldEvent::LoadComplete), HeroCombatDecision::default());
        // Post-join 0x2C event 2 triggers VFX only (ItemSounds plays cursor_level_up), and subsequent 0x1D level 11 is deduped.
        let d1 = h.decide(Some(&n), Some(1), Some(4), true, 500, &WorldEvent::UnitSound { unit_type: 0, id: 1, event: 2 });
        assert!(d1.sounds.is_empty() && d1.levelup_vfx);
        let d2 = h.decide(Some(&n), Some(1), Some(4), true, 540, &WorldEvent::Attribute { id: 12, raw: 11 });
        assert!(d2.sounds.is_empty() && !d2.levelup_vfx, "deduped within 1s");
        // Standalone stat::LEVEL gain (no 0x2C) plays BOTH cursor_level_up and golden pillar VFX.
        let d3 = h.decide(Some(&n), Some(1), Some(4), true, 3000, &WorldEvent::Attribute { id: 12, raw: 12 });
        assert_eq!(d3.sounds, vec!["cursor_level_up"]);
        assert!(d3.levelup_vfx);
        // Shield block: melee vs arrow.
        let blk_m = h.decide(Some(&n), Some(1), Some(4), true, 4000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x12, x: 10, y: 10, hit_type: 0x03, life: 100,
        }));
        assert_eq!(blk_m.sounds, vec!["block_weapon_1"]);
        let blk_a = h.decide(Some(&n), Some(1), Some(4), true, 4300, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x12, x: 10, y: 10, hit_type: 0x0A, life: 100,
        }));
        assert_eq!(blk_a.sounds, vec!["block_arrow_1"]);
        // Hero GetHit plays impact + barbarian_hit_1 (redirects to barbarian_gethit_hd_1), throttled for 500ms.
        let gh = h.decide(Some(&n), Some(1), Some(4), true, 5000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x06, x: 10, y: 10, hit_type: 0x03, life: 80,
        }));
        assert_eq!(gh.sounds, vec!["impact_blade_swing_1", "barbarian_hit_1"]);
        let gh_fast = h.decide(Some(&n), Some(1), Some(4), true, 5150, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x06, x: 10, y: 10, hit_type: 0x03, life: 70,
        }));
        assert!(gh_fast.sounds.is_empty(), "throttled within cooldown");
        // Hero Death plays barbarian_death_1 once when transitioning from Alive.
        let dt = h.decide(Some(&n), Some(1), Some(4), true, 6000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x08, x: 10, y: 10, hit_type: 0, life: 0,
        }));
        assert_eq!(dt.sounds, vec!["barbarian_death_1"]);
        let already_dead = h.decide(Some(&n), Some(1), Some(4), false, 6040, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x08, x: 10, y: 10, hit_type: 0, life: 0,
        }));
        assert!(already_dead.sounds.is_empty());
    }

    #[test]
    fn other_player_block_gethit_death_and_levelup_3d() {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::skill_casts::CastPacket;
        let n = names();
        let mut h = HeroCombatSounds::default();
        let me = Some(1u32);
        let lookup = |id: u32| (id == 7).then_some((3u8, true, [105.0, 200.0])); // remote Paladin
        let lookup_dead = |id: u32| (id == 7).then_some((3u8, false, [105.0, 200.0]));
        // Remote shield block (melee & arrow).
        let blk = h.decide_remote(Some(&n), me, lookup, 1000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 7, hit_class: 0x12, x: 106, y: 201, hit_type: 0x03, life: 100,
        }));
        assert_eq!(blk.sounds, vec!["block_weapon_1"]);
        assert_eq!(blk.emitter, Some([106.0, 201.0]));
        let blk_a = h.decide_remote(Some(&n), me, lookup, 1300, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 7, hit_class: 0x12, x: 106, y: 201, hit_type: 0x0A, life: 100,
        }));
        assert_eq!(blk_a.sounds, vec!["block_arrow_1"]);
        // Remote GetHit plays impact + paladin_hit_1, throttled inside cooldown.
        let gh = h.decide_remote(Some(&n), me, lookup, 2000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 7, hit_class: 0x06, x: 106, y: 201, hit_type: 0x03, life: 80,
        }));
        assert_eq!(gh.sounds, vec!["impact_blade_swing_1", "paladin_hit_1"]);
        // Remote Death plays paladin_death_1 once when alive, silent if already dead.
        let dt = h.decide_remote(Some(&n), me, lookup, 3000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 7, hit_class: 0x08, x: 106, y: 201, hit_type: 0, life: 0,
        }));
        assert_eq!(dt.sounds, vec!["paladin_death_1"]);
        let dt_again = h.decide_remote(Some(&n), me, lookup_dead, 3100, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 7, hit_class: 0x08, x: 106, y: 201, hit_type: 0, life: 0,
        }));
        assert!(dt_again.sounds.is_empty());
        // Remote level-up triggers golden pillar VFX on the remote player.
        let lvl = h.decide_remote(Some(&n), me, lookup, 4000, &WorldEvent::UnitSound {
            unit_type: 0, id: 7, event: 2,
        });
        assert!(lvl.levelup_vfx && lvl.unit_id == Some(7));
        // Local player events are ignored by decide_remote.
        let local = h.decide_remote(Some(&n), me, lookup, 5000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: 0x12, x: 100, y: 200, hit_type: 0x03, life: 100,
        }));
        assert!(local.sounds.is_empty());
    }

    #[test]
    fn sorceress_switch_guards_only_the_local_vitals_fallback() {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::skill_casts::CastPacket;
        use d2_items::items::{ItemAction, ItemOwner, ItemPacket};

        let vitals = |life| WorldEvent::Vitals {
            life, mana: 20, stamina: 100, position: Position { x: 10, y: 10 },
        };
        // Isolate the switch from the independent max-HP guard. No max-HP
        // receipt has arrived when the lower vitals become visible.
        for (owner, delay, expect_voice) in [(1, 999, false), (1, 1000, true), (2, 100, true)] {
            let mut hero = HeroCombatSounds::default();
            let mut hear = |time, event: WorldEvent| {
                hero.decide(None, Some(1), Some(1), true, time, &event).sounds
            };
            assert!(hear(0, WorldEvent::LoadComplete).is_empty());
            assert!(hear(10, vitals(120)).is_empty());
            let switch = WorldEvent::Item(ItemPacket {
                opcode: 0x9d,
                action: ItemAction::WeaponSwitch,
                length: 0,
                component: 0,
                item_id: 85,
                owner: Some(ItemOwner { unit_type: 0, unit_id: owner }),
                item: Default::default(),
            });
            assert!(hear(100, switch).is_empty());
            let voices = hear(100 + delay, vitals(80));
            if expect_voice {
                assert_eq!(voices, ["sorceress_hit_1"], "owner={owner} delay={delay}");
            } else {
                assert!(voices.is_empty(), "a local switch clamped life: {voices:?}");
                // A direct hit in the same guard window still speaks. Suppressing
                // the fallback must not consume the real hit's voice cooldown.
                let hit = WorldEvent::Cast(CastPacket::PlayerHit {
                    unit_type: 0, unit_id: 1, hit_class: MSG_GET_HIT, x: 10, y: 10,
                    hit_type: 0x03, life: 75,
                });
                assert_eq!(hear(100 + delay, hit), ["sorceress_hit_1"]);
                assert!(hear(110 + delay, vitals(75)).is_empty());
            }
        }
    }

    #[test]
    fn unequip_life_clamp_is_no_hit() {
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_items::items::{ItemAction, ItemOwner, ItemPacket};
        let p0 = Position { x: 0, y: 0 };
        let n = names();
        let mut h = HeroCombatSounds::default();
        let vitals = |life| WorldEvent::Vitals { life, mana: 20, stamina: 100, position: p0 };
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 100, &WorldEvent::LoadComplete);
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 130, &vitals(80));
        // The worn shield goes to the cursor and ground. Life drops before a max-life update.
        let unequip = |owner| WorldEvent::Item(ItemPacket {
            opcode: 0x9D,
            action: ItemAction::Unequip,
            length: 0,
            component: 0,
            item_id: 85,
            owner: Some(ItemOwner { unit_type: 0, unit_id: owner }),
            item: Default::default(),
        });
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 1000, &unequip(1));
        let d = h.decide(Some(&n), Some(1), Some(0), true, 1300, &vitals(60));
        assert!(d.sounds.is_empty(), "a life clamp after the hero's own unequip is no hit: {:?}", d.sounds);
        // Past the guard a real hit still speaks.
        let d = h.decide(Some(&n), Some(1), Some(0), true, 2500, &vitals(50));
        assert_eq!(d.sounds, vec!["amazon_hit_1"]);
        // Another player's unequip does not silence the local hero.
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 4000, &unequip(2));
        let d = h.decide(Some(&n), Some(1), Some(0), true, 4100, &vitals(40));
        assert_eq!(d.sounds, vec!["amazon_hit_1"]);
        // Dropping a life charm (0x9C DropToGround, no owner) can clamp life without a hit.
        let drop = WorldEvent::Item(ItemPacket {
            opcode: 0x9C,
            action: ItemAction::DropToGround,
            length: 0,
            component: 0,
            item_id: 17,
            owner: None,
            item: Default::default(),
        });
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 6000, &drop);
        let d = h.decide(Some(&n), Some(1), Some(0), true, 6600, &vitals(30));
        assert!(d.sounds.is_empty(), "a life clamp after a bag charm drop is no hit: {:?}", d.sounds);
    }

    #[test]
    fn burning_hut_1hp_vitals_and_all_death_paths() {
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::skill_casts::CastPacket;
        let p0 = Position { x: 0, y: 0 };
        let n = names();
        let mut h = HeroCombatSounds::default();
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 100, &WorldEvent::LoadComplete);
        // Seed initial HP = 50, MaxHP = 50.
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 120, &WorldEvent::Attribute { id: STAT_MAXHP, raw: 50 << 8 });
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 130, &WorldEvent::Vitals { life: 50, mana: 20, stamina: 100, position: p0 });
        // 1-HP environmental burning hut fire tick triggers amazon_hit_1!
        let d1 = h.decide(Some(&n), Some(1), Some(0), true, 1000, &WorldEvent::Vitals { life: 49, mana: 20, stamina: 100, position: p0 });
        assert_eq!(d1.sounds, vec!["amazon_hit_1"]);
        // Unequipping +Life gear drops STAT_MAXHP followed by Vitals drop -> silent (no false pain grunt).
        let _ = h.decide(Some(&n), Some(1), Some(0), true, 2000, &WorldEvent::Attribute { id: STAT_MAXHP, raw: 40 << 8 });
        let d_unequip = h.decide(Some(&n), Some(1), Some(0), true, 2020, &WorldEvent::Vitals { life: 40, mana: 20, stamina: 100, position: p0 });
        assert!(d_unequip.sounds.is_empty(), "max-HP drop must stay silent: {:?}", d_unequip.sounds);
        // Lethal 0x95 Vitals (life == 0) plays amazon_death_1 ONCE even without 0x0D MSG_DEATH!
        let d_die = h.decide(Some(&n), Some(1), Some(0), true, 3000, &WorldEvent::Vitals { life: 0, mana: 20, stamina: 100, position: p0 });
        assert_eq!(d_die.sounds, vec!["amazon_death_1"]);
        // Subsequent 0x0D MSG_DEATH / MSG_DEAD does not double-play while dead.
        let d_dup = h.decide(Some(&n), Some(1), Some(0), false, 3040, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: MSG_DEAD, x: 10, y: 10, hit_type: 0, life: 0,
        }));
        assert!(d_dup.sounds.is_empty(), "death voice must not double-play: {:?}", d_dup.sounds);
        // Revive (life > 0) re-arms death voice for a future 0x0D MSG_DEAD (0x09) death.
        let _ = h.decide(Some(&n), Some(1), Some(0), false, 4000, &WorldEvent::Vitals { life: 40, mana: 20, stamina: 100, position: p0 });
        let d_die2 = h.decide(Some(&n), Some(1), Some(0), true, 5000, &WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 1, hit_class: MSG_DEAD, x: 10, y: 10, hit_type: 0, life: 0,
        }));
        assert_eq!(d_die2.sounds, vec!["amazon_death_1"]);
    }

    /// Verify ALL 7 hero classes fire their death voice once per
    /// death across `0x18` Attribute (`stat::HP == 0`), one-shot `0x95` Vitals (`life == 0` without a prior `0x95`),
    /// `0x8E` Corpse Link fallback, and remote `0x0C` UnitHit (`life == 0`), and never re-fire on corpse idle or town join.
    #[test]
    fn hero_death_all_7_classes_attribute_corpse_and_remote_single_fire() {
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::movement::ServerMotion;
        use d2_gs::skill_casts::CastPacket;
        let expected = [
            (0u8, "amazon_death_1"),
            (1u8, "sorceress_death_1"),
            (2u8, "necromancer_death_1"),
            (3u8, "paladin_death_1"),
            (4u8, "barbarian_death_1"),
            (5u8, "druid_death_1"),
            (6u8, "assassin_death_1"),
        ];
        let p0 = Position { x: 100, y: 100 };
        let n = names();
        for (cls, row) in expected {
            // A) Seed HP via Attribute (no prior Vitals!) -> one-shot lethal 0x95 Vitals (life: 0) fires death voice ONCE.
            let mut h = HeroCombatSounds::default();
            let _ = h.decide(Some(&n), Some(1), Some(cls), true, 100, &WorldEvent::Attribute { id: STAT_HP, raw: 50 << 8 });
            let _ = h.decide(Some(&n), Some(1), Some(cls), true, 120, &WorldEvent::LoadComplete);
            // Town join saved corpse while alive MUST stay silent (j20-corpse2).
            let town_corpse = h.decide(Some(&n), Some(1), Some(cls), true, 150, &WorldEvent::Motion(ServerMotion::Corpse {
                player_message: true, assign: true, owner: 1, corpse: 99,
            }));
            assert!(town_corpse.sounds.is_empty(), "class {cls} saved corpse in town must not play death voice");
            let d1 = h.decide(Some(&n), Some(1), Some(cls), true, 500, &WorldEvent::Vitals { life: 0, mana: 0, stamina: 100, position: p0 });
            assert_eq!(d1.sounds, vec![row], "class {cls} one-shot lethal Vitals must play {row}");
            // Subsequent Attribute(0), Corpse(assign), and 0x0D Dead while corpse sits idle MUST NOT double-fire.
            assert!(h.decide(Some(&n), Some(1), Some(cls), false, 520, &WorldEvent::Attribute { id: STAT_HP, raw: 0 }).sounds.is_empty());
            assert!(h.decide(Some(&n), Some(1), Some(cls), false, 540, &WorldEvent::Motion(ServerMotion::Corpse {
                player_message: true, assign: true, owner: 1, corpse: 100,
            })).sounds.is_empty());
            assert!(h.decide(Some(&n), Some(1), Some(cls), false, 560, &WorldEvent::Cast(CastPacket::PlayerHit {
                unit_type: 0, unit_id: 1, hit_class: MSG_DEAD, x: 100, y: 100, hit_type: 0, life: 0,
            })).sounds.is_empty());
            // B) Revive via Attribute(>0) -> lethal Attribute(0) fires death voice ONCE.
            let _ = h.decide(Some(&n), Some(1), Some(cls), false, 1000, &WorldEvent::Attribute { id: STAT_HP, raw: 40 << 8 });
            let d2 = h.decide(Some(&n), Some(1), Some(cls), true, 1500, &WorldEvent::Attribute { id: STAT_HP, raw: 0 });
            assert_eq!(d2.sounds, vec![row], "class {cls} lethal Attribute(6, 0) must play {row}");
            // C) Remote player lethal UnitHit (life: 0) plays Death (NOT GetHit) once, and MSG_DEAD afterwards does not double-fire.
            let lookup_alive = |id: u32| (id == 7).then_some((cls, true, [105.0, 105.0]));
            let r1 = h.decide_remote(Some(&n), Some(1), lookup_alive, 2000, &WorldEvent::Cast(CastPacket::UnitHit {
                unit_type: 0, unit_id: 7, message: 0x06, hit_class: 0x03, life: 0,
            }));
            assert!(r1.sounds.contains(&row.to_owned()), "remote class {cls} lethal UnitHit must play {row}: {:?}", r1.sounds);
            let r_dup = h.decide_remote(Some(&n), Some(1), lookup_alive, 2040, &WorldEvent::Cast(CastPacket::PlayerHit {
                unit_type: 0, unit_id: 7, hit_class: MSG_DEAD, x: 105, y: 105, hit_type: 0, life: 0,
            }));
            assert!(r_dup.sounds.is_empty(), "remote class {cls} MSG_DEAD after lethal UnitHit must not double-fire");
        }
    }

    #[test]
    fn monster_voices_have_one_owner_when_move_is_on() {
        assert!(voices_ceded(true, true), "move on: impact_sounds leaves the voices to it");
        assert!(!voices_ceded(true, false), "move off: impact_sounds still plays them");
        assert!(!voices_ceded(false, true), "rollback switch restores the old dispatch");
    }
}

#[cfg(test)]
mod struck_tests {
    use super::*;
    use d2_gs::d2gs::WorldEvent;
    use d2_gs::skill_casts::CastPacket;

    #[test]
    fn hits_and_blocks_name_the_struck_unit() {
        let player = |hit_class| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 5, hit_class, x: 1, y: 1, hit_type: 0, life: 64 });
        for class in [MSG_GET_HIT, MSG_NON_INT_HIT, MSG_BLOCK, MSG_DEATH] {
            assert_eq!(struck_unit(&player(class)), Some((true, 5)), "{class:#x}");
        }
        assert_eq!(struck_unit(&player(MSG_NEUTRAL)), None);
        let minion = WorldEvent::Cast(CastPacket::UnitHit { unit_type: 1, unit_id: 9, message: 0, hit_class: 0, life: 64 });
        assert_eq!(struck_unit(&minion), Some((false, 9)));
    }
}
