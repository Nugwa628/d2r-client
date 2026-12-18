//! Connected-client monster combat voices and skill sounds.
//!
//! Covers the MonSounds voices that `impact_sounds` intentionally left out:
//! - Monster death voice (`monsounds.txt` `DeathSound`, delayed by `DeaDelay` 25 Hz ticks = 40 ms/tick) when a live
//!   monster transitions into `mode::DEATH` (0). Initial `0xAC` assignments of already-dead corpses stay silent.
//! - Monster hit voice (`monsounds.txt` `HitSound`, delayed by `HitDelay` ticks) when a monster enters `mode::GET_HIT`
//!   (3) or `mode::KNOCKBACK` (13).
//! - Monster skill voices (`monsounds.txt` `Skill1`..`Skill4`) when a monster enters `mode::SKILL1`..`mode::SKILL4`
//!   (8..=11), e.g. Fallen Shaman `Skill1 = fallenshaman_resurrect_cast`, Fallen `Skill1 = fallenshaman_resurrect`
//!   (the stand-up revive voice), Fallen `Skill2 = fallen_warcry_1`, Zombie `Skill1 = zombie_raise_1`.
//! - Monster cast start sound (`skills.txt` `stsound`) on `WorldEvent::Cast(CastPacket::OnUnit | AtPoint)` with
//!   `unit_type == 1` (e.g. skill 181 `Resurrect` -> `fallenshaman_resurrect_cast`), deduplicated per
//!   `(unit_id, spawn, sound)` within 250 ms so a Shaman emitting both `0x4C/0x4D` and `mode::SKILL1` plays once.
//!
//! Resolve modes 8..11 using installed monstats.txt, superuniques.txt, monsounds.txt and skills.txt.
//! - Effective `monsounds.txt` row: superunique `MonSound` override first, else `monstats.txt` `UMonSound` for
//!   Unique / SuperUnique monsters when non-empty, else `MonSound`.
//! - D2R parity: HYPOTHESIS (checked against live connected combat with `D2R_CLIENT_SOUND_TRACE=1`).
//!
//! Off switch: `D2R_CLIENT_MONSTER_SOUNDS=0`.

use std::collections::HashMap;
use std::sync::OnceLock;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{MonsterPacket, ServerUnitId, mode};
use d2_gs::skill_casts::CastPacket;

use crate::monsters::{MonsterInstance, MonsterRank, MonsterRegistry};

pub const ENV: &str = "D2R_CLIENT_MONSTER_SOUNDS";
pub const MONSTATS_TXT: &str = d2r_audio::tables::MONSTATS_TXT;
pub const MONSOUNDS_TXT: &str = d2r_audio::tables::MONSOUNDS_TXT;
pub const SUPERUNIQUES_TXT: &str = "data/global/excel/superuniques.txt";
pub const SKILLS_TXT: &str = "data/global/excel/skills.txt";
pub const MISSILES_TXT: &str = "data/global/excel/missiles.txt";

/// Classic 25 Hz tick duration in milliseconds (`DeaDelay` / `HitDelay`).
const TICK_MS: u64 = 40;
/// Same `(unit, spawn, sound)` dedupe window in milliseconds (prevents `0x4C` + `mode::SKILL1` double-fire).
const DEDUPE_MS: u64 = 250;
/// Lightning Enchanted bolt burst lockout (10 frames at 25 Hz = 400 ms, matching `enchant`).
const LE_LOCKOUT_MS: u64 = 400;
/// Cap on remembered mode / dedupe entries before pruning.
const TRACK_CAP: usize = 2048;
/// Unique modifier IDs for FE / LE / CE / Scarab / Teleportation / Suicide bursts (monumod.txt / `enchant`).
const UMOD_FIRE: u8 = 9;
const UMOD_LIGHT: u8 = 17;
const UMOD_COLD: u8 = 18;
const UMOD_SCARAB: u8 = 20;
pub const UMOD_TELEPORT: u8 = 26;
const UMOD_SUICIDE: u8 = 33;

/// 3D weapon/attack sounds for melee hirelings, Shadow clones, and Druid vines whose
/// `monstats.txt` `MissA1` and `monsounds.txt` `Attack1` columns are empty.
pub(crate) fn hireling_melee_swing(monstats_id: &str) -> Option<&'static str> {
    match monstats_id.trim().to_ascii_lowercase().as_str() {
        "act2hire" => Some("weapon_2ht_1"),
        "act3hire" => Some("weapon_1hs_small_1"),
        "act5hire1" | "act5hire2" => Some("weapon_2hs_large_1"),
        "shadowwarrior" | "shadowmaster" => Some("assassin_shadow_kick_1"),
        "plaguepoppy" | "cycleoflife" | "vinecreature" => Some("druidpod_attack_1"),
        _ => None,
    }
}

/// Authentic CASC `sounds.txt` rows for `S2C 0x89` `QuestEvent` handlers (`wire::quest_events`).
pub fn quest_event_sounds(event: crate::wire::quest_events::QuestEvent) -> &'static [&'static str] {
    use crate::wire::quest_events::QuestEvent as Q;
    match event {
        Q::DenOfEvilLightReset => &["quest_raiders_light_shaft"],
        Q::CairnStonesPortal => &["cairn_success"],
        Q::PlaceHoradricStaff => &["quest_horadric_staff_light"],
        Q::RestoreTaintedSun => &["quest_tainted_sun_flash_1"],
        Q::DiabloSpawn => &["monster_diablo_taunt_1"],
        Q::HoradricForge => &["quest_hellforge_smash", "quest_radament_holybolt_1"],
        Q::FreeAnya => &["quest_anyaicevent"],
        Q::NihlathakTransformation => &["quest_nihlathakdeath"],
        Q::WorldstoneShake => &["quest_ancients_statue"],
        _ => &[],
    }
}

/// Invariant: keys strictly on the `monstats.txt` `Id`, never the HD `monsters.json` token, so mod monsters drawn with `ancientbarb1|2|3` HD tokens do not trigger `ancient_death_hd`.
/// Secondary scripted CASC boss & Act V Minion (Eldritch) death audio
/// (delayed to match the death burst after the initial voice, or immediate when `monsounds.txt` `DeathSound` is empty
/// such as `nihlathakboss` -> `quest_nihlathakdeath` and `minion1..8` -> `minion_death_a1`).
pub(crate) fn boss_death_followup(monstats_id: &str) -> Option<(&'static str, u32)> {
    boss_death_followup_for(monstats_id, None)
}

pub(crate) fn boss_death_followup_for(monstats_id: &str, superunique_key: Option<&str>) -> Option<(&'static str, u32)> {
    if superunique_key.is_some_and(|k| k.trim().eq_ignore_ascii_case("siege boss")) {
        // Shenk the Overseer: catapult bombardment boom following `overseer_death_1`.
        return Some(("catapult_hit_1", 25));
    }
    match monstats_id.trim().to_ascii_lowercase().as_str() {
        // With the ported death control (`andariel_death`, `D2R_ANDARIEL_DEATH`), `andariel_fire_end`
        // comes from `andycontrol0` at its client frame 315 (12.6 s, ProgSound of `andycolumnfirebase`), not 1 s after.
        "andariel" if super::andariel_death::on() => None,
        "andariel" | "uberandariel" => Some(("andariel_fire_end", 25)),
        // `diablo_death_schwing_hd` carries its own `sounds.txt` `Delay = 130` ticks (5.2 s into Diablo's 8.2 s death anim).
        "diablo" | "uberdiablo" | "diabloclone" => Some(("diablo_death_schwing", 0)),
        "baalcrab" | "baalcrabstairs" | "uberbaal" => Some(("baal_deathhead_1", 25)),
        "ancientbarb1" | "ancientbarb2" | "ancientbarb3" => Some(("ancient_death_hd", 0)),
        "izual" | "uberizual" => Some(("izual_spirit_appear", 20)),
        "nihlathakboss" => Some(("quest_nihlathakdeath", 0)),
        "radament" => Some(("quest_radament_holybolt_1", 15)),
        // Eldritch the Rectifier (`minion1`) & Act V Enslaved/Minions have blank `monsounds.txt` `DeathSound`,
        // while CASC `sounds.txt` supplies `minion_death_a1` -> `minion_death_a_hd1`.
        "minion1" | "minion2" | "minion3" | "minion4" | "minion5" | "minion6" | "minion7" | "minion8" => {
            Some(("minion_death_a1", 0))
        }
        // Druid Grizzly (`druidbear` has blank `monsounds.txt` `DeathSound`) and Druid Vines (`plaguepoppy`/
        // `cycleoflife`/`vinecreature` have blank `MonSound`) use authentic CASC `druidbear_emerge` / `druidpod_death_1`.
        "druidbear" => Some(("druidbear_emerge", 0)),
        "plaguepoppy" | "cycleoflife" | "vinecreature" => Some(("druidpod_death_1", 0)),
        // Assassin fire sentries (`wakeofdestruction`, `infernosentry`) have blank `monstats.txt` `MonSound`,
        // while CASC `sounds.txt` supplies `turret_death_1` -> `turret_death_hd1..4` for their expiry burst.
        "wakeofdestruction" | "infernosentry" => Some(("turret_death_1", 1)),
        _ => None,
    }
}

/// Act Boss spawn/engagement taunt fallback for Uber bosses whose `monsounds.txt` `Taunt` cell is blank
/// and that do not have a dedicated `0x89` pre-spawn event (`uberdiablo` -> `monster_diablo_taunt_1`).
/// Standard Act IV `diablo` intentionally leaves `monsounds.txt` `Taunt` blank because `monster_diablo_taunt_1`
/// is owned by `S2C 0x89` event `0x0C` (`QuestEvent::DiabloSpawn`) before Diablo materializes.
pub(crate) fn boss_taunt_fallback(monstats_id: &str) -> Option<&'static str> {
    match monstats_id.trim().to_ascii_lowercase().as_str() {
        "uberdiablo" => Some("monster_diablo_taunt_1"),
        _ => None,
    }
}

/// Authentic CASC summon spawn sound fallback for Necromancer golems and Bone Wall / Bone Prison
/// pillars whose `monsounds.txt` `Init` cell is blank despite dedicated `sounds.txt` rows (`golem*_spawn`,
/// `bonewall` `Skill1 = skeleton_raise_1`, `boneprison1..4` `diablo_boneprison_rise`).
pub(crate) fn summon_init_fallback(monstats_id: &str) -> Option<&'static str> {
    match monstats_id.trim().to_ascii_lowercase().as_str() {
        "bloodgolem" => Some("golemblood_spawn"),
        "claygolem" => Some("golemclay_spawn"),
        "irongolem" => Some("golemiron_spawn"),
        "firegolem" => Some("golemfire_spawn"),
        "bonewall" | "necroskeleton" | "necromage" => Some("skeleton_raise_1"),
        "boneprison1" | "boneprison2" | "boneprison3" | "boneprison4" => Some("diablo_boneprison_rise"),
        // Hydra (`Init = object_fire_loop_brazier` is Loop=1), Druid Grizzly, and Druid Vines spawn cues.
        "hydra1" | "hydra2" | "hydra3" => Some("hydra_appear_1"),
        "druidbear" => Some("druidbear_emerge"),
        "plaguepoppy" | "cycleoflife" | "vinecreature" => Some("druidpod_walk1_1"),
        _ => None,
    }
}

/// `monstats.txt` family fallback for spawnable killable Acts III & V monsters whose `MonSound` cell is blank
/// despite having an exact matching `monsounds.txt` family row (`quillbear1..5` -> `quillrat`, `suckernest1..4` ->
/// `crownest`, `demonspawner` -> `evilhut`).
pub(crate) fn monstats_sound_fallback(monstats_id: &str) -> Option<&'static str> {
    match monstats_id.trim().to_ascii_lowercase().as_str() {
        "quillbear1" | "quillbear2" | "quillbear3" | "quillbear4" | "quillbear5" => Some("quillrat"),
        "suckernest1" | "suckernest2" | "suckernest3" | "suckernest4" => Some("crownest"),
        "demonspawner"
        | "minionspawner1"
        | "minionspawner2"
        | "minionspawner3"
        | "minionspawner4"
        | "minionspawner5"
        | "minionspawner6"
        | "minionspawner7"
        | "minionspawner8" => Some("evilhut"),
        _ => None,
    }
}

fn is_oneshot_init(sound: &str) -> bool {
    let low = sound.trim().to_ascii_lowercase();
    // `scimitar_appear_1` (`flyingscimitar.Init`) is `Loop=1` in CASC (`scimitar_appear_hd1`);
    // exclude it alongside `*_loop*` so living monster ambient loops are owned exclusively by `portal_sounds`.
    !low.is_empty() && !low.contains("loop") && low != "scimitar_appear_1"
}

fn hireling_melee_skill_swing(monstats_id: Option<&str>, skill_id: u32) -> Option<&'static str> {
    let m = monstats_id?.trim().to_ascii_lowercase();
    match (m.as_str(), skill_id) {
        // `act2hire` Jab (10) already plays `skills.txt` `stsound = weapon_1ht_1`; only add melee swing
        // fallback for skills whose `skills.txt` weapon swing is blank (Duriel Jab, Act V Barb Bash/Stun/Frenzy).
        ("duriel" | "uberduriel", 10) => Some("weapon_giant_1"), // Duriel Jab melee swing
        ("act5hire1" | "act5hire2", 126 | 139 | 147) => Some("weapon_2hs_large_1"), // Bash, Stun, Frenzy
        _ => None,
    }
}

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonSoundEntry {
    pub attack1: Option<String>,
    pub att1_delay: u32,
    pub weapon1: Option<String>,
    pub wea1_delay: u32,
    pub attack2: Option<String>,
    pub att2_delay: u32,
    pub weapon2: Option<String>,
    pub wea2_delay: u32,
    pub hit: Option<String>,
    pub hit_delay: u32,
    pub death: Option<String>,
    pub death_delay: u32,
    pub init: Option<String>,
    /// `monsounds.txt` `Neutral` idle/alert voice cue and `NeuTime` cooldown in 25 Hz ticks.
    pub neutral: Option<String>,
    pub neu_time: u32,
    /// `monsounds.txt` `Taunt` boss/superunique engagement dialog cue (`vo/eax/boss-dialog_hd`, `Falloff=4`).
    pub taunt: Option<String>,
    pub skill: [Option<String>; 4],
    /// `monsounds.txt` `CvtSk1..3` -> `CvtTgt1..3` (lowercase skill name -> lowercase target slot).
    pub cvt_skills: Vec<(String, String)>,
    /// `monsounds.txt` `CvtMo1..3` -> `CvtTgt1..3` (lowercase mode token e.g. `"sc"` -> lowercase target slot e.g. `"s1"`).
    pub cvt_modes: Vec<(String, String)>,
}

impl MonSoundEntry {
    fn slot_sound(&self, slot: &str) -> Option<(&str, u32)> {
        match slot {
            "a1" => self.attack1.as_deref().map(|s| (s, self.att1_delay)),
            "a2" => self.attack2.as_deref().or(self.attack1.as_deref()).map(|s| (s, self.att2_delay)),
            "s1" => self.skill[0].as_deref().map(|s| (s, 0)),
            "s2" => self.skill[1].as_deref().map(|s| (s, 0)),
            "s3" => self.skill[2].as_deref().map(|s| (s, 0)),
            "s4" => self.skill[3].as_deref().map(|s| (s, 0)),
            _ => None,
        }
    }

    fn converted_mode_sound(&self, mode_code: &str) -> Option<(&str, u32)> {
        for (mo, tgt) in &self.cvt_modes {
            if mo.eq_ignore_ascii_case(mode_code) {
                return self.slot_sound(tgt);
            }
        }
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SkillSoundRow {
    skill_name: String,
    anim: Option<String>,
    stsound: Option<String>,
    stsoundclass: Option<String>,
    dosound: Option<String>,
    dosound_a: Option<String>,
    tgtsound: Option<String>,
    srvdofunc: i32,
    srvmissile: Option<String>,
    srvmissilea: Option<String>,
    cltmissile: Option<String>,
    cltmissilea: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MonRangedRow {
    miss_a1: Option<String>,
    miss_a2: Option<String>,
    miss_c: Option<String>,
    miss_s1: Option<String>,
    miss_s2: Option<String>,
    miss_s3: Option<String>,
    miss_s4: Option<String>,
    chain_offset: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonsterSoundTables {
    /// lowercase monstats `Id` -> (MonSound, UMonSound)
    monstats: HashMap<String, (Option<String>, Option<String>)>,
    /// lowercase monstats `Id` -> MissA1 / MissA2 / BaseId chain offset
    mon_ranged: HashMap<String, MonRangedRow>,
    /// Lowercase monstats `Id` -> 2-char COF `Code` token for `animdata.d2`.
    mon_codes: HashMap<String, String>,
    /// lowercase superuniques `Superunique` -> MonSound override
    superuniques: HashMap<String, String>,
    /// lowercase monsounds `Id` -> entry
    monsounds: HashMap<String, MonSoundEntry>,
    /// skills.txt `*Id` -> sound & missile columns
    skills: HashMap<u32, SkillSoundRow>,
    /// lowercase missiles.txt `Missile` -> `TravelSound`
    missile_travel: HashMap<String, String>,
    /// lowercase missiles.txt `Missile` -> `HitSound`
    missile_hit: HashMap<String, String>,
    /// lowercase missiles.txt `Missile` -> `Vel`
    missile_vel: HashMap<String, i32>,
    /// lowercase missiles.txt `Missile` -> `*ID`
    missile_ids: HashMap<String, i32>,
    /// missiles.txt `*ID` -> lowercase `Missile`
    missiles_by_id: HashMap<i32, String>,
    /// Optional parsed `animdata.d2` override (falls back to `AnimData::installed()` when None).
    anim_override: Option<crate::cast_sounds::AnimData>,
}

/// Count `NextInClass` steps from `base` to `id`. Use zero when the chain does not contain `id`.
fn chain_index(next_in_class: &HashMap<String, String>, base: &str, id: &str) -> i32 {
    let mut at = base;
    for step in 0..=next_in_class.len() {
        if at == id {
            return step as i32;
        }
        match next_in_class.get(at) {
            Some(next) if next != at => at = next,
            _ => break,
        }
    }
    0
}

impl MonsterSoundTables {
    pub fn parse(
        monstats_bytes: &[u8],
        monsounds_bytes: &[u8],
        superuniques_bytes: Option<&[u8]>,
        skills_bytes: Option<&[u8]>,
        missiles_bytes: Option<&[u8]>,
    ) -> Result<Self, String> {
        let ms = d2r_audio::tables::Tsv::parse(monstats_bytes);
        if !ms.has("Id") || !ms.has("MonSound") {
            return Err(format!("{MONSTATS_TXT}: missing Id / MonSound column"));
        }
        let has_umon = ms.has("UMonSound");
        let has_base = ms.has("BaseId");
        let has_hc = ms.has("hcIdx");
        let has_a1 = ms.has("MissA1");
        let has_a2 = ms.has("MissA2");
        let has_c = ms.has("MissC");
        let has_s1 = ms.has("MissS1");
        let has_s2 = ms.has("MissS2");
        let has_s3 = ms.has("MissS3");
        let has_s4 = ms.has("MissS4");
        let has_code = ms.has("Code");
        let mut base_idx: HashMap<String, i32> = HashMap::new();
        for (idx, r) in ms.rows.iter().enumerate() {
            let id = ms.get(r, "Id").trim();
            if id.is_empty() {
                continue;
            }
            let hc = if has_hc { ms.int(r, "hcIdx") as i32 } else { idx as i32 };
            base_idx.insert(id.to_ascii_lowercase(), hc);
        }
        // Compute missile offsets by following monstats `NextInClass` from `BaseId`.
        // Use row distance only for tables without `NextInClass`.
        let next_in_class: Option<HashMap<String, String>> = ms.has("NextInClass").then(|| {
            ms.rows
                .iter()
                .filter_map(|r| {
                    let id = ms.get(r, "Id").trim();
                    let next = ms.get(r, "NextInClass").trim();
                    (!id.is_empty() && !next.is_empty()).then(|| (id.to_ascii_lowercase(), next.to_ascii_lowercase()))
                })
                .collect()
        });
        let mut monstats = HashMap::new();
        let mut mon_ranged = HashMap::new();
        let mut mon_codes = HashMap::new();
        for (idx, r) in ms.rows.iter().enumerate() {
            let id = ms.get(r, "Id").trim();
            if id.is_empty() {
                continue;
            }
            let lower = id.to_ascii_lowercase();
            let normal = {
                let s = ms.get(r, "MonSound").trim();
                (!s.is_empty()).then(|| s.to_ascii_lowercase())
            };
            let unique = has_umon.then(|| ms.get(r, "UMonSound").trim()).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
            monstats.insert(lower.clone(), (normal, unique));
            let hc = if has_hc { ms.int(r, "hcIdx") as i32 } else { idx as i32 };
            let base = if has_base {
                let b = ms.get(r, "BaseId").trim();
                if b.is_empty() { lower.clone() } else { b.to_ascii_lowercase() }
            } else {
                lower.clone()
            };
            let chain_offset = match &next_in_class {
                Some(next) => chain_index(next, &base, &lower),
                None => (hc - base_idx.get(&base).copied().unwrap_or(hc)).max(0),
            };
            let opt_miss = |has: bool, col: &str| {
                has.then(|| ms.get(r, col).trim())
                    .filter(|v| !v.is_empty() && *v != "0")
                    .map(str::to_ascii_lowercase)
            };
            if has_code {
                let code = ms.get(r, "Code").trim().to_ascii_uppercase();
                if code.len() == 2 {
                    mon_codes.insert(lower.clone(), code);
                }
            }
            mon_ranged.insert(
                lower,
                MonRangedRow {
                    miss_a1: opt_miss(has_a1, "MissA1"),
                    miss_a2: opt_miss(has_a2, "MissA2"),
                    miss_c: opt_miss(has_c, "MissC"),
                    miss_s1: opt_miss(has_s1, "MissS1"),
                    miss_s2: opt_miss(has_s2, "MissS2"),
                    miss_s3: opt_miss(has_s3, "MissS3"),
                    miss_s4: opt_miss(has_s4, "MissS4"),
                    chain_offset,
                },
            );
        }

        let snd = d2r_audio::tables::Tsv::parse(monsounds_bytes);
        if !snd.has("Id") || !snd.has("HitSound") || !snd.has("HitDelay") || !snd.has("DeathSound") || !snd.has("DeaDelay") {
            return Err(format!("{MONSOUNDS_TXT}: missing required columns"));
        }
        let mut monsounds = HashMap::new();
        for r in &snd.rows {
            let id = snd.get(r, "Id").trim();
            if id.is_empty() {
                continue;
            }
            let opt = |col: &str| {
                if !snd.has(col) {
                    return None;
                }
                let v = snd.get(r, col).trim();
                (!v.is_empty()).then(|| v.to_owned())
            };
            let delay = |col: &str| if snd.has(col) { snd.int(r, col).clamp(0, 25) as u32 } else { 0 };
            let mut cvt_skills = Vec::new();
            let mut cvt_modes = Vec::new();
            for n in 1..=3 {
                let mo_col = format!("CvtMo{n}");
                let sk_col = format!("CvtSk{n}");
                let tgt_col = format!("CvtTgt{n}");
                if let Some(tgt) = opt(&tgt_col) {
                    let tgt_low = tgt.to_ascii_lowercase();
                    if let Some(sk_name) = opt(&sk_col) {
                        cvt_skills.push((sk_name.to_ascii_lowercase(), tgt_low));
                    } else if let Some(mo_name) = opt(&mo_col) {
                        cvt_modes.push((mo_name.to_ascii_lowercase(), tgt_low));
                    }
                }
            }
            let neutral = opt("Neutral").filter(|s| !s.eq_ignore_ascii_case("diablo_neutral_1"));
            let neu_time = if snd.has("NeuTime") { snd.int(r, "NeuTime").clamp(0, 2000) as u32 } else { 0 };
            monsounds.insert(
                id.to_ascii_lowercase(),
                MonSoundEntry {
                    attack1: opt("Attack1"),
                    att1_delay: delay("Att1Del"),
                    weapon1: opt("Weapon1"),
                    wea1_delay: delay("Wea1Del"),
                    attack2: opt("Attack2"),
                    att2_delay: delay("Att2Del"),
                    weapon2: opt("Weapon2"),
                    wea2_delay: delay("Wea2Del"),
                    hit: opt("HitSound"),
                    hit_delay: delay("HitDelay"),
                    death: opt("DeathSound"),
                    death_delay: delay("DeaDelay"),
                    init: opt("Init"),
                    neutral,
                    neu_time,
                    taunt: opt("Taunt"),
                    skill: [opt("Skill1"), opt("Skill2"), opt("Skill3"), opt("Skill4")],
                    cvt_skills,
                    cvt_modes,
                },
            );
        }

        let mut superuniques = HashMap::new();
        if let Some(bytes) = superuniques_bytes {
            let su = d2r_audio::tables::Tsv::parse(bytes);
            if su.has("Superunique") && su.has("MonSound") {
                for r in &su.rows {
                    let key = su.get(r, "Superunique").trim();
                    let sound = su.get(r, "MonSound").trim();
                    if !key.is_empty() && !sound.is_empty() {
                        superuniques.insert(key.to_ascii_lowercase(), sound.to_ascii_lowercase());
                    }
                }
            }
        }

        let mut skills = HashMap::new();
        if let Some(bytes) = skills_bytes {
            let sk = d2r_audio::tables::Tsv::parse(bytes);
            if sk.has("*Id") {
                let opt = |r: &Vec<String>, col: &str, lower: bool| {
                    if !sk.has(col) {
                        return None;
                    }
                    let v = sk.get(r, col).trim();
                    (!v.is_empty()).then(|| if lower { v.to_ascii_lowercase() } else { v.to_owned() })
                };
                let has_dof = sk.has("srvdofunc");
                let has_name = sk.has("skill");
                for r in &sk.rows {
                    let Ok(id) = u32::try_from(sk.int(r, "*Id")) else { continue };
                    let skill_name = if has_name { sk.get(r, "skill").trim().to_ascii_lowercase() } else { String::new() };
                    let row = SkillSoundRow {
                        skill_name,
                        anim: opt(r, "anim", false),
                        stsound: opt(r, "stsound", false),
                        stsoundclass: opt(r, "stsoundclass", false),
                        dosound: opt(r, "dosound", false),
                        dosound_a: opt(r, "dosound a", false),
                        tgtsound: opt(r, "tgtsound", false),
                        srvdofunc: if has_dof { sk.int(r, "srvdofunc") as i32 } else { 0 },
                        srvmissile: opt(r, "srvmissile", true),
                        srvmissilea: opt(r, "srvmissilea", true),
                        cltmissile: opt(r, "cltmissile", true),
                        cltmissilea: opt(r, "cltmissilea", true),
                    };
                    if row.stsound.is_some()
                        || row.stsoundclass.is_some()
                        || row.dosound.is_some()
                        || row.dosound_a.is_some()
                        || row.tgtsound.is_some()
                        || row.srvmissile.is_some()
                        || row.srvmissilea.is_some()
                        || row.cltmissile.is_some()
                        || row.cltmissilea.is_some()
                    {
                        skills.insert(id, row);
                    }
                }
            }
        }

        let mut missile_travel = HashMap::new();
        let mut missile_hit = HashMap::new();
        let mut missile_vel = HashMap::new();
        let mut missile_ids = HashMap::new();
        let mut missiles_by_id = HashMap::new();
        if let Some(bytes) = missiles_bytes {
            let mt = d2r_audio::tables::Tsv::parse(bytes);
            if mt.has("Missile") {
                let has_id = mt.has("*ID");
                let has_ts = mt.has("TravelSound");
                let has_hs = mt.has("HitSound");
                let has_vel = mt.has("Vel");
                for r in &mt.rows {
                    let m = mt.get(r, "Missile").trim();
                    if m.is_empty() {
                        continue;
                    }
                    let lower = m.to_ascii_lowercase();
                    if has_id {
                        let id = mt.int(r, "*ID") as i32;
                        missile_ids.insert(lower.clone(), id);
                        missiles_by_id.insert(id, lower.clone());
                    }
                    if has_ts {
                        let ts = mt.get(r, "TravelSound").trim();
                        if !ts.is_empty() {
                            missile_travel.insert(lower.clone(), ts.to_owned());
                        }
                    }
                    if has_hs {
                        let hs = mt.get(r, "HitSound").trim();
                        if !hs.is_empty() {
                            missile_hit.insert(lower.clone(), hs.to_owned());
                        }
                    }
                    if has_vel {
                        let vel = mt.int(r, "Vel") as i32;
                        if vel > 0 {
                            missile_vel.insert(lower, vel);
                        }
                    }
                }
            }
        }

        Ok(Self { monstats, mon_ranged, mon_codes, superuniques, monsounds, skills, missile_travel, missile_hit, missile_vel, missile_ids, missiles_by_id, anim_override: None })
    }

    pub fn with_anim(mut self, anim: crate::cast_sounds::AnimData) -> Self {
        self.anim_override = Some(anim);
        self
    }

    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static TABLES: OnceLock<Option<MonsterSoundTables>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        TABLES
            .get_or_init(|| {
                let monstats = match CatalogFiles::read(files, MONSTATS_TXT) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("monster sounds: silent ({MONSTATS_TXT}: {e})");
                        return None;
                    }
                };
                let monsounds = match CatalogFiles::read(files, MONSOUNDS_TXT) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("monster sounds: silent ({MONSOUNDS_TXT}: {e})");
                        return None;
                    }
                };
                let superuniques = CatalogFiles::read(files, SUPERUNIQUES_TXT).ok();
                let skills = CatalogFiles::read(files, SKILLS_TXT).ok();
                let missiles = CatalogFiles::read(files, MISSILES_TXT).ok();
                match Self::parse(&monstats, &monsounds, superuniques.as_deref(), skills.as_deref(), missiles.as_deref()) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        eprintln!("monster sounds: silent ({e})");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// Effective `monsounds.txt` entry for a monster unit (superunique override -> unique `UMonSound` -> `MonSound` ->
    /// `monstats_sound_fallback`).
    pub fn entry(&self, monstats_id: &str, is_unique: bool, superunique_key: Option<&str>) -> Option<&MonSoundEntry> {
        if let Some(key) = superunique_key.and_then(|k| self.superuniques.get(&k.to_ascii_lowercase())) {
            if let Some(e) = self.monsounds.get(key) {
                return Some(e);
            }
        }
        let lower = monstats_id.to_ascii_lowercase();
        let key = self
            .monstats
            .get(&lower)
            .and_then(|(normal, unique)| if is_unique { unique.as_deref().or(normal.as_deref()) } else { normal.as_deref() })
            .or_else(|| monstats_sound_fallback(&lower))?;
        self.monsounds.get(key)
    }

    /// Resolved `monsounds.txt` `Taunt` cue (with `boss_taunt_fallback` for UberDiablo).
    pub fn taunt_sound<'a>(
        &'a self,
        monstats_id: &str,
        is_unique: bool,
        superunique_key: Option<&str>,
    ) -> Option<&'a str> {
        self.entry(monstats_id, is_unique, superunique_key)
            .and_then(|e| e.taunt.as_deref())
            .or_else(|| boss_taunt_fallback(monstats_id))
    }

    pub fn skill_stsound(&self, skill_id: u32) -> Option<&str> {
        self.skills.get(&skill_id)?.stsound.as_deref()
    }

    fn chained_missile<'a>(&'a self, base_missile: &'a str, offset: i32) -> &'a str {
        if offset > 0 {
            if let Some(&base_id) = self.missile_ids.get(base_missile) {
                // Clamp chained `srvdofunc == 85` missiles (`unholybolt1..4`, `shafire1..5`) within the
                // same numbered family prefix so `unraveler5` (Baal Wave 2 Achmel, `chain_offset = 4`) and Act V
                // guest variants never overshoot into unrelated `missiles.txt` rows (`sanctuarycenter`, `magicarrow`).
                let stem = base_missile.trim_end_matches(|c: char| c.is_ascii_digit());
                let mut best = base_missile;
                for step in 1..=offset {
                    let Some(cand) = self.missiles_by_id.get(&(base_id + step)) else { break };
                    if !stem.is_empty() && cand.starts_with(stem) && cand[stem.len()..].chars().all(|c| c.is_ascii_digit()) {
                        best = cand.as_str();
                    } else {
                        break;
                    }
                }
                return best;
            }
        }
        base_missile
    }

    fn resolve_skill_missile<'a>(&'a self, skill_id: u32, monstats_id: Option<&str>, necromage_elem: Option<usize>) -> Option<&'a str> {
        // Chilling Armor (60) is a self-buff whose `srvmissile = icebolt` only fires on later ranged
        // retaliation, NOT on buff cast (avoids fake `sorceress_icebolt_1` loop + `impact_cold_1` on Iron Wolf buff).
        if skill_id == 60 {
            return None;
        }
        let sk = self.skills.get(&skill_id)?;
        let offset = monstats_id
            .and_then(|m| self.mon_ranged.get(&m.to_ascii_lowercase()))
            .map_or(0, |r| r.chain_offset);
        if skill_id == 338 {
            const MAGE_MISSILES: [&str; 4] = ["necromage1", "necromage2", "necromage3", "necromage4"];
            Some(MAGE_MISSILES[necromage_elem.unwrap_or(2).min(3)])
        } else if matches!(sk.srvdofunc, 85 | 132) {
            // For srvdofunc 132 add the caster's chain index to `srvmissilea` so imp1..imp5 use impmiss21..impmiss25.
            sk.srvmissilea.as_deref().map(|b| self.chained_missile(b, offset))
        } else {
            sk.srvmissile
                .as_deref()
                .or(sk.srvmissilea.as_deref())
                .or(sk.cltmissile.as_deref())
                .or(sk.cltmissilea.as_deref())
        }
    }

    /// The missiles.txt row a monster's server skill cast fires, as the sound tables
    /// resolve it (chained handlers 85 / 132 by the caster's monster chain index).
    pub fn skill_missile(&self, skill_id: u32, monstats_id: Option<&str>) -> Option<&str> {
        self.resolve_skill_missile(skill_id, monstats_id, None)
    }

    /// Data-driven `skills.txt` cast sounds separated into cast-start (`is_action == false`: `stsound`)
    /// vs action-frame release (`is_action == true`: `dosound` and missile `TravelSound`) so cast release sounds
    /// align with the monster's `animdata.d2` COF action frame (`<mon_code><skill.anim>HTH`).
    pub fn skill_cast_timed_sounds_elem<'a>(
        &'a self,
        skill_id: u32,
        monstats_id: Option<&str>,
        necromage_elem: Option<usize>,
    ) -> Vec<(&'a str, bool)> {
        let mut out: Vec<(&'a str, bool)> = Vec::new();
        let mut push = |s: &'a str, is_action: bool| {
            if !s.is_empty() && !out.iter().any(|(x, _)| x.eq_ignore_ascii_case(s)) {
                out.push((s, is_action));
            }
        };
        // CASC skills whose `stsound` is blank (or redirects to a 0-volume HD row) despite dedicated boss/superunique cues:
        // - `Charge` (107, Duriel & Pindleskin): `paladin_charge` redirects to `paladin_charge_hd` (Vol 0/0); use audible `paladin_charge_hd_dupe`.
        // - `Baal Taunt` (284): `monster_baal_taunt_1` (`baallaugh1.flac`).
        // - `Baal Corpse Explode` (285): `necromancer_corpseexp_1`.
        // - `Cry Help` (290, Shenk): `overseer_attract_1`; `Healing Vortex` (291, Shenk): `overseer_healcast_1`.
        // - `Self-resurrect` (293, Pindleskin): `reanimatedhorde_getup_1`.
        // - `Overseer Whip` (295, Shenk & Nihlathak): `overseer_whipcrack_1`.
        // - `MinionSpawner` (302, Nihlathak Ice Spawn summon): `overseer_attract_1`.
        // - `Baal Tentacle` (315): `baal_summon`; `Baal Teleport` (329): `baal_teleport`.
        // - `MonCurseCast` (212, Oblivion Knight), `Defense Curse` (309), `Blood Mana` (310): `necromancer_curse_cast`.
        // - Assassin fire sentries: `Wake Of Destruction Sentry` (281) -> `wake_of_fire_cast_hd`,
        //   `mon inferno sentry` (311) -> `turret_inferno_cast_hd` (`wakeofdestruction/animation/combined.timelines`).
        match skill_id {
            107 | 352 => push("paladin_charge_hd_dupe", false),
            281 => push("wake_of_fire_cast_hd", false),
            284 => push("monster_baal_taunt_1", false),
            285 => push("necromancer_corpseexp_1", true),
            290 | 302 => push("overseer_attract_1", false),
            291 => push("overseer_healcast_1", false),
            293 => push("reanimatedhorde_getup_1", false),
            295 => push("overseer_whipcrack_1", true),
            311 => push("turret_inferno_cast_hd", false),
            315 => push("baal_summon", false),
            329 => push("baal_teleport", false),
            212 | 309 | 310 => push("necromancer_curse_cast", false),
            _ => {}
        }
        let Some(sk) = self.skills.get(&skill_id) else {
            return out;
        };
        if let Some(s) = sk.stsound.as_deref() {
            // Skip `paladin_charge` (Vol 0/0 HD redirect, replaced by `paladin_charge_hd_dupe`) and
            // `baal_coldtrailcast` (`none.flac` in CASC; Baal Hoarfrost plays audible `baal_coldtrail`).
            if !(skill_id == 107 && s.eq_ignore_ascii_case("paladin_charge"))
                && !(skill_id == 318 && s.eq_ignore_ascii_case("baal_coldtrailcast"))
            {
                push(s, false);
            }
        } else if monstats_id.is_some_and(|m| {
            matches!(
                m.trim().to_ascii_lowercase().as_str(),
                "act5hire1"
                    | "act5hire2"
                    | "ancientbarb1"
                    | "ancientbarb2"
                    | "ancientbarb3"
                    | "colbarbwhirl"
                    | "colbarbthrow"
                    | "colbarbfrenzy"
            )
        }) {
            if let Some(s) = sk.stsoundclass.as_deref() {
                push(s, false);
            }
        }
        if let Some(s) = sk.dosound.as_deref() {
            push(s, true);
        }
        if let Some(s) = sk.dosound_a.as_deref() {
            push(s, true);
        }
        if let Some(s) = sk.tgtsound.as_deref() {
            push(s, true);
        }
        // Assassin trap skills (Wake of Fire 281, BoltSentry 306, mon inferno sentry 311, mon death sentry 312,
        // sentry lightning 313, death sentry ltng 324) own their bounded missile TravelSound / HitEvent loops in
        // `castapi::trap` (`host_cast_missiles`) with exact compound joining and flight stop timers; skip duplicating
        // their `TravelSound` here.
        if !matches!(skill_id, 281 | 306 | 311 | 312 | 313 | 324)
            && let Some(m) = self.resolve_skill_missile(skill_id, monstats_id, necromage_elem)
        {
            if let Some(ts) = self.missile_travel.get(m) {
                push(ts.as_str(), true);
            }
        }
        // `DiabWall` (197) names `diabwallmaker` (blank TravelSound); its visible `diabwall` trail plays `diablo_firewall`.
        if skill_id == 197 {
            if let Some(ts) = self.missile_travel.get("diabwall") {
                push(ts.as_str(), true);
            }
        }
        // `VampireFirewall` (170), `PrimeFirewall` (188), `CountessFirewall` (321) name `vampirefirewallmaker` /
        // `countessfirewallmaker` (blank TravelSound); their visible `vampirefirewall` plays `object_fire_loop_magic`.
        if matches!(skill_id, 170 | 188 | 321) {
            if let Some(ts) = self.missile_travel.get("vampirefirewall") {
                push(ts.as_str(), true);
            }
        }
        out
    }

    /// `skills.txt` `anim` COF mode for `skill_id` (`A1`, `A2`, `SC`, `S1`..`S4`), defaulting to `"SC"`.
    pub fn skill_anim_mode(&self, skill_id: u32) -> &str {
        self.skills.get(&skill_id).and_then(|s| s.anim.as_deref()).unwrap_or("SC")
    }

    /// COF action mode for monster `monstats_id` casting `skill_id`.
    /// Iron Wolf (`act3hire`) casts Inferno (41) in `hireling.txt` Mode1 = 7 (`SC`, `IWSC1HS` frame 7),
    /// rather than `skills.txt` `anim = SQ` which would fall through to melee `IWA11HS` (frame 6).
    pub fn skill_cast_anim_mode(&self, skill_id: u32, monstats_id: Option<&str>) -> &str {
        if skill_id == 41 && monstats_id.is_some_and(|m| m.trim().eq_ignore_ascii_case("act3hire")) {
            return "SC";
        }
        self.skill_anim_mode(skill_id)
    }

    /// Data-driven `skills.txt` `stsound`, `dosound`, and resolved missile `TravelSound` for a monster skill cast.
    /// For `NecromageMissile` (338), `necromage_elem` (`0=pos, 1=cld, 2=fir, 3=lht`) picks `necromage1..4`.
    pub fn skill_cast_sounds_elem<'a>(&'a self, skill_id: u32, monstats_id: Option<&str>, necromage_elem: Option<usize>) -> Vec<&'a str> {
        self.skill_cast_timed_sounds_elem(skill_id, monstats_id, necromage_elem).into_iter().map(|(s, _)| s).collect()
    }

    /// For monster caster skills whose `skills.txt` `stsound` is blank
    /// (e.g. `160 ShamanFire`, `355 ShamanFireEx`, `333 VampireMissile`, `334 MephistoMissile`, `335 DoomKnightMissile`,
    /// `345 SuccubusBolt`, `299 Imp Fire Missile`), resolve the monster's `monsounds.txt` vocalization via `CvtSk`/`CvtTgt`
    /// or `Attack2`/`Attack1` (`fallenshaman_attack_1` with `Att2Del = 3` for Fallen Shaman).
    pub fn skill_monster_voice<'a>(
        &'a self,
        skill_id: u32,
        monstats_id: &str,
        is_unique: bool,
        superunique_key: Option<&str>,
    ) -> Option<(&'a str, u32)> {
        let sk = self.skills.get(&skill_id)?;
        if sk.stsound.is_some() {
            return None;
        }
        let entry = self.entry(monstats_id, is_unique, superunique_key)?;
        if !sk.skill_name.is_empty() {
            for (cvt_sk, cvt_tgt) in &entry.cvt_skills {
                if cvt_sk == &sk.skill_name {
                    return entry.slot_sound(cvt_tgt);
                }
            }
        }
        // Check `CvtMo1..3` mode conversions (e.g. Vampire `CvtMo1=SC -> S1 = vampire_cast`) before Attack2 fallback.
        if let Some(mode_code) = sk.anim.as_deref()
            && let Some(converted) = entry.converted_mode_sound(mode_code)
        {
            return Some(converted);
        }
        if let Some(converted) = entry.converted_mode_sound("sc") {
            return Some(converted);
        }
        entry.attack2.as_deref().or(entry.attack1.as_deref()).map(|s| (s, entry.att2_delay))
    }

    /// Resolved `missiles.txt` `(HitSound, Vel)` for a monster skill
    /// projectile (e.g. `ShamanFire` -> `shafire1` -> `("sorceress_firebolt_impact_1", 12)`).
    pub fn skill_missile_hit<'a>(
        &'a self,
        skill_id: u32,
        monstats_id: Option<&str>,
        necromage_elem: Option<usize>,
    ) -> Option<(&'a str, i32)> {
        let m = self.resolve_skill_missile(skill_id, monstats_id, necromage_elem)?;
        let hit = self.missile_hit.get(m)?.as_str();
        let vel = self.missile_vel.get(m).copied().unwrap_or(12);
        Some((hit, vel))
    }

    /// Convenience wrapper for `skill_cast_sounds_elem` without a Skeleton Mage element override.
    pub fn skill_cast_sounds<'a>(&'a self, skill_id: u32, monstats_id: Option<&str>) -> Vec<&'a str> {
        self.skill_cast_sounds_elem(skill_id, monstats_id, None)
    }

    /// Resolve the `data/global/animdata.d2` action trigger tick for monster
    /// `monstats_id` in COF mode (`A1`, `A2`, `SC`, `S1`..`S4`), falling back to `default_ticks` when offline.
    pub fn anim_action_ticks(&self, monstats_id: &str, cof_mode: &str, default_ticks: u32) -> u32 {
        self.anim_action_ticks_at(monstats_id, cof_mode, default_ticks, 100)
    }

    pub fn anim_action_ticks_at(
        &self,
        monstats_id: &str,
        cof_mode: &str,
        default_ticks: u32,
        rate_percent: u32,
    ) -> u32 {
        let Some(code) = self.mon_codes.get(&monstats_id.to_ascii_lowercase()) else {
            return default_ticks;
        };
        let ticks = match &self.anim_override {
            Some(ad) => ad.monster_action_ticks_at(code, cof_mode, rate_percent),
            None => crate::cast_sounds::AnimData::installed()
                .and_then(|ad| ad.monster_action_ticks_at(code, cof_mode, rate_percent)),
        };
        ticks.unwrap_or(default_ticks)
    }

    /// `missiles.txt` `TravelSound` of a monster's ranged `MissA1` (ATTACK1), `MissA2` (ATTACK2), `MissC` (CAST,
    /// e.g. Gloam / Burning Soul `willowisp1..5` `willowisplightningbolt` -> `monster_lightning_1`), or `MissS1..S4`
    /// (SKILL1..SKILL4, e.g. Travincal Council / Bartuc `highpriestlightning` -> `monster_lightning_1`).
    pub fn ranged_attack_sound(&self, monstats_id: &str, monmode: u8) -> Option<&str> {
        let missile = self.ranged_missile(monstats_id, monmode)?;
        self.missile_travel.get(missile).map(String::as_str)
    }

    /// The monstats `MissA1` / `MissA2` / `MissC` / `MissS1..S4` row of a monster's
    /// ranged attack mode (`0x6B` / `0x6C`).
    pub fn ranged_missile(&self, monstats_id: &str, monmode: u8) -> Option<&str> {
        let row = self.mon_ranged.get(&monstats_id.to_ascii_lowercase())?;
        Some(match monmode {
            mode::ATTACK1 => row.miss_a1.as_deref()?,
            mode::ATTACK2 => row.miss_a2.as_deref()?,
            mode::CAST => row.miss_c.as_deref()?,
            mode::SKILL1 => row.miss_s1.as_deref()?,
            mode::SKILL2 => row.miss_s2.as_deref()?,
            mode::SKILL3 => row.miss_s3.as_deref()?,
            mode::SKILL4 => row.miss_s4.as_deref()?,
            _ => return None,
        })
    }

    /// `missiles.txt` `TravelSound` lookup for a missile row name (e.g. `chargedbolt` ->
    /// `sorceress_chargedbolt_1`, `fireball` -> `sorceress_fireball_1`); live connected playback runs through
    /// `d2r-render`'s hosted `sound` engine, while this helper verifies CASC table parity in unit/PCM tests.
    #[cfg(test)]
    pub fn missile_travel_sound(&self, missile: &str) -> Option<&str> {
        self.missile_travel.get(&missile.trim().to_ascii_lowercase()).map(String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PendingCue {
    due_ms: u64,
    owner: Option<ServerUnitId>,
    sound: String,
    emitter: Option<[f32; 2]>,
    loop_ms: Option<u64>,
}

/// Pure decision returned by [`MonsterSounds::decide`] (testable without an audio device).
#[derive(Clone, Debug, PartialEq)]
pub struct SoundDecision {
    pub sound: String,
    pub delay_ticks: u32,
    pub emitter: Option<[f32; 2]>,
}

/// The 1.14d server sends monster taunts as 0x2C event 16. D2R uses event 17.
pub const UNIT_EVENT_TAUNT: u16 = 16;

/// `D2R_TAUNT_ON_ASSIGN=1` restores the earlier taunt on the 0xAC assign and on the first combat mode
/// (retail plays it on aggro, from the server event, so both are off by default).
pub(crate) fn taunt_on_assign() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TAUNT_ON_ASSIGN").is_ok_and(|v| v == "1"))
}

/// Snapshot of one monster unit needed for sound resolution.
#[derive(Clone, Debug)]
pub struct UnitSoundInfo<'a> {
    pub spawn: u32,
    pub mode: u8,
    pub position: Position,
    pub monstats_id: Option<&'a str>,
    pub is_unique: bool,
    pub superunique_key: Option<&'a str>,
    pub umods: &'a [u8],
    /// Skeleton Mage (`necromage`) element index (`0=pos, 1=cld, 2=fir, 3=lht`) from `0xAC` parts.
    pub necromage_elem: Option<usize>,
    /// Native hireling animation rates (`None` in classic 1.14d and for non-hirelings).
    pub hireling_anim_rates: Option<crate::monsters::HirelingAnimRates>,
}

#[derive(Default)]
pub struct MonsterSounds {
    last_mode: HashMap<(ServerUnitId, u32), u8>,
    recent: HashMap<(ServerUnitId, u32, String), u64>,
    last_le_ms: HashMap<(ServerUnitId, u32), u64>,
    /// Per-unit `monsounds.txt` `Neutral` idle sound cooldown timestamp (`NeuTime` >= 150 ticks = 6 s).
    last_neutral_ms: HashMap<(ServerUnitId, u32), u64>,
    /// Per-sound-row throttle (2.5 s) so a camp of 15 walking Fallen emits one idle cue instead of 15 at once.
    last_neutral_row_ms: HashMap<String, u64>,
    /// Per-sound-row 120 ms burst throttle for multi-pillar Bone Wall / Bone Prison `Assign` rise cues.
    last_init_burst_ms: HashMap<String, u64>,
    /// Act Bosses / Superuniques whose one-time encounter `Taunt` has already played for `(unit_id, spawn)`.
    taunt_played: std::collections::HashSet<(ServerUnitId, u32)>,
    pending: Vec<PendingCue>,
    /// Active bounded `Loop=1` monster missile travel voices `(owner_unit, voice_id, stop_at_ms)`
    /// (`monster_lightning_1`, `diablo_laser`, `diablo_firecircle`, `diablo_firewall`, `mephisto_orb`,
    /// `druid_arcticblast`, `monster_bonespirit`, `sorceress_chargedbolt_1`), auto-stopped on owner death/removal,
    /// flight expiry, and act changes so zero lightning/missile loops ever linger after killing monsters.
    active_loops: Vec<(Option<ServerUnitId>, u64, u64)>,
}

impl MonsterSounds {
    /// Stop all active monster `Loop=1` voices cleanly on act load or world reset.
    pub fn stop_all_loops(&mut self, sounds: &mut crate::item_sounds::ItemSounds) {
        for (_, voice, _) in self.active_loops.drain(..) {
            sounds.stop_voice(voice);
        }
    }

    pub fn reset_act(&mut self) {
        self.last_mode.clear();
        self.recent.clear();
        self.last_le_ms.clear();
        self.last_neutral_ms.clear();
        self.last_neutral_row_ms.clear();
        self.last_init_burst_ms.clear();
        self.taunt_played.clear();
        self.pending.clear();
    }

    fn allow_play(&mut self, key: (ServerUnitId, u32), sound: &str, now_ms: u64) -> bool {
        if self.recent.len() > TRACK_CAP {
            self.recent.retain(|_, &mut t| now_ms.saturating_sub(t) < DEDUPE_MS * 4);
        }
        let full = (key.0, key.1, sound.to_owned());
        if let Some(&prev_ms) = self.recent.get(&full) {
            if now_ms.saturating_sub(prev_ms) < DEDUPE_MS {
                return false;
            }
        }
        self.recent.insert(full, now_ms);
        true
    }

    fn allow_le_burst(&mut self, key: (ServerUnitId, u32), now_ms: u64) -> bool {
        if self.last_le_ms.len() > TRACK_CAP {
            self.last_le_ms.retain(|_, &mut t| now_ms.saturating_sub(t) < LE_LOCKOUT_MS * 4);
        }
        if let Some(&prev_ms) = self.last_le_ms.get(&key) {
            if now_ms.saturating_sub(prev_ms) < LE_LOCKOUT_MS {
                return false;
            }
        }
        self.last_le_ms.insert(key, now_ms);
        true
    }

    /// Dedupe gate for a Teleportation Unique Boss (`uMod 26`) `0x15` warp or monster teleport skill cast
    /// (`54` Teleport / `184` MonTeleport / `292` Teleport 2 / `329` Baal Teleport / `330` Imp Teleport / `331` Baal Clone Teleport)
    /// so paired cast + warp packets play `sorceress_teleport` and `teleport` flash (`*ID 45`) once.
    pub fn allow_teleport(&mut self, key: (ServerUnitId, u32), now_ms: u64) -> bool {
        self.allow_play(key, "sorceress_teleport", now_ms)
    }

    /// Detect a Teleportation Unique Boss (`uMod 26`) `S2C 0x15` warp (>= 3 subtiles) or monster
    /// teleport skill cast (`54`/`184`/`292`/`329`/`330`/`331`), returning `(monster_id, spawn, arrival_pos)`.
    pub fn detect_monster_teleport(
        monsters: &MonsterRegistry,
        event: &WorldEvent,
    ) -> Option<(u32, u32, Position)> {
        match event {
            WorldEvent::Position { unit_type: 1, id, position } => {
                let u = monsters.get(ServerUnitId(*id))?;
                let dx = (i32::from(position.x) - i32::from(u.position.x)).abs();
                let dy = (i32::from(position.y) - i32::from(u.position.y)).abs();
                let is_tele = u.unique_info().is_some_and(|info| info.umods.contains(&UMOD_TELEPORT));
                (u.alive() && is_tele && dx.max(dy) >= 3).then_some((*id, u.spawn, *position))
            }
            WorldEvent::Cast(CastPacket::OnUnit { unit_type: 1, unit_id, skill: 54 | 184 | 292 | 329 | 330 | 331, .. }) => {
                let u = monsters.get(ServerUnitId(*unit_id)).filter(|u| u.alive())?;
                Some((*unit_id, u.spawn, u.position))
            }
            WorldEvent::Cast(CastPacket::AtPoint { unit_type: 1, unit_id, skill: 54 | 184 | 292 | 329 | 330 | 331, .. }) => {
                let u = monsters.get(ServerUnitId(*unit_id)).filter(|u| u.alive())?;
                Some((*unit_id, u.spawn, u.position))
            }
            _ => None,
        }
    }

    /// Evaluates one already-applied `WorldEvent` against `tables` and `monsters`, returning all sound cues to play or
    /// schedule (empty if silent / suppressed / deduplicated).
    pub fn decide(
        &mut self,
        tables: &MonsterSoundTables,
        monsters: &MonsterRegistry,
        now_ms: u64,
        event: &WorldEvent,
    ) -> Vec<SoundDecision> {
        // An invisible monster entering death, hit or knockback makes no voice, follow-up or burst
        // (classic UnitSnd, `impact_sounds::invis_muted`). The mode is still recorded below.
        let muted = match event {
            WorldEvent::Monster(packet) => packet.modes().first().is_some_and(|&entered| {
                monsters.get(packet.unit_id()).is_some_and(|u| {
                    super::impact_sounds::invis_muted(u.state_flags, entered, super::impact_sounds::invis_sound_on())
                })
            }) && !matches!(packet, MonsterPacket::Assign(_) | MonsterPacket::Removed { .. }),
            _ => false,
        };
        let out = self.decide_with(tables, now_ms, event, |id| {
            let unit = monsters.get(id)?;
            let is_unique = matches!(unit.rank(), Some(MonsterRank::Unique | MonsterRank::SuperUnique));
            let (superunique_key, umods): (Option<&str>, &[u8]) = match &unit.instance {
                MonsterInstance::Special { info, superunique, .. } => (
                    superunique.as_ref().and_then(|su| su.key.as_deref()),
                    info.umods.as_slice(),
                ),
                _ => (None, &[]),
            };
            let necromage_elem = unit
                .parts
                .selection()
                .and_then(|p| p.code("special4").or_else(|| p.code("special5")))
                .map(|c| match c {
                    "pos" => 0,
                    "cld" => 1,
                    "fir" => 2,
                    "lht" => 3,
                    _ => 2,
                });
            Some(UnitSoundInfo {
                spawn: unit.spawn,
                mode: unit.mode,
                position: unit.position,
                monstats_id: unit.class.id.as_deref(),
                is_unique,
                superunique_key,
                umods,
                necromage_elem,
                hireling_anim_rates: unit.hireling_anim_rates,
            })
        });
        if muted { Vec::new() } else { out }
    }

    /// imp-live-client 1212: the mode-entry cues of a monster `0x4C` / `0x4D` cast. Returns whether a voice was pushed.
    ///
    /// Treat each cast as a new entry into its skill mode, even when repeating the same mode.
    /// As for 0x6B / 0x6C, play monsounds `Skill1..4` for S1..S4 or `Attack#` and `Weapon#` for
    /// A1 / A2. Include the class missile's `TravelSound` for A1, A2, SC and S1..S4. Skip units
    /// whose mode did not follow the cast, such as a dead unit or a hireling.
    fn cast_mode_cues(
        &mut self,
        tables: &MonsterSoundTables,
        now_ms: u64,
        id: ServerUnitId,
        unit: &UnitSoundInfo<'_>,
        skill: u32,
        out: &mut Vec<SoundDecision>,
    ) -> bool {
        let Ok(skill) = u16::try_from(skill) else { return false };
        let Some(monstats_id) = unit.monstats_id else { return false };
        let entered = crate::monster_skill_modes::cast_mode(Some(monstats_id), skill);
        if unit.mode != entered || !matches!(entered, mode::ATTACK1 | mode::ATTACK2 | mode::CAST | mode::SKILL1..=mode::SKILL4) {
            return false;
        }
        let key = (id, unit.spawn);
        if self.last_mode.len() > TRACK_CAP {
            self.last_mode.clear();
        }
        self.last_mode.insert(key, entered);
        let emitter = Some([f32::from(unit.position.x), f32::from(unit.position.y)]);
        let mut voiced = false;
        let mut weapon = false;
        if let Some(entry) = tables.entry(monstats_id, unit.is_unique, unit.superunique_key) {
            let voice = match entered {
                mode::ATTACK1 => entry.attack1.as_deref().map(|s| (s, entry.att1_delay)),
                mode::ATTACK2 => entry.attack2.as_deref().or(entry.attack1.as_deref()).map(|s| (s, entry.att2_delay)),
                mode::SKILL1..=mode::SKILL4 => entry.skill[usize::from(entered - mode::SKILL1)].as_deref().map(|s| (s, 0)),
                _ => None,
            };
            if let Some((sound, delay_ticks)) = voice {
                voiced = true;
                if self.allow_play(key, sound, now_ms) {
                    out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                }
            }
            let swing = match entered {
                mode::ATTACK1 => entry.weapon1.as_deref().map(|s| (s, entry.wea1_delay, "A1")),
                mode::ATTACK2 => entry.weapon2.as_deref().map(|s| (s, entry.wea2_delay, "A2")),
                _ => None,
            };
            if let Some((sound, wea_delay, cof_mode)) = swing {
                weapon = true;
                if self.allow_play(key, sound, now_ms) {
                    let delay_ticks = if wea_delay > 0 { wea_delay } else { tables.anim_action_ticks(monstats_id, cof_mode, 4).saturating_sub(2) };
                    out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                }
            }
        }
        let travel = tables.ranged_attack_sound(monstats_id, entered).or_else(|| {
            (!weapon && matches!(entered, mode::ATTACK1 | mode::ATTACK2)).then(|| hireling_melee_swing(monstats_id)).flatten()
        });
        if let Some(sound) = travel
            && self.allow_play(key, sound, now_ms)
        {
            let cof_mode = match entered {
                mode::ATTACK2 => "A2",
                mode::CAST => "SC",
                mode::SKILL1 => "S1",
                mode::SKILL2 => "S2",
                mode::SKILL3 => "S3",
                mode::SKILL4 => "S4",
                _ => "A1",
            };
            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks: tables.anim_action_ticks(monstats_id, cof_mode, 4), emitter });
        }
        voiced
    }

    pub fn decide_with<'a>(
        &mut self,
        tables: &MonsterSoundTables,
        now_ms: u64,
        event: &WorldEvent,
        lookup: impl Fn(ServerUnitId) -> Option<UnitSoundInfo<'a>>,
    ) -> Vec<SoundDecision> {
        let pos_of = |p: Position| [f32::from(p.x), f32::from(p.y)];
        let mut out = Vec::new();
        match event {
            WorldEvent::ActLoaded { .. } => {
                self.reset_act();
            }
            WorldEvent::Monster(MonsterPacket::Removed { unit }) => {
                self.last_mode.retain(|&(uid, _), _| uid != unit.id);
                self.last_le_ms.retain(|&(uid, _), _| uid != unit.id);
                self.last_neutral_ms.retain(|&(uid, _), _| uid != unit.id);
                self.taunt_played.retain(|&(uid, _)| uid != unit.id);
            }
            WorldEvent::UnitSound { unit_type: 1, id, event: UNIT_EVENT_TAUNT } => {
                // Play the effective monsounds `Taunt` at the unit on server event 16 with no delay or chance roll.
                let id = ServerUnitId(*id);
                if let Some(unit) = lookup(id)
                    && let Some(mid) = unit.monstats_id
                    && let Some(taunt) = tables.taunt_sound(mid, unit.is_unique, unit.superunique_key)
                {
                    let key = (id, unit.spawn);
                    self.taunt_played.insert(key);
                    if self.allow_play(key, taunt, now_ms) {
                        out.push(SoundDecision {
                            sound: taunt.to_owned(),
                            delay_ticks: 0,
                            emitter: Some(pos_of(unit.position)),
                        });
                    }
                }
            }
            WorldEvent::Monster(MonsterPacket::Assign(assign)) => {
                // Record initial mode so spawning an already-dead corpse or idle unit never triggers a death voice.
                if let Some(unit) = lookup(assign.id) {
                    if self.last_mode.len() > TRACK_CAP {
                        self.last_mode.clear();
                    }
                    if self.taunt_played.len() > TRACK_CAP {
                        self.taunt_played.clear();
                    }
                    let key = (assign.id, unit.spawn);
                    let fresh = self.last_mode.insert(key, unit.mode).is_none();
                    // Play non-looping `monsounds.txt` `Init` appear cues on fresh living summon spawns
                    // (e.g. Valkyrie `amazon_valkyrie_appear`, Decoy `hydra_appear_1`).
                    if fresh
                        && !matches!(unit.mode, mode::DEATH | mode::DEAD)
                        && let Some(mid) = unit.monstats_id
                    {
                        let init = tables
                            .entry(mid, unit.is_unique, unit.superunique_key)
                            .and_then(|e| e.init.as_deref())
                            .filter(|s| is_oneshot_init(s))
                            .or_else(|| summon_init_fallback(mid));
                        if let Some(init) = init {
                            let burst_window = match init {
                                "skeleton_raise_1" | "diablo_boneprison_rise" => Some(120),
                                // `izual` death emits `izual_spirit_appear` via `boss_death_followup_for` and the server
                                // spawns `izualghost` (`Init = izual_spirit_appear`) 3 ticks later; suppress the duplicate.
                                "izual_spirit_appear" => Some(3000),
                                _ => None,
                            };
                            let burst_ok = if let Some(window_ms) = burst_window {
                                let key_row = init.to_owned();
                                let allow = self
                                    .last_init_burst_ms
                                    .get(&key_row)
                                    .is_none_or(|&prev| now_ms.saturating_sub(prev) >= window_ms);
                                if allow {
                                    self.last_init_burst_ms.insert(key_row, now_ms);
                                }
                                allow
                            } else {
                                true
                            };
                            if burst_ok && self.allow_play(key, init, now_ms) {
                                out.push(SoundDecision {
                                    sound: init.to_owned(),
                                    delay_ticks: 0,
                                    emitter: Some(pos_of(unit.position)),
                                });
                            }
                        }
                        // Act Boss & Superunique one-time encounter `Taunt` (`monsounds.txt` `Taunt` / Diablo fallback).
                        // Off by default; the server's 0x2C taunt event plays it (see `UNIT_EVENT_TAUNT`).
                        if taunt_on_assign()
                            && let Some(taunt) = tables.taunt_sound(mid, unit.is_unique, unit.superunique_key)
                            && self.taunt_played.insert(key)
                            && self.allow_play(key, taunt, now_ms)
                        {
                            out.push(SoundDecision {
                                sound: taunt.to_owned(),
                                delay_ticks: 0,
                                emitter: Some(pos_of(unit.position)),
                            });
                        }
                    }
                }
            }
            WorldEvent::Monster(packet) => {
                let Some(&entered) = packet.modes().first() else { return out };
                let id = packet.unit_id();
                let Some(unit) = lookup(id) else { return out };
                let key = (id, unit.spawn);
                let prev = self.last_mode.insert(key, entered);
                let Some(monstats_id) = unit.monstats_id else { return out };
                let emitter = Some(pos_of(unit.position));
                // Fallback encounter taunt on first active combat mode if the boss wasn't seen at 0xAC assign.
                // Off by default with the assign taunt (`D2R_TAUNT_ON_ASSIGN=1` restores both).
                if taunt_on_assign()
                    && matches!(
                    entered,
                    mode::ATTACK1 | mode::ATTACK2 | mode::CAST | mode::SEQUENCE | mode::SKILL1..=mode::SKILL4
                ) && !self.taunt_played.contains(&key)
                    && let Some(taunt) = tables.taunt_sound(monstats_id, unit.is_unique, unit.superunique_key)
                    && self.taunt_played.insert(key)
                    && self.allow_play(key, taunt, now_ms)
                {
                    out.push(SoundDecision { sound: taunt.to_owned(), delay_ticks: 0, emitter });
                }
                // MonSounds voice cues (death / hit / attack1..2 / skill1..4).
                let mut has_monsound_weapon = false;
                if let Some(entry) = tables.entry(monstats_id, unit.is_unique, unit.superunique_key) {
                    let voice = match entered {
                        mode::DEATH if !matches!(prev, Some(mode::DEATH | mode::DEAD)) => {
                            entry.death.as_deref().map(|s| (s, entry.death_delay))
                        }
                        mode::GET_HIT | mode::KNOCKBACK => entry.hit.as_deref().map(|s| (s, entry.hit_delay)),
                        mode::ATTACK1 => entry.attack1.as_deref().map(|s| (s, entry.att1_delay)),
                        mode::ATTACK2 => entry.attack2.as_deref().or(entry.attack1.as_deref()).map(|s| (s, entry.att2_delay)),
                        mode::SKILL1..=mode::SKILL4 if prev != Some(entered) => {
                            let idx = (entered - mode::SKILL1) as usize;
                            entry.skill[idx].as_deref().map(|s| (s, 0))
                        }
                        mode::CAST | mode::SEQUENCE if prev != Some(entered) => {
                            entry.converted_mode_sound("sc")
                                .or_else(|| entry.attack2.as_deref().or(entry.attack1.as_deref()).map(|s| (s, entry.att2_delay)))
                        }
                        mode::NEUTRAL | mode::WALK if prev.is_some() => {
                            entry.neutral.as_deref().and_then(|s| {
                                let cooldown_ms = u64::from(entry.neu_time.max(150)) * TICK_MS;
                                let unit_ok = self
                                    .last_neutral_ms
                                    .get(&key)
                                    .is_none_or(|&t| now_ms.saturating_sub(t) >= cooldown_ms);
                                let row_ok = self
                                    .last_neutral_row_ms
                                    .get(s)
                                    .is_none_or(|&t| now_ms.saturating_sub(t) >= 2500);
                                if unit_ok && row_ok {
                                    if self.last_neutral_ms.len() > TRACK_CAP {
                                        self.last_neutral_ms.clear();
                                    }
                                    if self.last_neutral_row_ms.len() > TRACK_CAP {
                                        self.last_neutral_row_ms.clear();
                                    }
                                    self.last_neutral_ms.insert(key, now_ms);
                                    self.last_neutral_row_ms.insert(s.to_owned(), now_ms);
                                    Some((s, 0))
                                } else {
                                    None
                                }
                            })
                        }
                        _ => None,
                    };
                    if let Some((sound, delay_ticks)) = voice {
                        if self.allow_play(key, sound, now_ms) {
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                    // `monsounds.txt` `Weapon1` / `Weapon2` melee swing sound (`Wea1Del` / `Wea2Del`, or
                    // `animdata.d2` COF action tick when delay is 0).
                    let weapon_cue = match entered {
                        mode::ATTACK1 => entry.weapon1.as_deref().map(|s| (s, entry.wea1_delay, "A1")),
                        mode::ATTACK2 => entry.weapon2.as_deref().map(|s| (s, entry.wea2_delay, "A2")),
                        _ => None,
                    };
                    if let Some((sound, wea_delay, cof_mode)) = weapon_cue {
                        has_monsound_weapon = true;
                        if self.allow_play(key, sound, now_ms) {
                            let delay_ticks = if wea_delay > 0 {
                                wea_delay
                            } else {
                                let rate_pct = unit.hireling_anim_rates.map_or(100, |r| r.attack_rate_pct);
                                tables.anim_action_ticks_at(monstats_id, cof_mode, 4, rate_pct).saturating_sub(2)
                            };
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                }
                // Secondary scripted Act Boss death audio (e.g. Andariel fire end, Baal death head, Radament holy bolt)
                // and Stygian Doll (`bonefetish1..5`) / Fire Golem (`firegolem`) death corpse explosion boom.
                if entered == mode::DEATH && !matches!(prev, Some(mode::DEATH | mode::DEAD)) {
                    if let Some((sound, delay_ticks)) = boss_death_followup_for(monstats_id, unit.superunique_key) {
                        if self.allow_play(key, sound, now_ms) {
                            if sound == "izual_spirit_appear" {
                                self.last_init_burst_ms.insert(sound.to_owned(), now_ms);
                            }
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                    let mid_low = monstats_id.trim().to_ascii_lowercase();
                    if (mid_low.starts_with("bonefetish")
                        || mid_low == "firegolem"
                        || mid_low.starts_with("suicideminion")
                        || unit.umods.contains(&UMOD_SUICIDE))
                        && self.allow_play(key, "necromancer_corpseexp_1", now_ms)
                    {
                        out.push(SoundDecision {
                            sound: "necromancer_corpseexp_1".to_owned(),
                            delay_ticks: 2,
                            emitter,
                        });
                    }
                }
                // Ranged attack missile TravelSound (`MissA1` / `MissA2` / `MissC` -> e.g. Rogue Archer `weapon_bow_1`,
                // Skeleton Mages `monster_*bolt*`, Gloam `willowisplightningbolt` `monster_lightning_1`), synchronized
                // to `animdata.d2` release frame (`<mon_code>A1HTH` / `A2HTH` / `SCHTH`), or melee hireling weapon swing
                // Fallback ONLY when `monsounds.txt` `Weapon1`/`Weapon2` was absent (prevents double swing on
                // `act2hire`/`act3hire`/`act5hire1`/`act5hire2` which already declare CASC `Weapon1`/`Weapon2`).
                if matches!(
                    entered,
                    mode::ATTACK1
                        | mode::ATTACK2
                        | mode::CAST
                        | mode::SKILL1
                        | mode::SKILL2
                        | mode::SKILL3
                        | mode::SKILL4
                ) {
                    if let Some(sound) = tables.ranged_attack_sound(monstats_id, entered).or_else(|| {
                        (!has_monsound_weapon && matches!(entered, mode::ATTACK1 | mode::ATTACK2))
                            .then(|| hireling_melee_swing(monstats_id))
                            .flatten()
                    }) {
                        if self.allow_play(key, sound, now_ms) {
                            let cof_mode = match entered {
                                mode::ATTACK2 => "A2",
                                mode::CAST => "SC",
                                mode::SKILL1 => "S1",
                                mode::SKILL2 => "S2",
                                mode::SKILL3 => "S3",
                                mode::SKILL4 => "S4",
                                _ => "A1",
                            };
                            let rate_pct = match (entered, unit.hireling_anim_rates) {
                                (mode::ATTACK1 | mode::ATTACK2, Some(r)) => r.attack_rate_pct,
                                (mode::CAST, Some(r)) => r.cast_rate_pct,
                                _ => 100,
                            };
                            let delay_ticks = tables.anim_action_ticks_at(monstats_id, cof_mode, 4, rate_pct);
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                    // Gloam / Burning Soul (`willowisp1..5`) CAST lightning vocalization (`monsounds.txt` `Skill2`).
                    if entered == mode::CAST
                        && monstats_id.trim().to_ascii_lowercase().starts_with("willowisp")
                        && self.allow_play(key, "willowisp_lightning_cast_1", now_ms)
                    {
                        out.push(SoundDecision {
                            sound: "willowisp_lightning_cast_1".to_owned(),
                            delay_ticks: 0,
                            emitter,
                        });
                    }
                }
                // Unique Boss CE / FE / LE burst & Act II Scarab Lightning Beetle charged-bolt 3D audio.
                let is_scarab = monstats_id.trim().to_ascii_lowercase().starts_with("scarab")
                    || unit.umods.contains(&UMOD_SCARAB);
                if unit.is_unique {
                    if entered == mode::DEATH && !matches!(prev, Some(mode::DEATH | mode::DEAD)) {
                        if unit.umods.contains(&UMOD_FIRE) && self.allow_play(key, "necromancer_corpseexp_1", now_ms) {
                            out.push(SoundDecision {
                                sound: "necromancer_corpseexp_1".to_owned(),
                                delay_ticks: 4,
                                emitter,
                            });
                        }
                        if unit.umods.contains(&UMOD_COLD) && self.allow_play(key, "sorceress_frostnova", now_ms) {
                            out.push(SoundDecision {
                                sound: "sorceress_frostnova".to_owned(),
                                delay_ticks: 4,
                                emitter,
                            });
                        }
                    } else if matches!(entered, mode::GET_HIT | mode::KNOCKBACK)
                        && (unit.umods.contains(&UMOD_LIGHT) || is_scarab)
                        && self.allow_le_burst(key, now_ms)
                    {
                        out.push(SoundDecision {
                            sound: "sorceress_chargedbolt_1".to_owned(),
                            delay_ticks: 2,
                            emitter,
                        });
                    }
                } else if is_scarab
                    && matches!(entered, mode::GET_HIT | mode::KNOCKBACK)
                    && self.allow_le_burst(key, now_ms)
                {
                    out.push(SoundDecision {
                        sound: "sorceress_chargedbolt_1".to_owned(),
                        delay_ticks: 2,
                        emitter,
                    });
                }
            }
            WorldEvent::Cast(cast) => match cast {
                CastPacket::OnUnit { unit_type: 1, unit_id, skill, target_type, target_id, .. } => {
                    let id = ServerUnitId(*unit_id);
                    let unit = lookup(id);
                    let (spawn, emitter, monstats_id, is_unique, superunique_key, elem) = match &unit {
                        Some(u) => (u.spawn, Some(pos_of(u.position)), u.monstats_id, u.is_unique, u.superunique_key, u.necromage_elem),
                        None => (0, None, None, false, None, None),
                    };
                    let skill_u32 = u32::from(*skill);
                    // The cast enters its mode; that mode's cues play as for a mode packet.
                    let voiced = unit.as_ref().is_some_and(|u| self.cast_mode_cues(tables, now_ms, id, u, skill_u32, &mut out));
                    let cof_mode = tables.skill_cast_anim_mode(skill_u32, monstats_id);
                    let cast_rate = unit.as_ref().and_then(|u| u.hireling_anim_rates).map_or(100, |r| r.cast_rate_pct);
                    let action_ticks = monstats_id.map_or(0, |mid| tables.anim_action_ticks_at(mid, cof_mode, 0, cast_rate));
                    for (sound, is_action) in tables.skill_cast_timed_sounds_elem(skill_u32, monstats_id, elem) {
                        if self.allow_play((id, spawn), sound, now_ms) {
                            let delay_ticks = if is_action { action_ticks } else { 0 };
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                    if !voiced
                        && let Some(mid) = monstats_id
                        && let Some((voice, delay_ticks)) = tables.skill_monster_voice(skill_u32, mid, is_unique, superunique_key)
                        && self.allow_play((id, spawn), voice, now_ms)
                    {
                        out.push(SoundDecision { sound: voice.to_owned(), delay_ticks, emitter });
                    }
                    if let Some((hit_sound, vel)) = tables.skill_missile_hit(skill_u32, monstats_id, elem)
                        && self.allow_play((id, spawn), hit_sound, now_ms)
                    {
                        let target_pos = if *target_type == 1 {
                            lookup(ServerUnitId(*target_id)).map(|t| pos_of(t.position))
                        } else {
                            None
                        };
                        let flight_ticks = match (emitter, target_pos) {
                            (Some(a), Some(b)) => {
                                let dist = ((b[0] - a[0]).hypot(b[1] - a[1])).max(1.0);
                                let subtiles_per_tick = (vel.max(4) as f32) / 16.0;
                                (dist / subtiles_per_tick).round().clamp(3.0, 22.0) as u32
                            }
                            _ => 6,
                        };
                        out.push(SoundDecision {
                            sound: hit_sound.to_owned(),
                            delay_ticks: action_ticks.saturating_add(flight_ticks),
                            emitter: target_pos.or(emitter),
                        });
                    }
                    if let Some(swing) = hireling_melee_skill_swing(monstats_id, skill_u32) {
                        if self.allow_play((id, spawn), swing, now_ms) {
                            out.push(SoundDecision { sound: swing.to_owned(), delay_ticks: action_ticks.saturating_sub(2), emitter });
                        }
                    }
                }
                CastPacket::AtPoint { unit_type: 1, unit_id, skill, x, y, .. } => {
                    let id = ServerUnitId(*unit_id);
                    let unit = lookup(id);
                    let (spawn, emitter, monstats_id, is_unique, superunique_key, elem) = match &unit {
                        Some(u) => (u.spawn, Some(pos_of(u.position)), u.monstats_id, u.is_unique, u.superunique_key, u.necromage_elem),
                        None => (0, None, None, false, None, None),
                    };
                    // The cast enters its mode; that mode's cues play as for a mode packet.
                    let voiced = unit.as_ref().is_some_and(|u| self.cast_mode_cues(tables, now_ms, id, u, *skill, &mut out));
                    let cof_mode = tables.skill_cast_anim_mode(*skill, monstats_id);
                    let cast_rate = unit.as_ref().and_then(|u| u.hireling_anim_rates).map_or(100, |r| r.cast_rate_pct);
                    let action_ticks = monstats_id.map_or(0, |mid| tables.anim_action_ticks_at(mid, cof_mode, 0, cast_rate));
                    for (sound, is_action) in tables.skill_cast_timed_sounds_elem(*skill, monstats_id, elem) {
                        if self.allow_play((id, spawn), sound, now_ms) {
                            let delay_ticks = if is_action { action_ticks } else { 0 };
                            out.push(SoundDecision { sound: sound.to_owned(), delay_ticks, emitter });
                        }
                    }
                    if !voiced
                        && let Some(mid) = monstats_id
                        && let Some((voice, delay_ticks)) = tables.skill_monster_voice(*skill, mid, is_unique, superunique_key)
                        && self.allow_play((id, spawn), voice, now_ms)
                    {
                        out.push(SoundDecision { sound: voice.to_owned(), delay_ticks, emitter });
                    }
                    if let Some((hit_sound, vel)) = tables.skill_missile_hit(*skill, monstats_id, elem)
                        && self.allow_play((id, spawn), hit_sound, now_ms)
                    {
                        let target_pos = Some([f32::from(*x), f32::from(*y)]);
                        let flight_ticks = match (emitter, target_pos) {
                            (Some(a), Some(b)) => {
                                let dist = ((b[0] - a[0]).hypot(b[1] - a[1])).max(1.0);
                                let subtiles_per_tick = (vel.max(4) as f32) / 16.0;
                                (dist / subtiles_per_tick).round().clamp(3.0, 22.0) as u32
                            }
                            _ => 6,
                        };
                        out.push(SoundDecision {
                            sound: hit_sound.to_owned(),
                            delay_ticks: action_ticks.saturating_add(flight_ticks),
                            emitter: target_pos.or(emitter),
                        });
                    }
                    if let Some(swing) = hireling_melee_skill_swing(monstats_id, *skill) {
                        if self.allow_play((id, spawn), swing, now_ms) {
                            out.push(SoundDecision { sound: swing.to_owned(), delay_ticks: action_ticks.saturating_sub(2), emitter });
                        }
                    }
                }
                // 0x0C UnitHit on a Lightning Enchanted unique monster or Act II Scarab Lightning Beetle (even when below hit-recovery threshold).
                CastPacket::UnitHit { unit_type: 1, unit_id, .. } => {
                    let id = ServerUnitId(*unit_id);
                    if let Some(u) = lookup(id)
                        && ((u.is_unique && u.umods.contains(&UMOD_LIGHT))
                            || u.umods.contains(&UMOD_SCARAB)
                            || u.monstats_id.is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("scarab")))
                        && self.allow_le_burst((id, u.spawn), now_ms)
                    {
                        out.push(SoundDecision {
                            sound: "sorceress_chargedbolt_1".to_owned(),
                            delay_ticks: 0,
                            emitter: Some(pos_of(u.position)),
                        });
                    }
                }
                _ => {}
            },
            _ => {}
        }
        out
    }

    pub fn observe(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        monsters: &MonsterRegistry,
        listener: Option<Position>,
        now_ms: u64,
        event: &WorldEvent,
    ) {
        if !on() {
            return;
        }
        if matches!(event, WorldEvent::ActLoaded { .. }) {
            self.stop_all_loops(sounds);
        } else if let WorldEvent::Monster(MonsterPacket::Removed { unit }) = event {
            self.pending.retain(|p| p.owner != Some(unit.id));
            let mut i = 0;
            while i < self.active_loops.len() {
                if self.active_loops[i].0 == Some(unit.id) {
                    let (_, voice, _) = self.active_loops.swap_remove(i);
                    sounds.stop_voice(voice);
                } else {
                    i += 1;
                }
            }
        } else if let WorldEvent::Monster(packet) = event
            && packet.modes().first().is_some_and(|&m| matches!(m, mode::DEATH | mode::DEAD))
        {
            // Killing a monster (e.g. Lightning Enchanted unique or Gloam) caps any still-running
            // Loop=1 voice owned by it so lightning loops never linger after combat ends.
            let dead_id = packet.unit_id();
            let cap_ms = now_ms.saturating_add(250);
            for (owner, _, expires) in &mut self.active_loops {
                if *owner == Some(dead_id) && *expires > cap_ms {
                    *expires = cap_ms;
                }
            }
        }
        let owner_unit = match event {
            WorldEvent::Monster(packet) => Some(packet.unit_id()),
            WorldEvent::Cast(CastPacket::OnUnit { unit_type: 1, unit_id, .. })
            | WorldEvent::Cast(CastPacket::AtPoint { unit_type: 1, unit_id, .. })
            | WorldEvent::Cast(CastPacket::UnitHit { unit_type: 1, unit_id, .. }) => Some(ServerUnitId(*unit_id)),
            _ => None,
        };
        let inferno_loop_ms = match event {
            WorldEvent::Cast(CastPacket::OnUnit { unit_type: 1, skill: 41, level, .. }) => Some(inferno_stream_loop_ms(*level)),
            WorldEvent::Cast(CastPacket::AtPoint { unit_type: 1, skill: 41, level, .. }) => Some(inferno_stream_loop_ms(*level)),
            _ => None,
        };
        let Some(tables) = MonsterSoundTables::installed() else {
            return;
        };
        for cue in self.decide(tables, monsters, now_ms, event) {
            let loop_ms = inferno_loop_ms.filter(|_| cue.sound.eq_ignore_ascii_case("sorceress_inferno"));
            if cue.delay_ticks == 0 {
                play_cue_bounded(sounds, &mut self.active_loops, owner_unit, &cue.sound, cue.emitter, listener, now_ms, loop_ms);
            } else {
                self.pending.push(PendingCue {
                    due_ms: now_ms.saturating_add(u64::from(cue.delay_ticks) * TICK_MS),
                    owner: owner_unit,
                    sound: cue.sound,
                    emitter: cue.emitter,
                    loop_ms,
                });
            }
        }
    }

    pub fn tick(&mut self, sounds: &mut crate::item_sounds::ItemSounds, listener: Option<Position>, now_ms: u64) {
        let mut l = 0;
        while l < self.active_loops.len() {
            if now_ms >= self.active_loops[l].2 {
                let (_, voice, _) = self.active_loops.swap_remove(l);
                sounds.stop_voice(voice);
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
            if self.pending[i].due_ms <= now_ms {
                ready.push(self.pending.swap_remove(i));
            } else {
                i += 1;
            }
        }
        for cue in ready {
            play_cue_bounded(sounds, &mut self.active_loops, cue.owner, &cue.sound, cue.emitter, listener, now_ms, cue.loop_ms);
        }
    }
}

/// Bounded `sorceress_inferno` loop duration matching a monster Inferno stream (`skills.txt` 41):
/// 18 ticks of 2-tick cadence emissions (`calc2 = 20`) plus `calc1 = ln12/2` flame flight at `level` (Param1 = 35, Param2 = 3).
pub(crate) fn inferno_stream_loop_ms(level: u8) -> u64 {
    let lvl = i32::from(level.max(1));
    let range_ticks = ((35 + (lvl - 1) * 3) / 2).max(1) as u64;
    ((18 + range_ticks) * TICK_MS).clamp(800, 3_000)
}

/// Play one monster cue in 3D; if its resolved `sounds.txt` row has `Loop == 1` (e.g.
/// `monster_lightning_1`, `diablo_laser`, `diablo_firecircle`, `diablo_firewall`, `mephisto_orb`,
/// `druid_arcticblast`, `monster_bonespirit`, `sorceress_chargedbolt_1`), track its voice with its owning unit for
/// automatic `Fade Out` stop after flight expiry (900 ms for LE chargedbolt bursts, 1400 ms otherwise) and on owner
/// death / removal / act change so missile travel loops never leak indefinitely.
#[allow(clippy::too_many_arguments)]
fn play_cue_bounded(
    sounds: &mut crate::item_sounds::ItemSounds,
    active_loops: &mut Vec<(Option<ServerUnitId>, u64, u64)>,
    owner: Option<ServerUnitId>,
    sound: &str,
    emitter: Option<[f32; 2]>,
    listener: Option<Position>,
    now_ms: u64,
    loop_ms: Option<u64>,
) {
    if sounds.is_looped(sound) {
        // Replace any previous active Loop=1 beam/breath/missile voice owned by the same monster so
        // repeated Inferno / Arctic Blast / Lightning casts never stack lingering loops.
        if let Some(uid) = owner {
            let mut idx = 0;
            while idx < active_loops.len() {
                if active_loops[idx].0 == Some(uid) {
                    let (_, prev_voice, _) = active_loops.swap_remove(idx);
                    sounds.stop_voice(prev_voice);
                } else {
                    idx += 1;
                }
            }
        }
        let li = listener.map(|p| [f32::from(p.x), f32::from(p.y)]).or(emitter).unwrap_or([0.0, 0.0]);
        let em = emitter.unwrap_or(li);
        // Fast projectile travel loops (bolts, arrows, spheres, LE/Scarab bursts, Healing Vortex hit)
        // cap at 850 ms to match flight time; sustained beams/inferno/arctic blast/firewall cap at 1400 ms
        // unless a skill-specific duration (`loop_ms`) is supplied.
        let low = sound.trim().to_ascii_lowercase();
        let dur_ms = loop_ms.unwrap_or_else(|| if matches!(
            low.as_str(),
            "sorceress_chargedbolt_1"
                | "amazon_coldarrow_1"
                | "amazon_firearrow_1"
                | "amazon_magicarrow_1"
                | "sorceress_firebolt_1"
                | "sorceress_fireball_1"
                | "sorceress_icebolt_1"
                | "sorceress_glacialspike_1"
                | "sorceress_lightning_1"
                | "monster_firebolt_1"
                | "monster_icebolt_1"
                | "monster_chargedbolt_1"
                | "monster_fireball"
                | "greatermummy_unholybolt_1"
                | "succubus_msissile_1"
                | "tentaclehead_missile_1"
                | "fingermage_bolt"
                | "paladin_holybolt_1"
        ) {
            850
        } else {
            1_400
        });
        if let Some((voice, _, _)) = sounds.play_loop_at(sound, em, li) {
            active_loops.push((owner, voice, now_ms.saturating_add(dur_ms)));
        }
        return;
    }
    match (emitter, listener) {
        (Some(em), Some(li)) => sounds.play_at(sound, em, [f32::from(li.x), f32::from(li.y)]),
        _ => sounds.play_resolved(sound),
    }
}

#[cfg(test)]
#[path = "monster_sounds_mod_tests.rs"]
mod monster_sounds_mod_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId};

    fn fixture_tables() -> MonsterSoundTables {
        let monstats = b"Id\thcIdx\tBaseId\tMonSound\tUMonSound\tMissA1\tMissA2\n\
fallen1\t19\tfallen1\tfallen\t\t\t\n\
fallenshaman1\t58\tfallenshaman1\tfallenshaman\t\t\t\n\
cr_archer1\t10\tcr_archer1\trogue\t\tcr_arrow1\t\n\
zombie1\t5\tzombie1\tzombie\t\t\t\n";
        let monsounds = b"Id\tHitSound\tHitDelay\tDeathSound\tDeaDelay\tSkill1\tSkill2\tSkill3\tSkill4\n\
fallen\tfallen_hit_1\t2\tfallen_death_1\t1\tfallenshaman_resurrect\tfallen_warcry_1\t\t\n\
fallenshaman\tfallenshaman_hit_1\t2\tfallenshaman_death_1\t1\tfallenshaman_resurrect_cast\t\t\t\n\
rogue\trogue_hit_1\t0\trogue_death_1\t0\t\t\t\t\n\
zombie\tzombie_hit_1\t0\tzombie_death_1\t0\tzombie_raise_1\t\t\t\n";
        let superuniques = b"Superunique\tMonSound\nBishibosh\tfallenshaman\n";
        let skills = b"skill\t*Id\tstsound\tdosound\tsrvdofunc\tsrvmissile\tsrvmissilea\tcltmissile\tcltmissilea\n\
Resurrect\t181\tfallenshaman_resurrect_cast\t\t0\t\t\t\t\n\
ShamanFire\t160\t\t\t85\t\tshafire1\t\t\n\
DiabLight\t193\tdiablo_laser_cast\t\t152\tdiablight\t\t\t\n";
        let missiles = b"Missile\t*ID\tTravelSound\n\
cr_arrow1\t10\tweapon_bow_1\n\
shafire1\t20\tmonster_fireball\n\
diablight\t30\tdiablo_laser\n";
        MonsterSoundTables::parse(monstats, monsounds, Some(superuniques), Some(skills), Some(missiles)).unwrap()
    }

    /// With `NextInClass`, count links from `BaseId` for both srvdofunc 132 and 85.
    #[test]
    fn imp_fire_missile_chains_by_the_next_in_class_index() {
        let monstats = b"Id\tBaseId\tNextInClass\tMonSound\tMissA1\n\
imp1\timp1\timp2\timp\timpmiss21\n\
other\tother\t\timp\t\n\
imp2\timp1\timp3\timp\timpmiss22\n\
imp3\timp1\t\timp\timpmiss23\n\
stray\timp1\t\timp\t\n";
        let monsounds = b"Id\tHitSound\tHitDelay\tDeathSound\tDeaDelay\nimp\t\t0\t\t0\n";
        let skills = b"skill\t*Id\tstsound\tdosound\tsrvdofunc\tsrvmissile\tsrvmissilea\tcltmissile\tcltmissilea\n\
Imp Fire Missile\t299\t\t\t132\t\timpmiss21\timpmiss21\t\n\
Imp Fire Missile Ex\t356\t\t\t0\timpmiss21\t\timpmiss21\t\n";
        let missiles = b"Missile\t*ID\tTravelSound\n\
impmiss21\t592\timp_missile_1\nimpmiss22\t593\timp_missile_1\nimpmiss23\t594\timp_missile_1\nanyasteam1\t595\t\n";
        let t = MonsterSoundTables::parse(monstats, monsounds, None, Some(skills), Some(missiles)).unwrap();
        let chain: Vec<i32> = ["imp1", "imp2", "imp3", "stray", "other"].iter().map(|m| t.mon_ranged[*m].chain_offset).collect();
        assert_eq!(chain, [0, 1, 2, 0, 0], "row distance would give imp2 2, imp3 3; a monster off its base's chain is 0");
        assert_eq!(t.skill_missile(299, Some("imp1")), Some("impmiss21"));
        assert_eq!(t.skill_missile(299, Some("imp2")), Some("impmiss22"));
        assert_eq!(t.skill_missile(299, Some("imp3")), Some("impmiss23"));
        assert_eq!(t.skill_missile(356, Some("imp3")), Some("impmiss21"), "356 has no chained handler");
        assert_eq!(t.ranged_missile("imp2", mode::ATTACK1), Some("impmiss22"));
    }

    #[test]
    fn fallen_death_shaman_revive_and_corpse_silence() {
        let tables = fixture_tables();
        let lookup = |id: ServerUnitId| -> Option<UnitSoundInfo<'static>> {
            let (monstats_id, mode, is_unique, umods): (&str, u8, bool, &[u8]) = match id.0 {
                10 => ("fallen1", mode::NEUTRAL, false, &[]),
                11 => ("fallenshaman1", mode::NEUTRAL, false, &[]),
                12 => ("fallen1", mode::DEAD, false, &[]),
                13 => ("cr_archer1", mode::NEUTRAL, false, &[]),
                14 => ("zombie1", mode::NEUTRAL, true, &[9, 17, 18]),
                _ => return None,
            };
            Some(UnitSoundInfo {
                spawn: 1,
                mode,
                position: Position { x: 100, y: 200 },
                monstats_id: Some(monstats_id),
                is_unique,
                superunique_key: None,
                umods,
                necromage_elem: None,
                hireling_anim_rates: None,
            })
        };
        let mut state = MonsterSounds::default();

        // 1. Initial 0xAC of already-dead corpse is silent and primes last_mode = DEAD.
        let assign_dead = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(12),
            class: MonsterClassId(19),
            position: Position { x: 100, y: 200 },
            life: Life128(0),
            bits: Vec::new(),
        }));
        assert!(state.decide_with(&tables, 1000, &assign_dead, lookup).is_empty());

        // Repeated death packet on already-dead corpse stays silent.
        let dt_corpse = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(12),
            action: 8,
            position: Position { x: 100, y: 200 },
            mode_data: 0,
            hit_class: 0,
        });
        assert!(state.decide_with(&tables, 1050, &dt_corpse, lookup).is_empty());

        // 2. Live Fallen enters DEATH -> fallen_death_1 delayed by DeaDelay (1 tick).
        let dt_fallen = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(10),
            action: 8,
            position: Position { x: 100, y: 200 },
            mode_data: 0,
            hit_class: 0x03,
        });
        assert_eq!(
            state.decide_with(&tables, 2000, &dt_fallen, lookup),
            vec![SoundDecision { sound: "fallen_death_1".into(), delay_ticks: 1, emitter: Some([100.0, 200.0]) }]
        );
        // Duplicate DEATH packet does not replay.
        assert!(state.decide_with(&tables, 2050, &dt_fallen, lookup).is_empty());

        // 3. Fallen Shaman casts Resurrect (skill 181 via 0x4C) AND enters mode::SKILL1 -> plays once (deduped).
        let cast_revive = WorldEvent::Cast(CastPacket::OnUnit {
            queued: false,
            unit_type: 1,
            unit_id: 11,
            skill: 181,
            level: 1,
            target_type: 1,
            target_id: 10,
            item_effect: 0,
        });
        assert_eq!(
            state.decide_with(&tables, 3000, &cast_revive, lookup),
            vec![SoundDecision {
                sound: "fallenshaman_resurrect_cast".into(),
                delay_ticks: 0,
                emitter: Some([100.0, 200.0]),
            }]
        );
        let shaman_s1 = WorldEvent::Monster(MonsterPacket::TargetActionAt {
            id: ServerUnitId(11),
            action: 13, // targeted mode::SKILL1
            position: Position { x: 100, y: 200 },
            target: d2_gs::monsters::UnitRef { unit_type: 1, id: ServerUnitId(10) },
            mode_data: 0,
        });
        assert!(state.decide_with(&tables, 3040, &shaman_s1, lookup).is_empty(), "deduped with 0x4C skill 181");

        // 4. Revived Fallen stands up in mode::SKILL1 -> fallenshaman_resurrect, and later dies again -> fallen_death_1!
        let fallen_s1 = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(10),
            action: 12, // untargeted mode::SKILL1
            position: Position { x: 100, y: 200 },
            mode_data: 0,
            hit_class: 0,
        });
        assert_eq!(
            state.decide_with(&tables, 3100, &fallen_s1, lookup),
            vec![SoundDecision {
                sound: "fallenshaman_resurrect".into(),
                delay_ticks: 0,
                emitter: Some([100.0, 200.0]),
            }]
        );
        assert_eq!(
            state.decide_with(&tables, 5000, &dt_fallen, lookup),
            vec![SoundDecision { sound: "fallen_death_1".into(), delay_ticks: 1, emitter: Some([100.0, 200.0]) }],
            "a resurrected Fallen that dies again plays its death sound again"
        );

        // 5. Fallen Shaman ShamanFire (skill 160 -> shafire1 TravelSound = monster_fireball).
        let cast_fire = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false,
            unit_type: 1,
            unit_id: 11,
            skill: 160,
            level: 1,
            x: 110,
            y: 200,
            item_effect: 0,
        });
        assert_eq!(
            state.decide_with(&tables, 6000, &cast_fire, lookup),
            vec![SoundDecision { sound: "monster_fireball".into(), delay_ticks: 0, emitter: Some([100.0, 200.0]) }]
        );

        // 6. Rogue Archer ATTACK1 -> weapon_bow_1 delayed 4 ticks.
        let archer_shot = WorldEvent::Monster(MonsterPacket::TargetActionAt {
            id: ServerUnitId(13),
            action: 10, // targeted mode::ATTACK1
            position: Position { x: 100, y: 200 },
            target: d2_gs::monsters::UnitRef { unit_type: 0, id: ServerUnitId(1) },
            mode_data: 0,
        });
        assert_eq!(
            state.decide_with(&tables, 7000, &archer_shot, lookup),
            vec![SoundDecision { sound: "weapon_bow_1".into(), delay_ticks: 4, emitter: Some([100.0, 200.0]) }]
        );

        // 7. Unique Boss (FE+LE+CE): 0x0C hit triggers LE charged bolt with 400ms lockout; DEATH triggers voice + FE + CE!
        let le_hit = WorldEvent::Cast(CastPacket::UnitHit { unit_type: 1, unit_id: 14, message: 0, hit_class: 3, life: 90 });
        assert_eq!(
            state.decide_with(&tables, 8000, &le_hit, lookup),
            vec![SoundDecision { sound: "sorceress_chargedbolt_1".into(), delay_ticks: 0, emitter: Some([100.0, 200.0]) }]
        );
        assert!(state.decide_with(&tables, 8200, &le_hit, lookup).is_empty(), "LE 400ms lockout");
        let boss_death = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(14),
            action: 8,
            position: Position { x: 100, y: 200 },
            mode_data: 0,
            hit_class: 3,
        });
        let cues = state.decide_with(&tables, 9000, &boss_death, lookup);
        let names: Vec<&str> = cues.iter().map(|c| c.sound.as_str()).collect();
        assert_eq!(names, vec!["zombie_death_1", "necromancer_corpseexp_1", "sorceress_frostnova"]);
    }

    #[test]
    fn installed_monster_combat_sounds() {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let (monstats, monsounds) = (read(MONSTATS_TXT), read(MONSOUNDS_TXT));
        let (superuniques, skills, missiles) = (Some(read(SUPERUNIQUES_TXT)), Some(read(SKILLS_TXT)), Some(read(MISSILES_TXT)));
        let t = MonsterSoundTables::parse(&monstats, &monsounds, superuniques.as_deref(), skills.as_deref(), missiles.as_deref()).unwrap();
        let fallen = t.entry("fallen1", false, None).expect("fallen1");
        assert_eq!(fallen.death.as_deref(), Some("fallen_death_1"));
        assert_eq!(fallen.hit.as_deref(), Some("fallen_hit_1"));
        assert_eq!(fallen.skill[0].as_deref(), Some("fallenshaman_resurrect"));
        let shaman = t.entry("fallenshaman1", false, None).expect("fallenshaman1");
        assert_eq!(shaman.death.as_deref(), Some("fallenshaman_death_1"));
        assert_eq!(shaman.skill[0].as_deref(), Some("fallenshaman_resurrect_cast"));
        assert_eq!(t.skill_stsound(181), Some("fallenshaman_resurrect_cast"));
        assert_eq!(t.skill_cast_sounds(160, Some("fallenshaman1")), vec!["monster_fireball"]);
        assert_eq!(t.ranged_attack_sound("cr_archer1", mode::ATTACK1), Some("weapon_bow_1"));
        assert!(t.skill_cast_sounds(193, None).contains(&"diablo_laser"));
        assert!(t.skill_cast_sounds(318, None).contains(&"baal_coldtrail"));
        assert!(t.skill_cast_sounds(345, None).contains(&"succubus_msissile_1"));

        // Connected Hirelings (Acts I, II, III, V): pain/death voices, skill cast sounds, & melee swing hooks.
        let rogue = t.entry("roguehire", false, None).expect("roguehire");
        assert_eq!(rogue.hit.as_deref(), Some("rogue_hit_1"));
        assert_eq!(rogue.death.as_deref(), Some("rogue_death_1"));
        assert!(t.skill_cast_sounds(336, Some("roguehire")).contains(&"weapon_bow_1"));
        assert!(t.skill_cast_sounds(7, Some("roguehire")).contains(&"amazon_firearrow_1"));
        assert!(t.skill_cast_sounds(11, Some("roguehire")).contains(&"amazon_coldarrow_1"));
        assert!(t.skill_cast_sounds(8, Some("roguehire")).contains(&"amazon_eyeofzeus"));

        let act2 = t.entry("act2hire", false, None).expect("act2hire");
        assert_eq!(act2.hit.as_deref(), Some("guard_hit_1"));
        assert_eq!(act2.death.as_deref(), Some("guard_death_1"));
        assert_eq!(act2.weapon1.as_deref(), Some("weapon_2ht_1"));
        assert!(t.skill_cast_sounds(10, Some("act2hire")).contains(&"weapon_1ht_1"));

        let act3 = t.entry("act3hire", false, None).expect("act3hire");
        assert_eq!(act3.hit.as_deref(), Some("ironwolf_hit_1"));
        assert_eq!(act3.death.as_deref(), Some("ironwolf_death_1"));
        assert!(t.skill_cast_sounds(38, Some("act3hire")).contains(&"sorceress_chargedbolt_1"));
        assert!(t.skill_cast_sounds(49, Some("act3hire")).contains(&"sorceress_lightning_1"));
        assert!(t.skill_cast_sounds(45, Some("act3hire")).contains(&"sorceress_icebolt_1"));
        assert!(t.skill_cast_sounds(55, Some("act3hire")).contains(&"sorceress_glacialspike_1"));
        assert!(t.skill_cast_sounds(47, Some("act3hire")).contains(&"sorceress_fireball_1"));
        assert!(t.skill_cast_sounds(41, Some("act3hire")).contains(&"sorceress_inferno"));
        assert!(t.skill_cast_sounds(52, Some("act3hire")).contains(&"sorceress_enchant"));

        let act5 = t.entry("act5hire1", false, None).expect("act5hire1");
        assert_eq!(act5.hit.as_deref(), Some("guard_hit_1"));
        assert_eq!(act5.death.as_deref(), Some("guard_death_1"));
        assert_eq!(hireling_melee_skill_swing(Some("act5hire1"), 126), Some("weapon_2hs_large_1"));
        assert_eq!(hireling_melee_skill_swing(Some("act5hire2"), 147), Some("weapon_2hs_large_1"));
        assert!(t.skill_cast_sounds(126, Some("act5hire1")).contains(&"barbarian_grunt_small_1"));
        assert!(t.skill_cast_sounds(139, Some("act5hire1")).contains(&"barbarian_grunt_small_1"));
        assert!(t.skill_cast_sounds(146, Some("act5hire1")).contains(&"barbarian_battlecry_1"));
        assert!(t.skill_cast_sounds(137, Some("act5hire1")).contains(&"barbarian_taunt_1"));

        // Connected Summons: Golems (Attack1/Hit/Death/Spawn), Skeleton Mages (4 elements), Druid Summons, Valkyrie/Decoy/Shadow.
        for (mid, atk, hit, dea) in [
            ("claygolem", Some("golemclay_attack_1"), Some("golemclay_hit_1"), Some("golemclay_death")),
            ("bloodgolem", Some("golemblood_attack_1"), Some("golemblood_hit_1"), Some("golemblood_death")),
            ("irongolem", Some("golemiron_attack_1"), Some("golemiron_hit_1"), Some("golemiron_death")),
            ("firegolem", Some("golemfire_attack_1"), Some("golemfire_hit_1"), Some("golemfire_death")),
            ("valkyrie", Some("amazon_valkyrie_attack_1"), Some("amazon_valkyrie_hit_1"), Some("amazon_valkyrie_death")),
            ("druidhawk", Some("druidraven_attack_1"), None, Some("druidraven_poof")),
            ("spiritwolf", Some("druidwolf_attack_1"), Some("druidwolf_hit_1"), Some("druidbear_emerge")),
            ("druidbear", Some("druidbear_attack_1"), Some("druidbear_hit_1"), None),
            ("oaksage", None, Some("druidspirit_hit_1"), Some("druidspirit_death_1")),
            ("shadowmaster", None, Some("assassin_shadow_hit_1"), Some("assassin_shadow_death_1")),
        ] {
            let e = t.entry(mid, false, None).unwrap_or_else(|| panic!("missing {mid}"));
            assert_eq!(e.attack1.as_deref(), atk, "{mid} attack1");
            assert_eq!(e.hit.as_deref(), hit, "{mid} hit");
            assert_eq!(e.death.as_deref(), dea, "{mid} death");
        }
        assert_eq!(t.entry("valkyrie", false, None).unwrap().init.as_deref(), Some("amazon_valkyrie_appear"));
        assert_eq!(t.entry("dopplezon", false, None).unwrap().init.as_deref(), Some("hydra_appear_1"));
        assert_eq!(t.skill_cast_sounds_elem(338, Some("necromage"), Some(0)), vec!["monster_poisonbolt"]);
        assert_eq!(t.skill_cast_sounds_elem(338, Some("necromage"), Some(1)), vec!["monster_icebolt_1"]);
        assert_eq!(t.skill_cast_sounds_elem(338, Some("necromage"), Some(2)), vec!["monster_fireball"]);
        assert_eq!(t.skill_cast_sounds_elem(338, Some("necromage"), Some(3)), vec!["monster_chargedbolt_1"]);
        assert!(t.skill_cast_sounds(294, Some("plaguepoppy")).contains(&"druidpod_attack_1"));
    }

    /// Verify all newly wired summon, Act boss death, and `S2C 0x89` quest-event audio cues
    /// resolve in installed `sounds.txt` and decode to non-zero 48 kHz stereo PCM.
    #[test]
    fn installed_summon_and_boss_death_audio_decodes_48k_stereo() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::mix::Mixer;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed sound tables");
        let cues = [
            // Necromancer summons (Golems + Skeleton Mages)
            "golemclay_attack_1", "golemclay_spawn", "golemclay_death",
            "golemblood_attack_1", "golemblood_spawn", "golemblood_death",
            "golemiron_attack_1", "golemiron_spawn", "golemiron_death",
            "golemfire_attack_1", "golemfire_spawn", "golemfire_death",
            "monster_poisonbolt", "monster_icebolt_1", "monster_fireball", "monster_chargedbolt_1",
            // Druid summons
            "druidraven_attack_1", "druidraven_poof",
            "druidwolf_attack_1", "druidwolf_hit_1",
            "druidbear_attack_1", "druidbear_hit_1", "druidbear_emerge",
            "druidspirit_hit_1", "druidspirit_death_1", "druidpod_attack_1",
            // Amazon & Assassin summons
            "amazon_valkyrie_appear", "amazon_valkyrie_attack_1", "amazon_valkyrie_hit_1", "amazon_valkyrie_death",
            "hydra_appear_1", "hydra_death_1",
            "assassin_shadow_kick_1", "assassin_shadow_hit_1", "assassin_shadow_death_1",
            // Act I-V boss death & S2C 0x89 quest event cues
            "bloodraven_death", "andariel_death", "andariel_fire_end",
            "greatermummy_death_1", "summoner_death", "duriel_death",
            "mephisto_death", "diablo_death", "baal_death", "baal_deathhead_1", "overseer_death_1",
            "cairn_success", "quest_horadric_staff_light", "quest_tainted_sun_flash_1",
            "quest_hellforge_smash", "quest_radament_holybolt_1",
            "quest_anyaicevent", "quest_nihlathakdeath", "quest_ancients_statue",
        ];
        let mut failures = Vec::new();
        for row in cues {
            let played = player.play(row, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                failures.push(format!("{row}: expected Started, got {played:?}"));
                continue;
            };
            let pcm = mixer.lock().unwrap().pull(16384).expect("mixer pull 48kHz stereo");
            mixer.lock().unwrap().stop(voice);
            assert_eq!(pcm.len(), 16384 * 2);
            if !pcm.iter().any(|v| v.abs() > 1e-4) {
                failures.push(format!("{row}: decoded all-zero PCM"));
            }
        }
        assert!(failures.is_empty(), "summon/boss/quest 48 kHz stereo PCM failures: {failures:#?}");
    }

    #[test]
    fn teleportation_unique_boss_and_ghostly_mod36() {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId};
        let mut reg = MonsterRegistry::new(None);
        // Assign a Teleportation (uMod 26) Unique Boss at (100, 100) and a plain monster at (100, 100).
        let _ = reg.apply(&MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(55),
            class: MonsterClassId(10),
            position: Position { x: 100, y: 100 },
            life: Life128(128),
            bits: vec![],
        }));
        let _ = reg.apply(&MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(56),
            class: MonsterClassId(10),
            position: Position { x: 100, y: 100 },
            life: Life128(128),
            bits: vec![],
        }));
        let _ = reg.apply_kind(ServerUnitId(55), 1, [UMOD_TELEPORT, 0, 0], false);
        // Small 1-subtile sync snap does NOT fire teleport; >= 3-subtile warp DOES fire teleport.
        let small = WorldEvent::Position { unit_type: 1, id: 55, position: Position { x: 101, y: 100 } };
        assert_eq!(MonsterSounds::detect_monster_teleport(&reg, &small), None);
        let warp = WorldEvent::Position { unit_type: 1, id: 55, position: Position { x: 108, y: 102 } };
        assert_eq!(MonsterSounds::detect_monster_teleport(&reg, &warp), Some((55, 1, Position { x: 108, y: 102 })));
        // Non-teleport monster warp does NOT fire teleport; MonTeleport cast (184) DOES fire teleport.
        let plain_warp = WorldEvent::Position { unit_type: 1, id: 56, position: Position { x: 108, y: 102 } };
        assert_eq!(MonsterSounds::detect_monster_teleport(&reg, &plain_warp), None);
        let mon_tele = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false, unit_type: 1, unit_id: 56, skill: 184, level: 1, x: 112, y: 105, item_effect: 0,
        });
        assert_eq!(MonsterSounds::detect_monster_teleport(&reg, &mon_tele), Some((56, 1, Position { x: 100, y: 100 })));
        // Dedupe prevents double-playing when MonTeleport cast + 0x15 warp arrive back-to-back.
        let mut ms = MonsterSounds::default();
        assert!(ms.allow_teleport((ServerUnitId(55), 1), 1000));
        assert!(!ms.allow_teleport((ServerUnitId(55), 1), 1050));
        assert!(ms.allow_teleport((ServerUnitId(55), 1), 1500));
        // Ghostly Champion flagged via monumod 36 (`ghostly`) OR `info.ghostly` renders translucent.
        let _ = reg.apply_kind(ServerUnitId(56), 2, [36, 0, 0], true);
        assert!(reg.get(ServerUnitId(56)).unwrap().instance.ghostly());
        assert!(!reg.get(ServerUnitId(55)).unwrap().instance.ghostly());
    }

    #[test]
    fn fallen_shaman_and_monster_casters_voice_travel_and_hit() {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let (monstats, monsounds) = (read(MONSTATS_TXT), read(MONSOUNDS_TXT));
        let (superuniques, skills, missiles) = (Some(read(SUPERUNIQUES_TXT)), Some(read(SKILLS_TXT)), Some(read(MISSILES_TXT)));
        let t = MonsterSoundTables::parse(&monstats, &monsounds, superuniques.as_deref(), skills.as_deref(), missiles.as_deref()).unwrap();
        // Fallen Shaman casting ShamanFire (160) -> monster_fireball + fallenshaman_attack_1 + delayed sorceress_firebolt_impact_1!
        let mut ms = MonsterSounds::default();
        let lookup = |id: ServerUnitId| (id == ServerUnitId(77)).then_some(UnitSoundInfo {
            spawn: 1,
            mode: mode::NEUTRAL,
            position: Position { x: 100, y: 200 },
            monstats_id: Some("fallenshaman1"),
            is_unique: false,
            superunique_key: None,
            umods: &[],
            necromage_elem: None,
            hireling_anim_rates: None,
        });
        let cast = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false, unit_type: 1, unit_id: 77, skill: 160, level: 1, x: 108, y: 200, item_effect: 0,
        });
        let cues = ms.decide_with(&t, 1000, &cast, lookup);
        let names: Vec<&str> = cues.iter().map(|c| c.sound.as_str()).collect();
        assert_eq!(names, vec!["monster_fireball", "fallenshaman_attack_1", "sorceress_firebolt_impact_1"]);
        assert_eq!(cues[1].delay_ticks, 3, "Att2Del = 3");
        assert!(cues[2].delay_ticks >= 3, "HitSound delayed to impact: {:?}", cues[2]);
        assert_eq!(cues[2].emitter, Some([108.0, 200.0]));
        // Fallen Shaman casting Resurrect (181) has stsound=fallenshaman_resurrect_cast, so no extra Attack2 voice.
        let res = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false, unit_type: 1, unit_id: 77, skill: 181, level: 1, x: 104, y: 200, item_effect: 0,
        });
        let cues_res = ms.decide_with(&t, 2000, &res, lookup);
        let res_names: Vec<&str> = cues_res.iter().map(|c| c.sound.as_str()).collect();
        assert_eq!(res_names, vec!["fallenshaman_resurrect_cast"]);
        // Systemic check across other monster caster projectiles with HitSound.
        assert_eq!(t.skill_missile_hit(334, None, None).map(|x| x.0), Some("sorceress_fireball_impact_1")); // MephistoMissile
        assert_eq!(t.skill_missile_hit(196, None, None).map(|x| x.0), Some("fingermage_bolt_impact_1")); // FingerMageSpider
        assert_eq!(t.skill_missile_hit(283, None, None).map(|x| x.0), Some("sorceress_fireball_impact_1")); // Imp Fireball
    }

    #[test]
    fn bone_wall_and_bone_prison_rise_burst_dedupe_and_death() {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId};
        let mut game = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let monstats = game.read_raw(MONSTATS_TXT).expect("monstats.txt");
        let monsounds = game.read_raw(MONSOUNDS_TXT).expect("monsounds.txt");
        let t = &MonsterSoundTables::parse(&monstats, &monsounds, None, None, None).expect("parse");
        let mut ms = MonsterSounds::default();
        let make_assign = |id: u32, x: u16| {
            WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
                id: ServerUnitId(id),
                class: MonsterClassId(369),
                position: Position { x, y: 200 },
                life: Life128(128),
                bits: Vec::new(),
            }))
        };
        let lookup_wall = |id: ServerUnitId| {
            Some(UnitSoundInfo {
                spawn: 1,
                mode: mode::NEUTRAL,
                position: Position { x: 100 + id.0 as u16, y: 200 },
                monstats_id: Some("bonewall"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            })
        };
        let c1 = ms.decide_with(t, 1000, &make_assign(1, 101), lookup_wall);
        let c2 = ms.decide_with(t, 1020, &make_assign(2, 102), lookup_wall);
        assert_eq!(c1.iter().map(|c| c.sound.as_str()).collect::<Vec<_>>(), vec!["skeleton_raise_1"]);
        assert!(c2.is_empty(), "multi-pillar Bone Wall burst deduped within 120 ms");

        let lookup_prison = |id: ServerUnitId| {
            Some(UnitSoundInfo {
                spawn: 1,
                mode: mode::NEUTRAL,
                position: Position { x: 110 + id.0 as u16, y: 200 },
                monstats_id: Some("boneprison2"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            })
        };
        let p1 = ms.decide_with(t, 1000, &make_assign(10, 110), lookup_prison);
        let p2 = ms.decide_with(t, 1040, &make_assign(11, 111), lookup_prison);
        assert_eq!(p1.iter().map(|c| c.sound.as_str()).collect::<Vec<_>>(), vec!["diablo_boneprison_rise"]);
        assert!(p2.is_empty(), "multi-pillar Bone Prison burst deduped within 120 ms");

        // Verify DeathSound lookup for bonewall and boneprison1..4.
        assert_eq!(
            t.entry("bonewall", false, None).and_then(|e| e.death.as_deref()),
            Some("necromancer_bonewall_death")
        );
        for bp in ["boneprison1", "boneprison2", "boneprison3", "boneprison4"] {
            assert_eq!(
                t.entry(bp, false, None).and_then(|e| e.death.as_deref()),
                Some("diablo_boneprison_death_1"),
                "DeathSound for {bp}"
            );
        }

        // Verify Raise Skeleton and Raise Skeletal Mage fresh spawn sound fallback (`monsounds.txt` `Skill1`).
        for skel in ["necroskeleton", "necromage"] {
            assert_eq!(summon_init_fallback(skel), Some("skeleton_raise_1"));
        }
        let lookup_skel = |id: ServerUnitId| {
            Some(UnitSoundInfo {
                spawn: 1,
                mode: mode::NEUTRAL,
                position: Position { x: 120 + id.0 as u16, y: 200 },
                monstats_id: Some("necroskeleton"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            })
        };
        let s1 = ms.decide_with(t, 2000, &make_assign(20, 120), lookup_skel);
        assert_eq!(s1.iter().map(|c| c.sound.as_str()).collect::<Vec<_>>(), vec!["skeleton_raise_1"]);
    }

    /// Priority 1 & 2 real-CASC table + 48 kHz stereo PCM verification sweep across all 5 Act Bosses
    /// (Andariel, Duriel, Mephisto, Diablo, Baal + Festering Appendages), Vampires, Archers, Oblivion Knights,
    /// and all 8 Farming Superuniques (Shenk, Eldritch, Pindleskin, Nihlathak, Izual, Hephasto, The Summoner, The Countess).
    #[test]
    fn boss_superunique_and_monster_audio_parity_48k_pcm() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::mix::Mixer;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).map_err(|e| e.0);
        let monstats = read_raw(MONSTATS_TXT).expect("monstats");
        let monsounds = read_raw(MONSOUNDS_TXT).expect("monsounds");
        let superuniques = read_raw(SUPERUNIQUES_TXT).ok();
        let skills = read_raw(SKILLS_TXT).ok();
        let missiles = read_raw(MISSILES_TXT).ok();
        let t = MonsterSoundTables::parse(&monstats, &monsounds, superuniques.as_deref(), skills.as_deref(), missiles.as_deref()).unwrap();

        // Priority 1: Act Bosses & iconic monsters
        assert!(t.skill_cast_sounds(164, Some("andariel")).contains(&"andariel_cast_large"));
        assert!(t.skill_cast_sounds(201, Some("andariel")).contains(&"andariel_cast_small"));
        assert_eq!(t.taunt_sound("andariel", true, None), Some("monster_andariel_taunt_1"));
        assert_eq!(t.skill_cast_sounds(107, Some("duriel")), vec!["paladin_charge_hd_dupe"]);
        assert_eq!(hireling_melee_skill_swing(Some("duriel"), 10), Some("weapon_giant_1"));
        assert_eq!(t.taunt_sound("duriel", true, None), Some("monster_duriel_taunt_1"));
        assert!(t.skill_cast_sounds(185, Some("mephisto")).contains(&"mephisto_lightning_cast"));
        assert!(t.skill_cast_sounds(186, Some("mephisto")).contains(&"mephisto_chargedbolt_cast"));
        assert!(t.skill_cast_sounds(192, Some("mephisto")).contains(&"object_poison_loop"));
        assert!(t.skill_cast_sounds(334, Some("mephisto")).contains(&"mephisto_orb"));
        assert!(t.skill_cast_sounds(346, Some("mephisto")).contains(&"sorceress_frostnova"));
        assert!(t.skill_cast_sounds(193, Some("diablo")).contains(&"diablo_laser"));
        assert!(t.skill_cast_sounds(194, Some("diablo")).contains(&"diablo_cold_cast"));
        assert!(t.skill_cast_sounds(195, Some("diablo")).contains(&"diablo_firecircle"));
        assert!(t.skill_cast_sounds(197, Some("diablo")).contains(&"diablo_firewall"));
        assert!(t.skill_cast_sounds(199, Some("diablo")).contains(&"diablo_boneprison_rise"));
        assert!(t.skill_cast_sounds(316, Some("baalcrab")).contains(&"baal_novacast"));
        assert!(t.skill_cast_sounds(317, Some("baalcrab")).contains(&"baal_missile_1"));
        assert!(t.skill_cast_sounds(318, Some("baalcrab")).contains(&"baal_coldtrail"));
        assert!(t.skill_cast_sounds(284, Some("baalcrab")).contains(&"monster_baal_taunt_1"));
        assert!(t.skill_cast_sounds(285, Some("baalcrab")).contains(&"necromancer_corpseexp_1"));
        assert!(t.skill_cast_sounds(315, Some("baalcrab")).contains(&"baal_summon"));
        assert_eq!(t.entry("baaltentacle1", false, None).and_then(|e| e.init.as_deref()), Some("baaltentacle_appear_1"));
        // Vampire CvtMo1=SC -> S1 = vampire_cast + missile travel/hit!
        assert_eq!(t.skill_monster_voice(169, "vampire1", false, None), Some(("vampire_cast", 0)));
        assert_eq!(t.skill_monster_voice(333, "vampire1", false, None), Some(("vampire_cast", 0)));
        assert!(t.skill_cast_sounds(169, Some("vampire1")).contains(&"monster_fireball"));
        assert!(t.skill_cast_sounds(170, Some("vampire1")).contains(&"object_fire_loop_magic"));
        assert!(t.skill_cast_sounds(341, Some("corruptrogue1")).contains(&"amazon_coldarrow_1"));
        assert!(t.skill_cast_sounds(212, Some("doomknight3")).contains(&"necromancer_curse_cast"));
        assert!(t.skill_cast_sounds(335, Some("doomknight3")).contains(&"monster_poisonbolt"));

        // Priority 2: Farming Superuniques (Shenk, Eldritch, Pindleskin, Nihlathak, Izual, Hephasto, Summoner, Countess)
        assert_eq!(boss_death_followup_for("overseer1", Some("Siege Boss")), Some(("catapult_hit_1", 25)));
        assert!(t.skill_cast_sounds(295, Some("overseer1")).contains(&"overseer_whipcrack_1"));
        assert!(t.skill_cast_sounds(290, Some("overseer1")).contains(&"overseer_attract_1"));
        assert!(t.skill_cast_sounds(291, Some("overseer1")).contains(&"overseer_healcast_1"));
        assert_eq!(boss_death_followup_for("minion1", Some("Megaflow Rectifier")), Some(("minion_death_a1", 0)));
        assert_eq!(t.skill_cast_sounds(107, Some("reanimatedhorde5")), vec!["paladin_charge_hd_dupe"]);
        assert!(t.skill_cast_sounds(293, Some("reanimatedhorde5")).contains(&"reanimatedhorde_getup_1"));
        assert!(t.skill_cast_sounds(351, Some("nihlathakboss")).contains(&"necromancer_corpse_cast"));
        assert!(t.skill_cast_sounds(351, Some("nihlathakboss")).contains(&"necromancer_corpseexp_1"));
        assert!(t.skill_cast_sounds(323, Some("nihlathakboss")).contains(&"druid_arcticblast"));
        assert_eq!(t.taunt_sound("nihlathakboss", true, Some("Nihlathak Boss")), Some("monster_nihlathak_taunt_1"));
        assert_eq!(t.taunt_sound("izual", true, None), Some("monster_izual_taunt_1"));
        assert_eq!(t.taunt_sound("hephasto", true, Some("The Feature Creep")), Some("monster_smith_taunt_1"));
        assert_eq!(t.taunt_sound("summoner", true, Some("The Summoner")), Some("monster_summoner_taunt_1"));
        assert_eq!(t.taunt_sound("corruptrogue3", true, Some("The Countess")), Some("monster_countess_taunt_1"));
        assert!(t.skill_cast_sounds(321, Some("corruptrogue3")).contains(&"object_fire_loop_magic"));

        // Verify EVERY newly wired/audited boss & superunique cue decodes to non-zero 48 kHz stereo PCM via Redirect HD.
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("ItemPlayer");
        let cues = [
            "andariel_cast_large", "andariel_cast_small", "monster_andariel_taunt_1",
            "paladin_charge_hd_dupe", "weapon_giant_1", "monster_duriel_taunt_1",
            "mephisto_lightning_cast", "mephisto_chargedbolt_cast", "mephisto_orb", "object_poison_loop", "monster_mephisto_taunt_1",
            "diablo_laser_cast", "diablo_cold_cast", "diablo_fire_cast", "diablo_boneprison_rise", "monster_diablo_taunt_1",
            "baal_novacast", "baal_missilecast", "baal_coldtrail", "baal_summon", "baal_teleport",
            "monster_baal_taunt_1", "monster_baal_taunt_3", "baaltentacle_appear_1",
            "vampire_cast", "amazon_coldarrow_1", "necromancer_curse_cast",
            "overseer_whipcrack_1", "overseer_attract_1", "overseer_healcast_1", "catapult_hit_1",
            "minion_death_a1", "reanimatedhorde_getup_1", "reanimatedhorde_death_1",
            "monster_nihlathak_taunt_1", "necromancer_corpse_cast", "necromancer_corpseexp_1", "druid_arcticblast",
            "monster_izual_taunt_1", "izual_death", "izual_spirit_appear",
            "monster_smith_taunt_1", "smith_death",
            "monster_summoner_taunt_1", "summoner_death",
            "monster_countess_taunt_1", "countess_death", "object_fire_loop_magic",
        ];
        let mut failures = Vec::new();
        for row in cues {
            let played = player.play(row, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                failures.push(format!("{row}: expected Started, got {played:?}"));
                continue;
            };
            let pcm = mixer.lock().unwrap().pull(16384).expect("pull");
            mixer.lock().unwrap().stop(voice);
            if !pcm.iter().any(|v| v.abs() > 1e-4) {
                failures.push(format!("{row}: all-zero PCM"));
            }
        }
        assert!(failures.is_empty(), "ord28 48 kHz PCM failures: {failures:#?}");
    }

    /// Verify `scimitar_appear_1` (Loop=1) is rejected by `is_oneshot_init`, unique FE/CE/LE death
    /// bursts fire cleanly (with LE deduped against a preceding 0x0C), and `MonsterPacket::Removed` drops owned
    /// delayed pending cues so removed monsters never leak delayed `Loop=1` voices.
    #[test]
    fn unique_enchant_death_and_init_loop_guard() {
        assert!(!is_oneshot_init("scimitar_appear_1"));
        assert!(!is_oneshot_init("mephisto_loop"));
        assert!(is_oneshot_init("amazon_valkyrie_appear"));

        let tables = fixture_tables();
        let mut tracker = MonsterSounds::default();
        let lookup = |id: ServerUnitId| -> Option<UnitSoundInfo<'static>> {
            (id.0 == 14).then_some(UnitSoundInfo {
                spawn: 1,
                mode: mode::NEUTRAL,
                position: Position { x: 100, y: 200 },
                monstats_id: Some("zombie1"),
                is_unique: true,
                superunique_key: None,
                umods: &[UMOD_FIRE, UMOD_LIGHT, UMOD_COLD],
                necromage_elem: None,
                hireling_anim_rates: None,
            })
        };
        let death = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(14),
            action: 8,
            position: Position { x: 100, y: 200 },
            mode_data: 0,
            hit_class: 0,
        });
        let le_hit = WorldEvent::Cast(CastPacket::UnitHit {
            unit_type: 1,
            unit_id: 14,
            message: 0x06,
            hit_class: 0,
            life: 64,
        });
        let le_cues: Vec<String> = tracker.decide_with(&tables, 900, &le_hit, lookup).into_iter().map(|c| c.sound).collect();
        assert!(le_cues.contains(&"sorceress_chargedbolt_1".to_owned()), "LE UnitHit burst missing: {le_cues:?}");
        let cues: Vec<String> = tracker.decide_with(&tables, 1000, &death, lookup).into_iter().map(|c| c.sound).collect();
        assert!(cues.contains(&"necromancer_corpseexp_1".to_owned()), "FE death burst missing: {cues:?}");
        assert!(cues.contains(&"sorceress_frostnova".to_owned()), "CE death burst missing: {cues:?}");

        // Verify pending cue ownership cleanup on MonsterPacket::Removed.
        tracker.pending.push(PendingCue {
            due_ms: 2000,
            owner: Some(ServerUnitId(14)),
            sound: "sorceress_chargedbolt_1".to_owned(),
            emitter: Some([100.0, 200.0]),
            loop_ms: None,
        });
        let mut sounds = crate::item_sounds::ItemSounds::silent("test");
        let reg = MonsterRegistry::new(None);
        tracker.observe(
            &mut sounds,
            &reg,
            None,
            1100,
            &WorldEvent::Monster(MonsterPacket::Removed {
                unit: d2_gs::monsters::UnitRef { unit_type: 1, id: ServerUnitId(14) },
            }),
        );
        assert!(tracker.pending.is_empty(), "pending cues of removed monster must be pruned");
    }

    #[test]
    fn iron_wolf_inferno_aligns_with_sc_action_frame_and_stream_duration() {
        let monstats = b"Id\tCode\tMonSound\tUMonSound\nact3hire\tIW\tact3hire\tact3hire\n";
        let monsounds = b"Id\tHitSound\tHitDelay\tDeathSound\tDeaDelay\nact3hire\tironwolf_hit_1\t0\tironwolf_death_1\t0\n";
        let skills = b"skill\t*Id\tanim\tsrvdofunc\tsrvmissilea\nInferno\t41\tSQ\t19\tinfernoflame1\n";
        let missiles = b"Missile\t*ID\tTravelSound\ninfernoflame1\t60\tsorceress_inferno\n";
        let tables = MonsterSoundTables::parse(monstats, monsounds, None, Some(skills), Some(missiles)).unwrap();

        assert_eq!(tables.skill_cast_anim_mode(41, Some("act3hire")), "SC");
        assert_eq!(tables.skill_cast_anim_mode(41, Some("fetish1")), "SQ");
        assert_eq!(inferno_stream_loop_ms(1), (18 + 17) * TICK_MS);
        assert_eq!(inferno_stream_loop_ms(6), (18 + 25) * TICK_MS);
        assert_eq!(inferno_stream_loop_ms(20), (18 + 46) * TICK_MS);

        if let Some(installed) = MonsterSoundTables::installed() {
            assert_eq!(installed.anim_action_ticks("act3hire", "SC", 0), 7);
            assert_eq!(installed.anim_action_ticks("act3hire", "A1", 0), 6);
            let mut tracker = MonsterSounds::default();
            let cast = WorldEvent::Cast(CastPacket::OnUnit {
                queued: false,
                unit_type: 1,
                unit_id: 99,
                skill: 41,
                level: 6,
                target_type: 1,
                target_id: 100,
                item_effect: 0,
            });
            let lookup = |id: ServerUnitId| (id == ServerUnitId(99)).then_some(UnitSoundInfo {
                spawn: 1,
                mode: mode::CAST,
                position: Position { x: 100, y: 100 },
                monstats_id: Some("act3hire"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            });
            let cues = tracker.decide_with(installed, 1000, &cast, lookup);
            let inferno = cues.iter().find(|c| c.sound == "sorceress_inferno").expect("sorceress_inferno cue");
            assert_eq!(inferno.delay_ticks, 7, "Iron Wolf Inferno cue must align to IWSC1HS frame 7");
        }
    }

    #[test]
    fn izual_death_and_izualghost_spawn_deduplicates_spirit_appear_cue() {
        let monstats = b"Id\tCode\tMonSound\tUMonSound\nizual\tIZ\tizual\tizual\nizualghost\tIG\tizualghost\tizualghost\n";
        let monsounds = b"Id\tHitSound\tHitDelay\tDeathSound\tDeaDelay\tInit\nizual\t\t0\tizual_death\t0\t\nizualghost\t\t0\t\t0\tizual_spirit_appear\n";
        let tables = MonsterSoundTables::parse(monstats, monsounds, None, None, None).unwrap();
        let mut tracker = MonsterSounds::default();

        // Izual dies -> emits izual_death + izual_spirit_appear followup.
        let izual_death = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(401),
            action: 8,
            position: Position { x: 100, y: 100 },
            mode_data: 0,
            hit_class: 0,
        });
        let lookup = |id: ServerUnitId| match id.0 {
            401 => Some(UnitSoundInfo {
                spawn: 1,
                mode: mode::DEATH,
                position: Position { x: 100, y: 100 },
                monstats_id: Some("izual"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            }),
            402 => Some(UnitSoundInfo {
                spawn: 1,
                mode: mode::NEUTRAL,
                position: Position { x: 100, y: 100 },
                monstats_id: Some("izualghost"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            }),
            _ => None,
        };
        let death_cues = tracker.decide_with(&tables, 1000, &izual_death, lookup);
        assert!(death_cues.iter().any(|c| c.sound == "izual_death"));
        assert_eq!(death_cues.iter().filter(|c| c.sound == "izual_spirit_appear").count(), 1);

        // Server spawns izualghost 3 ticks (120 ms) later -> Init must not duplicate izual_spirit_appear.
        let ghost_assign = WorldEvent::Monster(MonsterPacket::Assign(d2_gs::monsters::MonsterAssign {
            id: ServerUnitId(402),
            class: d2_gs::monsters::MonsterClassId(406),
            position: Position { x: 100, y: 100 },
            life: d2_gs::monsters::Life128(128),
            bits: Vec::new(),
        }));
        let ghost_cues = tracker.decide_with(&tables, 1120, &ghost_assign, lookup);
        assert!(
            !ghost_cues.iter().any(|c| c.sound == "izual_spirit_appear"),
            "duplicate izual_spirit_appear on immediate izualghost spawn: {ghost_cues:?}"
        );

        // Standalone izualghost spawn in a fresh area still emits izual_spirit_appear.
        let mut fresh = MonsterSounds::default();
        let fresh_cues = fresh.decide_with(&tables, 5000, &ghost_assign, lookup);
        assert_eq!(fresh_cues.iter().filter(|c| c.sound == "izual_spirit_appear").count(), 1);
    }

    #[test]
    fn assassin_trap_skills_dedupe_missile_loops_and_wire_turret_cues() {
        let monstats = b"Id\tCode\tMonSound\tUMonSound\n\
            wakeofdestruction\tW5\t\t\n\
            infernosentry\tW5\t\t\n\
            chargeboltsentry\tW4\tlightningsentry\t\n\
            lightningsentry\tW4\tlightningsentry\t\n\
            deathsentry\tW4\tlightningsentry\t\n";
        let monsounds = b"Id\tHitSound\tHitDelay\tDeathSound\tDeaDelay\tInit\n\
            lightningsentry\t\t0\tlightninggenerator_death_1\t1\tlightninggenerator_loop\n";
        let skills = b"skill\t*Id\tstsound\tdosound\tsrvdofunc\tsrvmissile\tsrvmissilea\tcltmissile\tcltmissilea\n\
            Wake Of Destruction Sentry\t281\t\t\t125\t\twake of destruction maker\t\twake of destruction maker\n\
            BoltSentry\t306\t\t\t17\t\tsentrychargedbolt\t\tsentrychargedbolt\n\
            mon inferno sentry\t311\t\t\t95\t\tinferno sentry 1\t\tinferno sentry 1\n\
            mon death sentry\t312\t\t\t55\t\t\t\tcorpseexplosion\n\
            sentry lightning\t313\t\t\t\tsentrylightningbolt\t\tsentrylightningbolt\t\n\
            death sentry ltng\t324\t\t\t\tsentrylightningbolt2\t\tsentrylightningbolt2\t\n";
        let missiles = b"Missile\t*ID\tTravelSound\tHitSound\tVel\n\
            wake of destruction maker\t517\tsorceress_inferno\t\t10\n\
            sentrychargedbolt\t495\tsorceress_chargedbolt_1\t\t12\n\
            inferno sentry 1\t523\tsorceress_inferno\t\t12\n\
            sentrylightningbolt\t526\tsorceress_lightning_1\t\t30\n\
            sentrylightningbolt2\t641\tsorceress_lightning_1\t\t30\n";
        let tables = MonsterSoundTables::parse(monstats, monsounds, None, Some(skills), Some(missiles)).unwrap();

        // Fire turrets emit dedicated CASC cast cues without duplicating `sorceress_inferno`.
        assert_eq!(tables.skill_cast_sounds(281, Some("wakeofdestruction")), vec!["wake_of_fire_cast_hd"]);
        assert_eq!(tables.skill_cast_sounds(311, Some("infernosentry")), vec!["turret_inferno_cast_hd"]);
        // Lightning/Death/Bolt sentries do not duplicate TravelSound loops owned by `castapi::trap`.
        for (skill, mon) in [
            (306, "chargeboltsentry"),
            (312, "deathsentry"),
            (313, "lightningsentry"),
            (324, "deathsentry"),
        ] {
            assert!(
                tables.skill_cast_sounds(skill, Some(mon)).is_empty(),
                "trap skill {skill} ({mon}) must not duplicate missile TravelSound: {:?}",
                tables.skill_cast_sounds(skill, Some(mon))
            );
        }
        // Fire turrets emit `turret_death_1` (delay 1 tick) on expiry/death.
        assert_eq!(boss_death_followup("wakeofdestruction"), Some(("turret_death_1", 1)));
        assert_eq!(boss_death_followup("infernosentry"), Some(("turret_death_1", 1)));
    }

    #[test]
    fn installed_assassin_trap_audio_cues_resolve_to_pcm() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::mix::Mixer;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item tables");
        for cue in ["wake_of_fire_cast_hd", "turret_inferno_cast_hd", "turret_death_1"] {
            let played = player.play(cue, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                panic!("assassin trap cue {cue} did not start cleanly: {played:?}");
            };
            let pcm = mixer.lock().unwrap().pull(16_384).expect("48kHz stereo PCM");
            mixer.lock().unwrap().stop(voice);
            assert!(
                pcm.iter().any(|v| v.abs() > 1e-4),
                "assassin trap cue {cue} rendered silent 48 kHz PCM"
            );
        }
    }
}
