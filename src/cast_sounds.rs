//! Local hero cast sounds for all classes. The connected client leaves `scene_hooks::sound_cast` inert
//! so only this path plays cast cues.
//!
//! The 1.14d server normally omits the caster's own cast, so start sounds play on send. In skills.txt,
//! `stsound` plays on the caster and `stsoundclass` requires a player matching `charclass`. Item casts use
//! `ItemCastSound` separately. `dosound` and `tgtsound` belong to the action frame.
//!
//! The `stsuccessonly` flag (bit 12) normally suppresses failed starts. This path does not check Leap
//! destinations, Whirlwind paths or corpses before playing. A server refusal (0x5A) can arrive later.
//! In D2R mode, Engorge, Consume and Bind Demon wait for an authoritative successful start.
//! Neither a cast broadcast nor a minion snapshot establishes success.
//! Local sounds play centred in 2D with an 80-point priority boost.
//!
//! Off switch: `D2R_CLIENT_CAST_SOUNDS=0`.
//!
//! # Start sound delay
//!
//! With `stsounddelay` (bit 13), both start sounds use the 25 Hz clock shared with sounds.txt `Compound`.
//! The fallback delay is `(frame * 256 + 128) / speed - 3` ticks, where [`SKILL_START_FRAMES`] is indexed
//! by the weapons.txt `hit class` row in hitclass.txt. Unarmed players use row 1 (`hth`).
//!
//! Attack speed scales the base animation speed by the attack rate plus a diminished bonus
//! `120 * v / (120 + v)`, clamped to 15..=175 percent. The player rate defaults to 100 (stat 68).
//! Subtract weapons.txt `speed`, averaging the two speeds for dual wielding.
//!
//! Fallback assumptions and limitations
//!
//! - Assume an attack mode speed of 256 ([`ANIM_DATA_SPEED`]) and that the mode has changed before send.
//! - Prefer the right weapon, then the left. The fallback omits dual-wield swaps and skill speed bonuses
//!   from Frenzy, Fanaticism and Burst of Speed.
//! - At the base speed the Barbarian grunts of Bash, Stun, Concentrate and Berserk start 3 frames (0.12 s) after the
//!   press with a one-handed swing weapon and 5 frames (0.20 s) with a two-handed one.
//!
//! Off switch: `D2R_CAST_SOUND_DELAY=0` (the start sounds play at the send, as before).

use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const ENV: &str = "D2R_CLIENT_CAST_SOUNDS";
pub const SKILLS_TXT: &str = "data/global/excel/skills.txt";
pub const PLAYERCLASS_TXT: &str = "data/global/excel/playerclass.txt";

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

pub const ENV_DELAY: &str = "D2R_CAST_SOUND_DELAY";
pub const WEAPONS_TXT: &str = "data/global/excel/weapons.txt";
pub const HITCLASS_TXT: &str = "data/global/excel/hitclass.txt";

pub fn delay_on() -> bool {
    std::env::var(ENV_DELAY).map_or(true, |v| v.trim() != "0")
}

/// Skill start frames by weapon hit class at animation speed 256.
pub const SKILL_START_FRAMES: [u32; 14] = [0, 6, 6, 6, 8, 8, 6, 8, 6, 6, 0, 0, 0, 0];
/// HYPOTHESIS: the animdata speed of a player attack mode (module note).
pub const ANIM_DATA_SPEED: u32 = 256;
/// hitclass.txt row of `hth`, the hit class of a player without a weapon.
pub const HIT_CLASS_HTH: u8 = 1;

/// The caster inputs of a delayed start sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartDelay {
    /// hitclass.txt row.
    pub hit_class: u8,
    /// Animation speed in 1/256 frames per tick.
    pub anim_speed: u32,
}

impl StartDelay {
    /// Scaled start frame minus three ticks, or `None` for an unknown hit class.
    pub fn frames(self) -> Option<i32> {
        let n = *SKILL_START_FRAMES.get(usize::from(self.hit_class))?;
        i32::try_from((n * 256 + 128) / self.anim_speed.max(1)).ok().map(|f| f - 3)
    }
}

/// Scale the default animation speed by the effective attack rate.
pub fn attack_anim_speed(attackrate: i32, faster_attack: i32) -> u32 {
    attack_anim_speed_for_base(ANIM_DATA_SPEED, attackrate, faster_attack)
}

/// `base_rate` plus the diminished bonus `120 * v / (120 + v)`, unclamped.
pub fn raw_rate(base_rate: i32, bonus: i32) -> i32 {
    let diminished = match bonus {
        0 => 0,
        v => (120 * v).checked_div(120 + v).unwrap_or(0),
    };
    base_rate + diminished
}

/// Effective IAS or FCR percentage: [`raw_rate`] clamped to 15..=175.
pub fn rate_percent(base_rate: i32, bonus: i32) -> u32 {
    raw_rate(base_rate, bonus).clamp(15, 175).unsigned_abs()
}

/// Scale the `anim_speed` of an `animdata.d2` record
/// (e.g. `208` for Druid `DZSC*` or Assassin `AIA1HT1`, `227` for `AIA2HT1`, `256` for `AMA1BOW`).
pub fn attack_anim_speed_for_base(animdata_speed: u32, base_rate: i32, bonus: i32) -> u32 {
    (animdata_speed.max(1) * rate_percent(base_rate, bonus) / 100).max(1)
}

/// One parsed record from `data/global/animdata.d2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimRecord {
    pub frames_per_dir: u32,
    pub anim_speed: u32,
    /// First action/missile/skill trigger frame (flag `1`=attack/cast, `2`=missile, `4`=skill).
    pub action_frame: Option<u32>,
    /// First explicit sound trigger frame (flag `3`=sound), when present.
    pub sound_frame: Option<u32>,
}

impl AnimRecord {
    /// Classic 25 Hz trigger tick for this COF at effective `rate_percent` (15..=175; 100 = unbuffed base speed).
    pub fn trigger_ticks(self, rate_percent: u32) -> u32 {
        let frame = self.action_frame.or(self.sound_frame).unwrap_or(self.frames_per_dir / 2);
        let eff_speed = (self.anim_speed.max(1) * rate_percent.clamp(15, 175) / 100).max(1);
        ((frame * 256 + 128) / eff_speed).max(1)
    }

    /// Classic 25 Hz full animation cycle length (ticks) at effective `rate_percent` (15..=175).
    /// Round `frames * 256 / effective_speed` up to a whole tick.
    pub fn cycle_ticks(self, rate_percent: u32) -> u32 {
        let eff_speed = (self.anim_speed.max(1) * rate_percent.clamp(15, 175) / 100).max(1);
        ((self.frames_per_dir.max(1) * 256 + eff_speed - 1) / eff_speed).max(4)
    }
}

/// Full `data/global/animdata.d2` + `plrtype.txt` table for generic animation-driven sound timing across all hero
/// classes, weapon classes, skills, and monsters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnimData {
    records: std::collections::HashMap<String, AnimRecord>,
    class_tokens: Vec<String>,
}

impl AnimData {
    pub fn parse(animdata_bytes: &[u8], plrtype_bytes: Option<&[u8]>) -> Result<Self, String> {
        let mut records = std::collections::HashMap::with_capacity(3800);
        let mut off = 0usize;
        for _bucket in 0..256 {
            let cnt = animdata_bytes
                .get(off..off + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| format!("{ANIMDATA_D2}: truncated bucket header"))? as usize;
            off += 4;
            for _ in 0..cnt {
                let rec = animdata_bytes
                    .get(off..off + 160)
                    .ok_or_else(|| format!("{ANIMDATA_D2}: truncated record"))?;
                off += 160;
                let end = rec[..8].iter().position(|&b| b == 0).unwrap_or(8);
                let name = String::from_utf8_lossy(&rec[..end]).trim().to_ascii_uppercase();
                if name.is_empty() {
                    continue;
                }
                let frames_per_dir = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
                let anim_speed = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);
                let flags = &rec[16..160];
                let limit = (frames_per_dir as usize).min(flags.len());
                let mut action_frame = None;
                let mut sound_frame = None;
                for (f, &flag) in flags[..limit].iter().enumerate() {
                    if action_frame.is_none() && matches!(flag, 1 | 2 | 4) {
                        action_frame = Some(f as u32);
                    }
                    if sound_frame.is_none() && flag == 3 {
                        sound_frame = Some(f as u32);
                    }
                }
                records.insert(name, AnimRecord { frames_per_dir, anim_speed, action_frame, sound_frame });
            }
        }
        let mut class_tokens = Vec::new();
        if let Some(bytes) = plrtype_bytes {
            let t = d2r_audio::tables::Tsv::parse(bytes);
            if t.has("Token") {
                for r in &t.rows {
                    let tok = t.get(r, "Token").trim().to_ascii_uppercase();
                    if tok.len() == 2 {
                        class_tokens.push(tok);
                    }
                }
            }
        }
        if class_tokens.is_empty() {
            class_tokens = ["AM", "SO", "NE", "PA", "BA", "DZ", "AI"].into_iter().map(str::to_owned).collect();
        }
        Ok(Self { records, class_tokens })
    }

    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static TABLE: OnceLock<Option<AnimData>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        TABLE.get_or_init(|| {
            let anim = CatalogFiles::read(files, ANIMDATA_D2).ok()?;
            let plr = CatalogFiles::read(files, PLRTYPE_TXT).ok();
            match Self::parse(&anim, plr.as_deref()) {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("cast sounds: animdata.d2 not parsed ({e})");
                    None
                }
            }
        })
        .as_ref()
    }

    pub fn record(&self, cof: &str) -> Option<AnimRecord> {
        self.records.get(&cof.trim().to_ascii_uppercase()).copied()
    }

    pub fn class_token(&self, class: u8) -> Option<&str> {
        self.class_tokens.get(usize::from(class)).map(String::as_str)
    }

    /// Resolve a player COF (`<class_token><mode><wclass>`) with authentic fallbacks (`A1`, `HTH`, `SC`).
    pub fn player_record(&self, class: u8, mode: &str, wclass: &str) -> Option<AnimRecord> {
        let tok = self.class_token(class)?;
        let mode = mode.trim().to_ascii_uppercase();
        let wc = wclass.trim().to_ascii_uppercase();
        let candidates = [
            format!("{tok}{mode}{wc}"),
            format!("{tok}{mode}HTH"),
            format!("{tok}A1{wc}"),
            format!("{tok}SC{wc}"),
            format!("{tok}SCHTH"),
        ];
        candidates.iter().find_map(|c| self.records.get(c).copied())
    }

    /// Classic 25 Hz trigger tick for a player animation COF at effective `rate_percent` (15..=175).
    pub fn player_action_ticks(&self, class: u8, mode: &str, wclass: &str, rate_percent: u32) -> Option<u32> {
        self.player_record(class, mode, wclass).map(|r| r.trigger_ticks(rate_percent))
    }

    /// Faster Hit Recovery cycle in 25 Hz ticks for `<tok>GH<wc>` at `50 + diminished(fhr)` percent.
    pub fn fhr_cycle_ticks(&self, class: u8, wclass: &str, fhr: i32) -> Option<u32> {
        let rec = self.player_record(class, "GH", wclass)?;
        let rate = rate_percent(50, fhr.max(0));
        let eff_speed = (rec.anim_speed.max(1) * rate / 100).max(1);
        let raw = (rec.frames_per_dir.max(1) * 256 + eff_speed - 1) / eff_speed;
        Some(raw.saturating_sub(1).max(3))
    }

    /// Classic 25 Hz Faster Block Rate (`BL` mode) cycle ticks for `class` / `wclass` at `fbr` bonus
    /// (`holy_shield` adds D2's classic +50% effective block rate, giving Paladin 2-frame block).
    pub fn fbr_cycle_ticks(&self, class: u8, wclass: &str, fbr: i32, holy_shield: bool) -> Option<u32> {
        let rec = self.player_record(class, "BL", wclass)?;
        let base = if holy_shield { 100 } else { 50 };
        let rate = rate_percent(base, fbr.max(0));
        let eff_speed = (rec.anim_speed.max(1) * rate / 100).max(1);
        let raw = (rec.frames_per_dir.max(1) * 256 + eff_speed - 1) / eff_speed;
        Some(raw.saturating_sub(1).max(2))
    }

    /// Classic 25 Hz trigger tick for a monster animation COF (`<mon_code><mode><wclass>`).
    /// Checks `HTH` first and then common monster weapon classes (`1HS`, `2HS`, `BOW`, `2HT`, `1HT`, `STF`)
    /// so non-HTH combat families (Corrupt Rogues `CR`, Iron Wolves `IW`, Act 5 Mercs `GM`, Guards `0A`, Fetishes `FK`)
    /// resolve their authentic `animdata.d2` action frames too.
    pub fn monster_action_ticks(&self, mon_code: &str, mode: &str) -> Option<u32> {
        self.monster_action_ticks_at(mon_code, mode, 100)
    }

    pub fn monster_action_ticks_at(&self, mon_code: &str, mode: &str, rate_percent: u32) -> Option<u32> {
        let tok = mon_code.trim().to_ascii_uppercase();
        let mode = mode.trim().to_ascii_uppercase();
        let wclasses = ["HTH", "1HS", "2HS", "BOW", "2HT", "1HT", "STF"];
        let modes = [mode.as_str(), "A2", "A1", "SC", "S1"];
        for m in modes {
            for wc in wclasses {
                if let Some(r) = self.records.get(&format!("{tok}{m}{wc}")).copied() {
                    return Some(r.trigger_ticks(rate_percent));
                }
            }
        }
        None
    }
}

/// Per-cast local hero animation timing context (weapons COF class + animation rates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeroAnimContext {
    pub weapon_class: [u8; 3],
    /// attackrate + diminished IAS - weapon speed, unclamped (sequences subtract 30 before clamping).
    pub attack_rate: i32,
    /// `other_animrate` (stat 69).
    pub other_anim_rate: i32,
    pub cast_rate_pct: u32,
}

impl Default for HeroAnimContext {
    fn default() -> Self {
        Self { weapon_class: *b"HTH", attack_rate: 100, other_anim_rate: 100, cast_rate_pct: 100 }
    }
}

impl HeroAnimContext {
    /// The attack mode rate percent.
    pub fn attack_rate_pct(&self) -> u32 {
        self.attack_rate.clamp(15, 175).unsigned_abs()
    }

    pub fn weapon_class_str(&self) -> &str {
        std::str::from_utf8(&self.weapon_class).unwrap_or("HTH")
    }
}

fn wclass_bytes(s: &str) -> [u8; 3] {
    let up = s.trim().to_ascii_uppercase();
    let b = up.as_bytes();
    if b.len() >= 3 { [b[0], b[1], b[2]] } else { *b"HTH" }
}

/// weapons.txt `hit class` (as the hitclass.txt row), `speed`, and COF weapon class (`wclass`/`2handedwclass`,
/// `2handed`, `1or2handed`) by item code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HitClasses {
    weapons: BTreeMap<String, (u8, i32)>,
    wclasses: BTreeMap<String, ([u8; 3], [u8; 3], bool, bool)>,
}

impl HitClasses {
    pub fn parse(weapons: &[u8], hitclass: &[u8]) -> Result<Self, String> {
        let h = d2r_audio::tables::Tsv::parse(hitclass);
        if !h.has("Code") {
            return Err(format!("{HITCLASS_TXT}: no Code column"));
        }
        let rows: Vec<String> = h.rows.iter().map(|r| h.get(r, "Code").trim().to_owned()).collect();
        let w = d2r_audio::tables::Tsv::parse(weapons);
        for col in ["code", "hit class", "speed"] {
            if !w.has(col) {
                return Err(format!("{WEAPONS_TXT}: no {col} column"));
            }
        }
        let mut out = BTreeMap::new();
        let mut wclasses = BTreeMap::new();
        let has_wclass = w.has("wclass");
        let has_2h_wclass = w.has("2handedwclass");
        let has_2h = w.has("2handed");
        let has_1or2 = w.has("1or2handed");
        for r in &w.rows {
            let code = w.get(r, "code").trim().to_ascii_lowercase();
            let class = w.get(r, "hit class").trim();
            let Some(row) = rows.iter().position(|c| c == class).and_then(|i| u8::try_from(i).ok()) else { continue };
            let speed = w.get(r, "speed").trim().parse::<i32>().unwrap_or(0);
            if !code.is_empty() {
                out.insert(code.clone(), (row, speed));
                let raw1 = if has_wclass { w.get(r, "wclass").trim() } else { "" };
                let raw2 = if has_2h_wclass { w.get(r, "2handedwclass").trim() } else { "" };
                let two_handed = has_2h && w.get(r, "2handed").trim() == "1";
                let one_or_two = has_1or2 && w.get(r, "1or2handed").trim() == "1";
                let wc1 = if raw1.len() == 3 { wclass_bytes(raw1) } else { *b"   " };
                let wc2 = if raw2.len() == 3 { wclass_bytes(raw2) } else { *b"   " };
                if wc1 != *b"   " || wc2 != *b"   " {
                    wclasses.insert(code, (wc1, wc2, two_handed, one_or_two));
                }
            }
        }
        Ok(Self { weapons: out, wclasses })
    }

    /// The installed tables, read once; None (one line) when they cannot be read.
    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static ROWS: OnceLock<Option<HitClasses>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| {
            let read = |rel: &str| CatalogFiles::read(files, rel).map_err(|e| format!("{rel}: {e}"));
            match read(WEAPONS_TXT).and_then(|w| Ok((w, read(HITCLASS_TXT)?))).and_then(|(w, h)| Self::parse(&w, &h)) {
                Ok(rows) => Some(rows),
                Err(e) => {
                    eprintln!("cast sounds: start sound delay not applied: {e}");
                    None
                }
            }
        })
        .as_ref()
    }

    /// (hitclass.txt row, weapons.txt speed) of a weapon code.
    pub fn weapon(&self, code: &str) -> Option<(u8, i32)> {
        self.weapons.get(&code.to_ascii_lowercase()).copied()
    }

    /// COF 3-char weapon class (`BOW`, `XBW`, `1HS`, `2HS`, `1HT`, `2HT`, `STF`, `HT1`, etc.) of a weapon code.
    pub fn weapon_class(&self, code: &str) -> Option<[u8; 3]> {
        self.weapon_class_for(code, false)
    }

    /// COF 3-char weapon class of `code`, selecting `wclass` (1-handed) over `2handedwclass` when
    /// `single_hand` is true and the weapon has `1or2handed == 1` (e.g. Barbarian wielding Colossus Blade one-handed
    /// alongside a shield or a second weapon).
    pub fn weapon_class_for(&self, code: &str, single_hand: bool) -> Option<[u8; 3]> {
        let &(wc1, wc2, two_handed, one_or_two) = self.wclasses.get(&code.to_ascii_lowercase())?;
        if two_handed && !(single_hand && one_or_two) && wc2 != *b"   " {
            Some(wc2)
        } else if wc1 != *b"   " {
            Some(wc1)
        } else if wc2 != *b"   " {
            Some(wc2)
        } else {
            None
        }
    }

    /// Resolve full animation timing context (COF weapon class + attack/cast rate percentages) for `[right, left]` arms.
    pub fn anim_context(&self, arms: [Option<&str>; 2], attackrate: Option<i32>, faster_attack: i32, faster_cast: i32) -> HeroAnimContext {
        self.anim_context_for_class(None, arms, false, attackrate, faster_attack, faster_cast)
    }

    /// Resolve the COF weapon class for the hero and equipped arms (Barbarian
    /// `1or2handed` swords dual-wield -> `1SS` or with shield -> `1HS`; `1HS`+`1HT` -> `1JS` and `1HT`+`1HS` -> `1ST`;
    /// Assassin dual claws -> `HT2`).
    pub fn anim_context_for_class(
        &self,
        class: Option<u8>,
        arms: [Option<&str>; 2],
        has_shield: bool,
        attackrate: Option<i32>,
        faster_attack: i32,
        faster_cast: i32,
    ) -> HeroAnimContext {
        let (wclass, speed) = self.weapon_rate_for_class(class, arms, has_shield);
        HeroAnimContext {
            weapon_class: wclass,
            attack_rate: raw_rate(attackrate.unwrap_or(100) - speed, faster_attack),
            cast_rate_pct: rate_percent(100, faster_cast),
            ..Default::default()
        }
    }

    /// COF weapon class and attack rate penalty for `[right, left]` weapon codes. Subtract the weapons.txt
    /// `speed` of a single weapon or the mean for two weapons.
    pub fn weapon_rate_for_class(&self, class: Option<u8>, arms: [Option<&str>; 2], has_shield: bool) -> ([u8; 3], i32) {
        let right = arms[0].and_then(|c| self.weapon(c).map(|w| (c, w)));
        let left = arms[1].and_then(|c| self.weapon(c).map(|w| (c, w)));
        let mut rate = 0;
        let is_barb = class == Some(4);
        let is_sin = class == Some(6);
        let wclass = match (right, left) {
            (Some((rc, (_, r))), Some((lc, (_, l)))) => {
                rate += -(r + l) / 2;
                let rwc = self.weapon_class_for(rc, true).unwrap_or(*b"1HS");
                let lwc = self.weapon_class_for(lc, true).unwrap_or(*b"1HS");
                match (&rwc, &lwc) {
                    (b"HT1", b"HT1") => *b"HT2",
                    (b"1HS", b"1HS") => *b"1SS",
                    (b"1HT", b"1HT") => *b"1JT",
                    (b"1HS", b"1HT") => *b"1JS",
                    (b"1HT", b"1HS") => *b"1ST",
                    _ if is_sin && (rwc == *b"HT1" || lwc == *b"HT1") => *b"HT2",
                    _ => rwc,
                }
            }
            (Some((c, (hc, speed))), None) | (None, Some((c, (hc, speed)))) => {
                rate -= speed;
                let single_hand = is_barb && has_shield;
                self.weapon_class_for(c, single_hand).unwrap_or_else(|| match hc {
                    10 => *b"BOW",
                    11 => *b"XBW",
                    2 | 3 => *b"1HS",
                    4 | 5 => *b"2HS",
                    6 => *b"1HT",
                    7 => *b"2HT",
                    8 | 9 => *b"STF",
                    12 => *b"HT1",
                    _ => *b"HTH",
                })
            }
            (None, None) => *b"HTH",
        };
        (wclass, -rate)
    }

    /// The start delay inputs of a hero with arm weapons `[right, left]` (weapons.txt codes), the server's base
    /// attackrate (stat 68; None: 100) and the total faster attack rate (module note). Err: an arm code without a
    /// weapons.txt row.
    pub fn hero(&self, arms: [Option<&str>; 2], attackrate: Option<i32>, faster_attack: i32) -> Result<StartDelay, String> {
        let row = |code: Option<&str>| match code {
            Some(c) => self.weapon(c).map(Some).ok_or_else(|| format!("weapon `{c}`: no weapons.txt row with a hit class")),
            None => Ok(None),
        };
        let (right, left) = (row(arms[0])?, row(arms[1])?);
        let mut rate = attackrate.unwrap_or(100);
        let hit_class = match (right, left) {
            (Some((class, r)), Some((_, l))) => {
                rate += -(r + l) / 2;
                class
            }
            (Some((class, speed)), None) | (None, Some((class, speed))) => {
                rate -= speed;
                class
            }
            (None, None) => HIT_CLASS_HTH,
        };
        Ok(StartDelay { hit_class, anim_speed: attack_anim_speed(rate, faster_attack) })
    }
}

/// The start sound columns of one skills.txt row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartRow {
    pub name: String,
    pub stsound: Option<String>,
    pub stsoundclass: Option<String>,
    /// playerclass.txt id of `charclass` (the `Expansion` row skipped); None: no class.
    pub charclass: Option<u8>,
    pub delay: bool,
    pub success_only: bool,
    pub passive: bool,
    /// Skills.txt `dosound` (caster) and `tgtsound` (confirmed target) of the do frame.
    pub dosound: Option<String>,
    pub tgtsound: Option<String>,
    /// skills.txt `prgsound` (e.g. Arctic Blast 230 `druid_windcast`, Tiger Strike 254
    /// `assassin_chargeup_tiger_1`, Cobra Strike 265 `assassin_chargeup_cobra_1`).
    pub prgsound: Option<String>,
    /// skills.txt `anim` COF mode (`A1`, `A2`, `SC`, `TH`, `KK`, `S1`..`S4`, `SQ`).
    pub anim: Option<String>,
    /// skills.txt `cltdofunc` (the classic client do function, [`SEQ_SOUND_DOFUNCS`]).
    pub cltdofunc: Option<u32>,
    /// skills.txt `dosound a` (a player caster) and `dosound b` (a monster caster).
    pub dosound_a: Option<String>,
    pub dosound_b: Option<String>,
    /// skills.txt `seqtrans` (the AnimData mode of an SQ skill) and `seqnum` (its sequence).
    pub seqtrans: Option<String>,
    pub seqnum: Option<u8>,
    /// skills.txt `UseAttackRate` = 1.
    pub use_attack_rate: bool,
    pub cltmissile: Option<String>,
    pub srvmissile: Option<String>,
    pub cltmissilea: Option<String>,
}

impl StartRow {
    pub fn primary_missile(&self) -> Option<&str> {
        self.cltmissile.as_deref().or(self.srvmissile.as_deref()).or(self.cltmissilea.as_deref())
    }
}

/// skills.txt start sounds by skill id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CastSounds {
    rows: BTreeMap<u32, StartRow>,
    d2r: bool,
}

/// What a sent cast starts: the sounds.txt rows to play now, and one line per policy that applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtSend {
    pub play: Vec<String>,
    pub notes: Vec<String>,
    /// Start delay of every row in `play`, classic frames (0: now).
    pub delay_ticks: u32,
}

/// playerclass.txt codes in id order (`Expansion` and other code-less rows skipped).
pub fn class_codes(playerclass: &[u8]) -> Result<Vec<String>, String> {
    let t = d2r_audio::tables::Tsv::parse(playerclass);
    if !t.has("Code") {
        return Err(format!("{PLAYERCLASS_TXT}: no Code column"));
    }
    Ok(t.rows.iter().map(|r| t.get(r, "Code").trim().to_owned()).filter(|c| !c.is_empty()).collect())
}

impl CastSounds {
    pub fn parse(skills: &[u8], playerclass: &[u8]) -> Result<Self, String> {
        let codes = class_codes(playerclass)?;
        let t = d2r_audio::tables::Tsv::parse(skills);
        for col in ["*Id", "skill", "charclass", "stsound", "stsoundclass", "stsounddelay", "stsuccessonly"] {
            if !t.has(col) {
                return Err(format!("{SKILLS_TXT}: no {col} column"));
            }
        }
        let cell = |r: &[String], c: &str| Some(t.get(r, c).trim().to_owned()).filter(|s| !s.is_empty());
        let mut rows = BTreeMap::new();
        for r in &t.rows {
            let Ok(id) = t.get(r, "*Id").trim().parse::<u32>() else { continue };
            let charclass = cell(r, "charclass").and_then(|c| codes.iter().position(|k| *k == c)).and_then(|i| u8::try_from(i).ok());
            rows.insert(id, StartRow {
                name: t.get(r, "skill").trim().to_owned(),
                stsound: cell(r, "stsound"),
                stsoundclass: cell(r, "stsoundclass"),
                charclass,
                delay: t.get(r, "stsounddelay").trim() == "1",
                success_only: t.get(r, "stsuccessonly").trim() == "1",
                passive: t.get(r, "passive").trim() == "1",
                dosound: t.has("dosound").then(|| cell(r, "dosound")).flatten(),
                tgtsound: t.has("tgtsound").then(|| cell(r, "tgtsound")).flatten(),
                prgsound: t.has("prgsound").then(|| cell(r, "prgsound")).flatten(),
                anim: t.has("anim").then(|| cell(r, "anim")).flatten(),
                cltdofunc: t.has("cltdofunc").then(|| cell(r, "cltdofunc")).flatten().and_then(|v| v.parse().ok()),
                dosound_a: t.has("dosound a").then(|| cell(r, "dosound a")).flatten(),
                dosound_b: t.has("dosound b").then(|| cell(r, "dosound b")).flatten(),
                seqtrans: t.has("seqtrans").then(|| cell(r, "seqtrans")).flatten(),
                seqnum: t.has("seqnum").then(|| cell(r, "seqnum")).flatten().and_then(|v| v.parse().ok()).filter(|&n| n > 0),
                use_attack_rate: t.has("UseAttackRate") && t.get(r, "UseAttackRate").trim() == "1",
                cltmissile: t.has("cltmissile").then(|| cell(r, "cltmissile")).flatten(),
                srvmissile: t.has("srvmissile").then(|| cell(r, "srvmissile")).flatten(),
                cltmissilea: t.has("cltmissilea").then(|| cell(r, "cltmissilea")).flatten(),
            });
        }
        Ok(Self { rows, d2r: crate::ruleset::d2r() })
    }

    /// The installed tables, read once through the active game files; None (one line) when they cannot be read.
    pub fn installed() -> Option<&'static Self> {
        use d2r_assets::item_catalog::CatalogFiles;
        static ROWS: OnceLock<Option<CastSounds>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| {
            let read = |rel: &str| CatalogFiles::read(files, rel).map_err(|e| format!("{rel}: {e}"));
            match read(SKILLS_TXT).and_then(|s| Ok((s, read(PLAYERCLASS_TXT)?))).and_then(|(s, p)| Self::parse(&s, &p)) {
                Ok(rows) => Some(rows),
                Err(e) => {
                    eprintln!("cast sounds: hero cast start sounds silent: {e}");
                    None
                }
            }
        })
        .as_ref()
    }

    pub fn row(&self, skill: u32) -> Option<&StartRow> {
        self.rows.get(&skill)
    }

    fn warlock_success_start(&self, skill: u32) -> Option<&StartRow> {
        if !self.d2r || !matches!(skill, 379 | 381 | 382) {
            return None;
        }
        self.row(skill).filter(|r| r.charclass == Some(7) && !r.passive && r.success_only)
    }

    // Blood Oath has a start row despite being passive. A cast broadcast must
    // not turn a passive skill into an audible cast or allocate a silent voice.
    fn warlock_passive(&self, skill: u32) -> bool {
        self.d2r && self.row(skill).is_some_and(|r| r.charclass == Some(7) && r.passive)
    }

    /// The start sounds of `skill` sent by a hero of playerclass id `class` (module rule).
    pub fn at_send(&self, class: Option<u8>, skill: u32, delay: Option<StartDelay>) -> AtSend {
        self.at_send_anim(class, skill, delay, None, None)
    }

    /// [`Self::at_send`] with `animdata.d2` COF action-frame scheduling for `stsounddelay == 1` skills
    /// across ALL 7 hero classes and ALL weapon classes (including bows, crossbows, and Assassin claws where
    /// legacy `SKILL_START_FRAMES` has `0`), falling back to `StartDelay` when `animdata.d2` is absent.
    pub fn at_send_anim(
        &self,
        class: Option<u8>,
        skill: u32,
        delay: Option<StartDelay>,
        anim_ctx: Option<HeroAnimContext>,
        anim: Option<&AnimData>,
    ) -> AtSend {
        let mut out = AtSend::default();
        let Some(r) = self.rows.get(&skill) else {
            out.notes.push(format!("skill {skill}: no skills.txt row"));
            return out;
        };
        if self.warlock_passive(skill) {
            return out;
        }
        if self.warlock_success_start(skill).is_some() {
            out.notes.push(format!("skill {skill} {}: stsuccessonly: waiting for server confirmation", r.name));
            return out;
        }
        if let Some(s) = &r.stsound {
            // CASC `paladin_charge` redirects to `paladin_charge_hd` (Volume Min/Max 0/0, silent);
            // use the authentic audible CASC HD row `paladin_charge_hd_dupe` (Volume 40/80) for Charge (107).
            let mapped = if s.eq_ignore_ascii_case("paladin_charge") {
                "paladin_charge_hd_dupe"
            } else {
                s.as_str()
            };
            out.play.push(mapped.to_owned());
        }
        if let Some(s) = &r.stsoundclass {
            if class.is_some() && class == r.charclass {
                out.play.push(s.clone());
            }
        }
        // skills with blank `stsound`/`stsoundclass` whose `prgsound` carries their one-shot cast/charge cue
        // (e.g. Arctic Blast 230 `druid_windcast`, Tiger Strike 254 `assassin_chargeup_tiger_1`, Cobra Strike 265
        // `assassin_chargeup_cobra_1`). Skills that already have `stsound` (e.g. Hurricane 250 `druid_windcast` +
        // looping `prgsound = druid_hurricane`) keep their looping `prgsound` on the missile/state lifecycle host.
        if out.play.is_empty()
            && let Some(s) = &r.prgsound
        {
            out.play.push(s.clone());
        }
        if out.play.is_empty() {
            return out;
        }
        if r.delay {
            let mode = r.anim.as_deref().unwrap_or("A1");
            if let (Some(ad), Some(cls), Some(ctx)) = (anim, class, anim_ctx)
                && let Some(ticks) = ad.player_action_ticks(cls, mode, ctx.weapon_class_str(), ctx.attack_rate_pct())
            {
                let delayed = ticks.saturating_sub(3).max(1);
                out.delay_ticks = delayed;
                out.notes.push(format!(
                    "skill {skill} {}: stsounddelay animdata ({} {} @ {}%): {delayed} ticks (action {ticks})",
                    r.name, mode, ctx.weapon_class_str(), ctx.attack_rate_pct()
                ));
            } else {
                match delay.map(|d| (d, d.frames())) {
                    Some((d, Some(frames))) => {
                        out.delay_ticks = frames.max(0).unsigned_abs();
                        out.notes.push(format!(
                            "skill {skill} {}: stsounddelay: hit class {} at animation speed {}: {frames} frames",
                            r.name, d.hit_class, d.anim_speed
                        ));
                    }
                    Some((d, None)) => out.notes.push(format!("skill {skill} {}: stsounddelay: hit class {} has no table entry", r.name, d.hit_class)),
                    None => out.notes.push(format!("skill {skill} {}: stsounddelay not applied (no caster weapon inputs)", r.name)),
                }
            }
        }
        if r.success_only {
            out.notes.push(format!("skill {skill} {}: stsuccessonly: played at the send (client start function not run; KNOWN DIFFERENCE)", r.name));
        }
        out
    }
}

fn warlock_caps(caps: u32) -> bool {
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
    let required = REQUIRED_CAPABILITIES | CAP_WARLOCK;
    caps & required == required && caps & !ALL_CAPABILITIES == 0
}

/// One per game session. Successful casts share a strictly increasing, nonzero
/// serial across owners and skills. Gaps are allowed.
#[derive(Default)]
pub struct WarlockStartSounds {
    last_serial: u32,
}

impl WarlockStartSounds {
    fn take_start<'a>(
        &mut self,
        rows: &'a CastSounds,
        caps: u32,
        serial: u32,
        skill_id: u16,
    ) -> Option<&'a str> {
        if !warlock_caps(caps) || serial <= self.last_serial {
            return None;
        }
        let row = rows.warlock_success_start(u32::from(skill_id))?;
        self.last_serial = serial;
        row.stsound.as_deref()
    }

    // Test a live wire receipt with private rows. Leave the installed cache and
    // process-wide negotiation untouched for concurrent classic tests.
    #[cfg(test)]
    pub(crate) fn take_native_start_for_test<'a>(
        &mut self,
        rows: &'a mut CastSounds,
        caps: u32,
        success: crate::wire::native::WarlockSuccess,
    ) -> Option<&'a str> {
        rows.d2r = true;
        self.take_start(rows, caps, success.serial, success.skill_id)
    }

    /// Call only for a validated live success event. Positions are confirmed subtiles.
    #[allow(clippy::too_many_arguments)]
    pub fn confirmed(
        &mut self,
        sounds: &mut crate::item_sounds::ItemSounds,
        serial: u32,
        owner_id: u32,
        skill_id: u16,
        local_id: u32,
        emitter: Option<[f32; 2]>,
        listener: Option<[f32; 2]>,
    ) {
        let Some(rows) = CastSounds::installed() else { return };
        let caps = crate::ruleset::negotiated_caps();
        let Some(cue) = self.take_start(rows, caps, serial, skill_id) else { return };
        if !on() {
            return;
        }
        if owner_id == local_id {
            sounds.play_hero_after(cue, 0);
        } else if let (Some(e), Some(l)) = (emitter, listener) {
            sounds.play_at(cue, e, l);
        } else {
            sounds.play_resolved(cue);
        }
    }
}

pub use remote_ward::RemoteWardSounds;

mod remote_ward {
    use super::*;
    use crate::play::movement::others::{OtherLife, OtherUnit, OthersTracker};
    use crate::world::ClientWorld;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::skill_casts::CastPacket;

    const WARD: u32 = 387;
    const WARLOCK: u8 = 7;

    struct WardCast {
        generation: u32,
        serial: u32,
        release_ms: u64,
        pending: bool,
    }

    // Stat stores are keyed by GUID. After reassignment wait for a fresh state
    // list and disregard gear totals while any inherited item is still equipped.
    struct Reassigned {
        inherited: Vec<(u32, u32)>,
        has_snapshot: bool,
    }

    /// Session-local. Each live peer holds at most one action and its last seen cast serial.
    #[derive(Default)]
    pub struct RemoteWardSounds {
        casts: BTreeMap<u32, WardCast>,
        reused: BTreeMap<u32, Reassigned>,
        local_removed: bool,
    }

    fn caster(event: &WorldEvent) -> Option<u32> {
        match event {
            WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id, skill, item_effect: 0, .. })
                if u32::from(*skill) == WARD => Some(*unit_id),
            WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: 0, unit_id, skill: WARD, item_effect: 0, .. }) => Some(*unit_id),
            _ => None,
        }
    }

    fn peer(players: &OthersTracker, local: u32, id: u32) -> Option<&OtherUnit> {
        players.units.get(&id).filter(|u| {
            id != local && u.class == WARLOCK && u.corpse_of.is_none() && u.life == OtherLife::Alive
        })
    }

    fn point(p: Position) -> [f32; 2] {
        [f32::from(p.x), f32::from(p.y)]
    }

    fn equipped(item: &crate::live_items::LiveItem, id: u32) -> bool {
        use crate::live_items::{Holder, Place};
        item.holder == (Holder::Unit { unit_type: 0, unit_id: id }) && matches!(item.place, Place::Equipped(_))
    }

    // Sample the caster's visible gear and states at receipt. The published movement
    // speed can still be from the previous batch. Never use the listener's FCR.
    fn action_ticks(world: &ClientWorld, id: u32, row: &StartRow, reused: Option<&Reassigned>) -> Option<u32> {
        let anim = AnimData::installed()?;
        let stale_gear = reused.is_some_and(|r| r.inherited.iter().any(|&(item, spawn)| {
            world.items.get(item).is_some_and(|i| i.spawn == spawn && equipped(i, id))
        }));
        let (weapon_class, items) = if stale_gear {
            (*b"HTH", Vec::new())
        } else {
            (unit_weapon_rate(&world.items, id, WARLOCK)?.0, world.resistance.unit_item_totals(&world.items, id))
        };
        let states = if reused.is_none_or(|r| r.has_snapshot) {
            world.resistance.unit_state_totals(id)
        } else {
            Vec::new()
        };
        let fcr = crate::play::movement::others::ItemSpeed::of_parts(&items, &states, None).faster_cast;
        let weapon = std::str::from_utf8(&weapon_class).ok()?;
        let mode = row.anim.as_deref().filter(|&m| m == "SC")?;
        let token = anim.class_token(WARLOCK)?;
        let record = anim.record(&format!("{token}{mode}{weapon}"))
            .or_else(|| anim.record(&format!("{token}{mode}HTH")))?;
        record.action_frame?;
        Some(record.trigger_ticks(rate_percent(100, fcr.max(0))))
    }

    impl RemoteWardSounds {
        pub fn owns(skill: u32) -> bool {
            skill == WARD && crate::ruleset::d2r()
        }

        /// Observe every reduced frame, including retirement followed by reassignment
        /// in one batch. A pass without a packet still drains due actions.
        pub fn advance(
            &mut self,
            world: &ClientWorld,
            players: &OthersTracker,
            event: Option<&WorldEvent>,
            now_ms: u64,
            sounds: &mut crate::item_sounds::ItemSounds,
        ) {
            if !Self::owns(WARD) {
                return;
            }
            self.step(world, players, event, now_ms, crate::ruleset::negotiated_caps(), |cue, emitter, listener| {
                sounds.play_at(cue, emitter, listener);
            });
        }

        fn step(
            &mut self,
            world: &ClientWorld,
            players: &OthersTracker,
            event: Option<&WorldEvent>,
            now_ms: u64,
            caps: u32,
            mut play: impl FnMut(&str, [f32; 2], [f32; 2]),
        ) {
            let Some(local) = world.player_id else {
                self.casts.clear();
                return;
            };
            match event {
                Some(WorldEvent::PlayerAssigned { id, name, .. }) if *id == local => {
                    self.local_removed = !name.split(|&b| b == 0).next().unwrap_or_default()
                        .eq_ignore_ascii_case(world.character().as_bytes());
                    self.casts.clear();
                }
                Some(WorldEvent::PlayerAssigned { id, .. }) => {
                    self.casts.remove(id);
                    self.reused.remove(id);
                    if peer(players, local, *id).is_some_and(|u| u.generation > 1) {
                        let inherited = world.items.items().filter(|i| equipped(i, *id)).map(|i| (i.id, i.spawn)).collect();
                        self.reused.insert(*id, Reassigned { inherited, has_snapshot: false });
                    }
                }
                Some(WorldEvent::UnitState(raw)) if !self.reused.is_empty() && raw.first() == Some(&0xAA) => {
                    if let Some(header) = crate::wire::state_header::state_header(raw)
                        && header.unit_type == 0
                        && let Some(r) = self.reused.get_mut(&header.unit_id)
                    {
                        r.has_snapshot = world.resistance.unit_states_known(header.unit_id);
                    }
                }
                Some(WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }))
                    if unit.unit_type == 0 && unit.id.0 == local => self.local_removed = true,
                Some(WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player }))
                    if *player == local => self.local_removed = true,
                Some(WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete
                    | WorldEvent::Motion(d2_gs::movement::ServerMotion::Terminated)) => {
                    self.casts.clear();
                    self.reused.clear();
                    return;
                }
                _ => {}
            }
            self.reused.retain(|id, _| players.units.contains_key(id));
            let incoming = event.and_then(caster);
            if self.casts.is_empty() && incoming.is_none() {
                return;
            }
            let Some(listener) = world.position.filter(|_| {
                !self.local_removed && warlock_caps(caps)
                    && world.hud.skill_owner.is_some_and(|owner| owner.unit_id() == local)
            }) else {
                self.casts.clear();
                return;
            };
            self.casts.retain(|&id, entry| {
                peer(players, local, id).is_some_and(|u| {
                    u.generation == entry.generation && u.cast.is_some_and(|c| c.skill == WARD)
                })
            });
            if incoming.is_none() && (event.is_some() || !self.casts.values().any(|c| c.pending)) {
                return;
            }
            if !on() {
                self.casts.clear();
                return;
            }
            let Some(row) = CastSounds::installed().and_then(|rows| rows.row(WARD))
                .filter(|r| r.charclass == Some(WARLOCK) && !r.passive && !r.success_only && !r.delay)
            else { return };
            let action = row.dosound.as_deref().filter(|&s| Some(s) != row.stsound.as_deref() && do_on());
            for (&id, entry) in &mut self.casts {
                if entry.pending && now_ms >= entry.release_ms && (event.is_none() || incoming == Some(id)) {
                    entry.pending = false;
                    if let Some(cue) = action {
                        play(cue, point(players.units[&id].confirmed), point(listener));
                    }
                }
            }
            let Some(id) = incoming else { return };
            let Some(u) = peer(players, local, id) else { return };
            let Some(cast) = u.cast.filter(|c| c.skill == WARD) else { return };
            // Both broadcast shapes increment the tracker serial. Coalesce repeats
            // before this cast's action without shifting its original deadline.
            if let Some(last) = self.casts.get_mut(&id)
                && (last.serial == cast.serial || cast.at_ms < last.release_ms)
            {
                last.serial = cast.serial;
                return;
            }
            if let Some(start) = row.stsound.as_deref() {
                play(start, point(u.confirmed), point(listener));
            }
            let ticks = action_ticks(world, id, row, self.reused.get(&id));
            self.casts.insert(id, WardCast {
                generation: u.generation,
                serial: cast.serial,
                release_ms: cast.at_ms.saturating_add(u64::from(ticks.unwrap_or(0)) * 40),
                pending: action.is_some() && ticks.is_some(),
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        mod overlay_audio;
        use d2_gs::d2r::{ALL_CAPABILITIES, REQUIRED_CAPABILITIES};
        use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
        use d2_gs::unit_states::{StateMessage, StateStat};

        fn assign(id: u32, name: &str, class: u8, x: u16) -> WorldEvent {
            WorldEvent::PlayerAssigned { id, name: name.as_bytes().to_vec(), class, position: Position { x, y: 80 } }
        }

        fn point_cast(unit_id: u32, skill: u32, queued: bool) -> WorldEvent {
            WorldEvent::Cast(CastPacket::AtPoint {
                unit_type: 0, unit_id, queued, skill, level: 1, x: 90, y: 92, item_effect: 0,
            })
        }

        fn unit_cast(unit_id: u32, unit_type: u8, queued: bool) -> WorldEvent {
            WorldEvent::Cast(CastPacket::OnUnit {
                unit_type, unit_id, queued, skill: WARD as u16, level: 1, target_type: 0, target_id: 1, item_effect: 0,
            })
        }

        fn remove(id: u32) -> WorldEvent {
            WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 0, id: ServerUnitId(id) } })
        }

        struct Session {
            world: ClientWorld,
            players: OthersTracker,
            sounds: RemoteWardSounds,
            caps: u32,
            heard: Vec<(String, [f32; 2], [f32; 2])>,
        }

        impl Session {
            fn new() -> Self {
                d2r_assets::gamefiles::require();
                let mut s = Self {
                    world: ClientWorld::new("Listener"),
                    players: OthersTracker::default(),
                    sounds: RemoteWardSounds::default(),
                    caps: ALL_CAPABILITIES,
                    heard: Vec::new(),
                };
                s.receive(0, assign(1, "Listener", 1, 50));
                s.receive(0, assign(2, "Caster", WARLOCK, 55));
                s
            }

            fn receive(&mut self, now: u64, event: WorldEvent) {
                self.world.apply(&event);
                self.players.observe(&event, self.world.player_id, false, &|_| None, now);
                self.step(now, Some(&event));
            }

            fn step(&mut self, now: u64, event: Option<&WorldEvent>) {
                self.sounds.step(&self.world, &self.players, event, now, self.caps, |cue, emitter, listener| {
                    self.heard.push((cue.to_owned(), emitter, listener));
                });
            }

            fn fcr(&mut self, now: u64, unit_id: u32, value: i32) {
                let snapshot = StateMessage::All {
                    unit_type: 0, unit_id,
                    states: vec![(3, Some(vec![StateStat { stat: 105, param: 0, value }]))],
                };
                let raw = snapshot.to_server_message(|s| self.world.resistance.send_width(s)).unwrap().encode();
                self.receive(now, WorldEvent::UnitState(raw));
            }
        }

        #[test]
        fn remote_ward_release_uses_current_positions_and_one_deadline_for_both_shapes() {
            let mut s = Session::new();
            let row = CastSounds::installed().unwrap().row(WARD).unwrap();
            let start = row.stsound.clone().unwrap();
            let action = row.dosound.clone().unwrap();
            assert_ne!(start, action);
            s.receive(10, unit_cast(2, 0, false));
            s.receive(20, point_cast(2, WARD, false));
            s.receive(30, WorldEvent::Position { unit_type: 0, id: 2, position: Position { x: 59, y: 79 } });
            s.receive(40, WorldEvent::Position { unit_type: 0, id: 1, position: Position { x: 48, y: 81 } });
            s.step(329, None);
            assert_eq!(s.heard, [(start.clone(), [55., 80.], [50., 80.])]);
            s.step(330, None);
            s.step(350, None);
            s.step(355, Some(&point_cast(2, WARD, false))); // same reduced serial
            assert_eq!(s.heard.len(), 2);
            assert_eq!(s.heard[1], (action.clone(), [59., 79.], [48., 81.]));
            s.receive(700, point_cast(2, WARD, false));
            s.step(1020, None);
            assert_eq!(s.heard[2].0, start);
            assert_eq!(s.heard[3].0, action);
        }

        #[test]
        fn remote_ward_rate_is_per_peer_and_frozen_at_cast_across_reassignment() {
            use crate::resistance_feed::{ITEMSTATCOST, ResistanceFeed};
            use d2r_assets::item_catalog::CatalogFiles;
            let mut s = Session::new();
            // This fixture sends native stat widths even in a default classic test process.
            let data = CatalogFiles::read(d2r_assets::gamefiles::require(), ITEMSTATCOST).unwrap();
            s.world.resistance = ResistanceFeed::parse(&String::from_utf8_lossy(&data)).unwrap();
            s.world.resistance.player_assigned(1);
            s.receive(1, assign(3, "Second", WARLOCK, 60));
            s.fcr(2, 2, 120);
            s.receive(10, point_cast(2, WARD, false));
            s.receive(10, unit_cast(3, 0, false));
            s.fcr(20, 3, 120);
            s.step(209, None);
            assert_eq!(s.heard.len(), 2);
            s.step(210, None);
            assert_eq!(s.heard.len(), 3);
            assert_eq!(s.heard[2].1, [55., 80.]);
            s.step(330, None);
            assert_eq!(s.heard[3].1, [60., 80.]);
            s.receive(400, assign(2, "NewCaster", WARLOCK, 62));
            s.receive(410, point_cast(2, WARD, false));
            s.step(610, None);
            assert_eq!(s.heard.len(), 5, "old GUID state must not accelerate its replacement");
            s.step(730, None);
            assert_eq!(s.heard[5].1, [62., 80.]);
            s.fcr(900, 2, 120);
            s.receive(1000, unit_cast(2, 0, false));
            s.step(1200, None);
            assert_eq!(s.heard.len(), 8);
        }

        #[test]
        fn remote_ward_excludes_local_queued_foreign_and_unnegotiated_casts() {
            let mut s = Session::new();
            s.receive(1, assign(3, "Other", 1, 60));
            s.receive(1, assign(4, "Caster", WARLOCK, 61)); // corpse
            for event in [
                unit_cast(2, 0, true), point_cast(2, WARD, true), unit_cast(2, 1, false),
                unit_cast(1, 0, false), point_cast(3, WARD, false), point_cast(4, WARD, false),
                point_cast(5, WARD, false), point_cast(2, 379, false), point_cast(2, 65536 + WARD, false),
            ] {
                s.receive(10, event);
            }
            for caps in [0, REQUIRED_CAPABILITIES, u32::MAX] {
                s.caps = caps;
                s.receive(20, unit_cast(2, 0, false));
            }
            s.caps = ALL_CAPABILITIES;
            s.step(500, None);
            assert!(s.heard.is_empty());
            s.receive(600, point_cast(2, WARD, false));
            s.caps = 0;
            s.step(610, None);
            s.caps = ALL_CAPABILITIES;
            s.step(1000, None);
            assert_eq!(s.heard.len(), 1);
        }

        #[test]
        fn remote_ward_retires_stale_actions_before_the_next_tick() {
            use d2_gs::party_roster::RosterPacket;
            for retirement in [
                remove(2), remove(1), WorldEvent::Roster(RosterPacket::Left { player: 2 }),
                assign(2, "Replacement", WARLOCK, 57), assign(1, "Listener", 1, 51),
                WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id: 2, life: 0, message: 0, hit_class: 0 }),
                WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 2, hit_class: 8, x: 55, y: 80, hit_type: 0, life: 0 }),
                point_cast(2, 385, false), WorldEvent::UnloadComplete,
                WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 },
                WorldEvent::Motion(d2_gs::movement::ServerMotion::Terminated),
            ] {
                let mut s = Session::new();
                s.receive(10, unit_cast(2, 0, false));
                s.receive(50, retirement);
                assert!(s.sounds.casts.is_empty());
                s.receive(60, assign(2, "NewCaster", WARLOCK, 62));
                s.step(500, None);
                assert_eq!(s.heard.len(), 1);
            }
            let mut first = Session::new();
            first.receive(1, unit_cast(2, 0, false));
            let mut second = Session::new();
            second.step(400, None);
            assert!(second.heard.is_empty());
            second.receive(500, unit_cast(2, 0, false));
            second.step(820, None);
            assert_eq!(second.heard.len(), 2);
        }
    }
}

/// The start sounds of a sent cast of the local hero of `class`; None when off or the tables are missing.
pub fn sent(class: Option<u8>, skill: u32, delay: Option<StartDelay>) -> Option<AtSend> {
    sent_anim(class, skill, delay, None)
}

/// [`sent`] with `HeroAnimContext` and installed `animdata.d2`.
pub fn sent_anim(
    class: Option<u8>,
    skill: u32,
    delay: Option<StartDelay>,
    anim_ctx: Option<HeroAnimContext>,
) -> Option<AtSend> {
    if !on() {
        return None;
    }
    let delay_on = delay_on();
    Some(CastSounds::installed()?.at_send_anim(
        class,
        skill,
        delay.filter(|_| delay_on),
        anim_ctx.filter(|_| delay_on),
        delay_on.then(AnimData::installed).flatten(),
    ))
}

/// play.rs: plays [`sent_anim`] on the client's sound host at the send of a presented cast (plain and held). The
/// sound rows and policy notes print once per skill.
pub fn play(
    sounds: &mut crate::item_sounds::ItemSounds,
    class: Option<u8>,
    skill: u32,
    delay: Option<StartDelay>,
    anim_ctx: Option<HeroAnimContext>,
) {
    use std::sync::Mutex;
    static SAID: Mutex<std::collections::BTreeSet<u32>> = Mutex::new(std::collections::BTreeSet::new());
    let Some(a) = sent_anim(class, skill, delay, anim_ctx) else { return };
    if SAID.lock().map(|mut s| s.insert(skill)).unwrap_or(false) {
        eprintln!("cast sounds: skill {skill} start sounds {:?} at the send (class {class:?})", a.play);
        for n in &a.notes {
            eprintln!("cast sounds: {n}");
        }
    }
    for p in &a.play {
        sounds.play_hero_after(p, a.delay_ticks); // Local hero sounds get an 80-point priority boost.
    }
}

/// The hero's own weapon sounds that are not HD weapon events, played at the send: Throw (2) and Double
/// Throw (140) play `weapon_throw_1` at the release (their HD throw clips carry no weapon event), and the regular
/// Attack (0) with a bow or crossbow plays the arrow / bolt `TravelSound` at the release (the bow and crossbow hit
/// classes have no weapon event sound, [`d2r_audio::tables::PLAYER_WEAPON_SOUNDS`]). Every melee swing (Attack,
/// Bash, Stun, Leap Attack, Jab, the wereform and martial arts attacks, ..) plays from the weapon event of the clip the
/// hero draws (`audio` `weapon_event`), for the local hero and the other players alike.
pub const WEAPON_RELEASE_SKILLS: &[u16] = &[0, 2, 140];

/// Melee skills whose drawn HD clip has no entry in the installed class timelines, so no weapon event
/// can play from the clip: Jab (10) draws `2ht_jab` / `1ht_jab`, and the Amazon `combined.timelines` has neither (nor
/// any sequence clip). They keep the classic swing of the hero's hit class at the AnimData tick after the send.
/// HOST POLICY (the earlier per-cast swing kept for these only); what D2R plays for them is UNRESOLVED.
pub const CLIPLESS_SWING_SKILLS: &[u16] = &[10];

// # Sequence sound rows
//
// Event 3 marks a sound in a player sequence. Jab (`seqnum` 1) has one per thrust on rows 1, 7, 13
// for 1HT (18 rows) or 1, 8, 15 for 2HT (21 rows). Charge (`seqnum` 4) has one on row 10, handled
// separately by its HD clip events.
//
// Jab is the only installed skills.txt row with `cltdofunc` 16. Players use `dosound a` (`weapon_1ht_1`,
// redirected to `weapon_onehandthrust_hd_4` in a group of six) on each thrust regardless of spear type.
// Monsters use `dosound b` (`weapon_2ht_1`).
//
// Speed is the `<token>SQ<wclass>` record's (else 256); `UseAttackRate` scales it by the attack rate minus 30 (15..=175).
// Row p starts on the first tick k where `k * step >= p * 256`. The local rate is already capped at 175
// before the penalty. Another player's Jab plays the first thrust on receipt because remote 3D cues
// cannot yet be delayed.
// Off: `D2R_SEQ_SOUNDS=0` (the earlier single classic swing returns).

/// skills.txt `cltdofunc` values that play `dosound a` (player) or `dosound b` (monster) on each sound row.
pub const SEQ_SOUND_DOFUNCS: &[u32] = &[16];
// Mirrors `d2r_render::attack`, which the default build does not link.
pub const SEQUENCE_DEFAULT_SPEED: u32 = 256;
pub const SEQUENCE_ATTACK_RATE_PENALTY: i32 = 30;

/// Rate percent of a non-cast player sequence: `UseAttackRate` follows the unclamped attack rate - 30, else stat 69.
pub fn sequence_rate_pct(attack_rate: i32, other_anim_rate: i32, use_attack_rate: bool) -> u32 {
    let rate = if use_attack_rate { attack_rate.saturating_sub(SEQUENCE_ATTACK_RATE_PENALTY) } else { other_anim_rate };
    rate.clamp(15, 175).unsigned_abs()
}
pub const ENV_SEQ_SOUNDS: &str = "D2R_SEQ_SOUNDS";

pub fn seq_sounds_on() -> bool {
    std::env::var(ENV_SEQ_SOUNDS).map_or(true, |v| v.trim() != "0")
}

/// Sound event rows for a player sequence and COF weapon class. An unknown combination yields no rows.
pub fn sequence_sound_rows(seqnum: u8, wclass: &str) -> &'static [u32] {
    match (seqnum, wclass.trim().to_ascii_uppercase().as_str()) {
        (1, "1HT") => &[1, 7, 13],
        (1, "2HT") => &[1, 8, 15],
        (4, "HTH" | "1HT" | "2HT" | "1HS" | "2HS" | "STF") => &[10],
        _ => &[],
    }
}

/// skills.txt `dosound a` (player) or `dosound b` (monster) of a sequence skill whose client do
/// function plays it at the sequence's sound event rows ([`SEQ_SOUND_DOFUNCS`]); None otherwise or when off.
pub fn sequence_sound_row(row: &StartRow, player: bool) -> Option<&str> {
    if !seq_sounds_on() || row.anim.as_deref().map(str::trim) != Some("SQ") || row.seqnum.is_none() {
        return None;
    }
    row.cltdofunc.filter(|f| SEQ_SOUND_DOFUNCS.contains(f))?;
    if player { row.dosound_a.as_deref() } else { row.dosound_b.as_deref() }
}

/// The sound and its ticks after the send for one sequence cast (module note).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceSounds {
    pub sound: String,
    pub ticks: Vec<u32>,
    pub source: String,
}

/// The sound cues of the local hero's sequence cast of `row` (module note); None when the
/// skill has no such rule or the weapon class no table with sound rows.
pub fn sequence_sounds(row: &StartRow, anim: &AnimData, class: u8, ctx: HeroAnimContext) -> Option<SequenceSounds> {
    let sound = sequence_sound_row(row, true)?.to_owned();
    let seqnum = row.seqnum?;
    let wc = ctx.weapon_class_str().to_owned();
    let points = sequence_sound_rows(seqnum, &wc);
    if points.is_empty() {
        return None;
    }
    let cof = format!("{}SQ{wc}", anim.class_token(class)?);
    let speed = anim.record(&cof).map_or(SEQUENCE_DEFAULT_SPEED, |r| r.anim_speed);
    let rate = sequence_rate_pct(ctx.attack_rate, ctx.other_anim_rate, row.use_attack_rate);
    let step = (speed * rate / 100).max(1);
    let ticks = points.iter().map(|p| (p * 256).div_ceil(step)).collect();
    Some(SequenceSounds {
        sound,
        ticks,
        source: format!("sequence {seqnum} {wc} sound rows {points:?}, {cof} speed {speed} at rate {rate}%"),
    })
}

/// The local hero's Double Throw (140) missiles are drawn by the engine (`double_throw`, off with
/// `D2R_DOUBLE_THROW=0`), which plays each thrown weapon's missiles.txt `TravelSound` (`weapon_throw_1` for
/// `throwaxe`) at its hand's release. The HD `<pose>_doublethrow` clips carry only the two release events and no
/// weapon sound event, so the hero's own cast adds no third throw sound while the engine draws the missiles.
pub fn local_throw_travel_drawn(skill: u16) -> bool {
    skill == 140 && std::env::var("D2R_DOUBLE_THROW").map_or(true, |v| v.trim() != "0")
}

/// Amazon bow skills (`skills.txt` `anim = A1`) whose `amazon/animation/combined.timelines` `bow_attack1`
/// clip fires `weapon_bow_draw_1` at draw start (`t=0.0`) while their missile `TravelSound` (`amazon_multi_arrow_1`,
/// `amazon_magicarrow_1`, `amazon_firearrow_1`, `amazon_coldarrow_1`) plays at the `AMA1BOW` release action frame.
pub const BOW_DRAW_SKILLS: &[u16] = &[6, 7, 11, 12, 16, 21, 22, 26, 27, 31];

/// Hitclass.txt `Code` in row order (row 0 `None` has an empty code); the row is the hit class number.
pub const HIT_CLASS_CODES: [&str; 14] = ["", "hth", "1hss", "1hsl", "2hss", "2hsl", "1ht", "2ht", "club", "staf", "bow", "xbow", "claw", "over"];

/// The sounds.txt rows of the `*Index` values in [`d2r_audio::tables::PLAYER_WEAPON_SOUNDS`]
/// (the installed sounds.txt names them so; checked by the installed-data test).
pub const WEAPON_EVENT_ROWS: [(u32, &str); 8] = [
    (251, "weapon_punch_1"),
    (262, "weapon_1hs_small_1"),
    (268, "weapon_1hs_large_1"),
    (274, "weapon_2hs_small_1"),
    (280, "weapon_2hs_large_1"),
    (286, "weapon_1ht_1"),
    (292, "weapon_2ht_1"),
    (298, "weapon_staff_1"),
];

/// The sounds.txt row a player's weapon event plays for weapon hit class `hit_class` (hitclass.txt row),
/// None for the classes without one (none, bow, crossbow, claw, overlay).
pub fn weapon_event_sound(hit_class: u8) -> Option<&'static str> {
    let index = d2r_audio::tables::player_weapon_sound(hit_class)?;
    WEAPON_EVENT_ROWS.iter().find(|(i, _)| *i == index).map(|(_, n)| *n)
}

/// [`weapon_event_sound`] by hitclass.txt code (`1hss`, `staf`,..).
pub fn swing_sound_for_hit_class(hit_class: &str) -> Option<&'static str> {
    let code = hit_class.trim().to_ascii_lowercase();
    let row = HIT_CLASS_CODES.iter().position(|c| !c.is_empty() && *c == code)?;
    weapon_event_sound(u8::try_from(row).ok()?)
}

/// A remote durability update can retire the drawn item without rewriting its flags.
/// Match the visible peer gear here. Local cast timing keeps its existing inputs.
fn hidden_peer_arm(items: &crate::live_items::LiveItems, item: &crate::live_items::LiveItem) -> bool {
    matches!(item.holder, crate::live_items::Holder::Unit { unit_type: 0, unit_id } if Some(unit_id) != items.player_id())
        && crate::live_items::broken_equip_on()
        && items.is_item_broken(item)
}

/// Whether `item` is a usable weapon in a hand of its holder (right or left arm, not being taken off,
/// not deleted, broken or disabled).
fn weapon_in_hand(items: &crate::live_items::LiveItems, item: &crate::live_items::LiveItem) -> Option<u8> {
    use crate::live_items::Place;
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};
    let Place::Equipped(body) = item.place else { return None };
    if body != BodyLoc::RightArm.raw() && body != BodyLoc::LeftArm.raw() {
        return None;
    }
    if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
        || item.flags.is_some_and(|flags| flags.has(ItemFlags::DELETED) || (flags.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP)) != 0)
        || hidden_peer_arm(items, item)
    {
        return None;
    }
    let entry = items.entry(item)?;
    (entry.is_type("weap") || entry.is_type("bow") || entry.is_type("xbow")).then_some(body)
}

/// Whether a skills.txt `anim` mode draws a clip family that carries the HD weapon event (category 2):
/// attack (A1 A2), skill (S1-S4) and sequence (SQ) clips; cast (SC), throw (TH) and kick (KK) clips have none
/// (installed `combined.timelines` for all seven classes).
pub fn anim_has_weapon_event(anim: &str) -> bool {
    matches!(anim.trim().to_ascii_uppercase().as_str(), "A1" | "A2" | "S1" | "S2" | "S3" | "S4" | "SQ")
}

/// The weapon hit class (hitclass.txt row) of a player's weapon events: the weapons.txt `hit class` of
/// the weapon in hand, 1 (hth) with none. `unit_id` None: the local player. None: the weapon tables are not installed.
///
/// Prefer the right weapon for classes that cannot dual wield, then the left. For Barbarians and Assassins,
/// the first weapon equipped is primary ([`crate::live_items::LiveItems::hand_arrival`]). In skills.txt,
/// blank `weapsel` uses the primary weapon, 1 selects the other, 2 normally selects the primary, 3 uses the
/// primary at sequence frame 0 and 4 uses neither.
///
/// The installed dual-wield weapon events occur in `<pose>_attack*` (blank) and Barbarian
/// `<pose>_doubleswing` (3 at 0 s). Assume the latter reads frame 0, so both use the primary weapon.
/// Assassin claws (`ht1`/`ht2`) have no weapon sound either way.
pub fn player_hit_class(items: &crate::live_items::LiveItems, unit_id: Option<u32>) -> Option<u8> {
    use crate::live_items::Holder;
    use d2_items::items::BodyLoc;
    let rows = HitClasses::installed()?;
    let holder = unit_id.map(|id| Holder::Unit { unit_type: 0, unit_id: id });
    // (hand arrival, right arm first, hit class row) of each usable weapon in a hand
    let mut weapons: Vec<(u64, bool, u8)> = Vec::new();
    for item in items.items().filter(|item| match holder {
        Some(h) => item.holder == h,
        None => items.is_local(item),
    }) {
        let Some(body) = weapon_in_hand(items, item) else { continue };
        let Some(entry) = items.entry(item) else { continue };
        let Some(&(row, _)) = rows.weapons.get(&entry.code.as_str().trim().to_ascii_lowercase()) else { continue };
        weapons.push((items.hand_arrival(item.id).unwrap_or(u64::MAX), body != BodyLoc::RightArm.raw(), row));
    }
    Some(dual_wield_pick(&weapons).unwrap_or(1))
}

/// The hit class of [`player_hit_class`] from the usable hand weapons as (hand arrival, not
/// the right arm, hit class): one weapon is it; two are a dual wielder's, whose primary (earliest arrival) it takes.
/// An unknown arrival (`u64::MAX`) falls back to the right arm first (the 1.14d choice of a class that cannot dual
/// wield).
fn dual_wield_pick(weapons: &[(u64, bool, u8)]) -> Option<u8> {
    weapons.iter().min_by_key(|(arrival, left, _)| (*arrival, *left)).map(|w| w.2)
}

/// Publish the weapon hit classes of the local hero and of every other player holding a weapon for the
/// clip weapon events (`audio::set_hero_hit_classes`), when the confirmed items changed. Another player without
/// a confirmed weapon in hand plays the unarmed class (`audio`).
#[cfg(feature = "world")]
pub fn publish_hit_classes(items: &crate::live_items::LiveItems) {
    use crate::live_items::Holder;
    use std::sync::Mutex;
    static LAST: Mutex<Option<(u64, Option<u32>)>> = Mutex::new(None);
    let key = (items.revision(), items.player_id());
    if let Ok(mut last) = LAST.lock() {
        if last.replace(key) == Some(key) {
            return;
        }
    }
    let mut peers = std::collections::HashMap::new();
    for item in items.items() {
        if let Holder::Unit { unit_type: 0, unit_id } = item.holder
            && !items.is_local(item)
            && !peers.contains_key(&unit_id)
            && weapon_in_hand(items, item).is_some()
            && let Some(hit) = player_hit_class(items, Some(unit_id))
        {
            peers.insert(unit_id, hit);
        }
    }
    let local = player_hit_class(items, None);
    d2r_bestiary_view::audio::set_hero_hit_classes(d2r_bestiary_view::audio::HeroHitClasses { local_id: items.player_id(), local, peers });
}

/// Regular Attack (`skill 0`) has a blank `skills.txt` `stsound`; the bow /
/// crossbow release sound comes from `missiles.txt` `arrow` (`TravelSound = weapon_bow_1`) and `bolt`
/// (`TravelSound = weapon_xbow_1`) when firing a bow or crossbow.
pub fn ranged_attack_sound(items: &crate::live_items::LiveItems, skill: u16) -> Option<&'static str> {
    ranged_attack_sound_for_unit(items, None, skill)
}

/// [`ranged_attack_sound`] of the local player (`unit_id` None) or another player.
fn ranged_attack_sound_for_unit(items: &crate::live_items::LiveItems, unit_id: Option<u32>, skill: u16) -> Option<&'static str> {
    use crate::live_items::Holder;
    if skill != 0 {
        return None;
    }
    let holder = unit_id.map(|id| Holder::Unit { unit_type: 0, unit_id: id });
    for item in items.items().filter(|item| match holder {
        Some(h) => item.holder == h,
        None => items.is_local(item),
    }) {
        if weapon_in_hand(items, item).is_none() {
            continue;
        }
        let Some(entry) = items.entry(item) else { continue };
        if entry.is_type("bow") {
            return Some("weapon_bow_1");
        }
        if entry.is_type("xbow") {
            return Some("weapon_xbow_1");
        }
    }
    None
}

/// The hero's weapon sound at the send that is not an HD weapon event
/// ([`WEAPON_RELEASE_SKILLS`]): `weapon_throw_1` for Throw / Double Throw, the bow / crossbow release for the regular
/// Attack with one in hand; None otherwise (melee swings play from the drawn clip's weapon event).
pub fn weapon_attack_sound(items: &crate::live_items::LiveItems, skill: u16) -> Option<&'static str> {
    weapon_attack_sound_for_unit(items, None, skill)
}

pub fn throw_release_sound<'a>(
    row: &StartRow,
    missiles: Option<&'a crate::play::cast_missile_sounds::CastMissileTables>,
) -> Option<&'a str> {
    let is_throw = row.anim.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("TH"));
    if row.passive
        || !is_throw
        || row.stsound.is_some()
        || row.stsoundclass.is_some()
        || row.dosound.is_some()
        || row.tgtsound.is_some()
        || row.prgsound.is_some()
    {
        return None;
    }
    if let Some(missile) = row.primary_missile() {
        // Retail Lightning Bolt / Lightning Fury missiles already play `amazon_lightning_1` via `host_cast_missiles`.
        if missile.eq_ignore_ascii_case("lightningjavelin") || missile.eq_ignore_ascii_case("lightningfury") {
            return None;
        }
        if let Some(travel) = missiles.and_then(|m| m.travel(missile)) {
            return Some(travel);
        }
    }
    Some("weapon_throw_1")
}

pub fn weapon_attack_sound_with<'a>(
    rows: Option<&CastSounds>,
    missiles: Option<&'a crate::play::cast_missile_sounds::CastMissileTables>,
    items: &crate::live_items::LiveItems,
    unit_id: Option<u32>,
    skill: u16,
) -> Option<&'a str> {
    if CLIPLESS_SWING_SKILLS.contains(&skill) {
        return player_hit_class(items, unit_id).and_then(weapon_event_sound);
    }
    if skill == 19 {
        return player_hit_class(items, unit_id)
            .filter(|&hc| hc == 6)
            .and_then(weapon_event_sound);
    }
    if skill == 0 {
        return ranged_attack_sound_for_unit(items, unit_id, skill);
    }
    if let Some(row) = rows.and_then(|r| r.row(u32::from(skill))) {
        if let Some(sound) = throw_release_sound(row, missiles) {
            return Some(sound);
        }
        // Double Throw (140) uses `anim = SQ`, and minimal fixtures omit `anim` on Throw (2).
        if matches!(skill, 2 | 140)
            && !row.passive
            && row.stsound.is_none()
            && row.stsoundclass.is_none()
            && row.dosound.is_none()
            && row.tgtsound.is_none()
            && row.prgsound.is_none()
        {
            return Some("weapon_throw_1");
        }
        return None;
    }
    if matches!(skill, 2 | 140) {
        return Some("weapon_throw_1");
    }
    None
}

/// [`weapon_attack_sound`] for either the local player (`unit_id == None`) or another connected player
/// (`unit_id == Some(id)`, `Holder::Unit { unit_type: 0, unit_id: id }`).
pub fn weapon_attack_sound_for_unit(items: &crate::live_items::LiveItems, unit_id: Option<u32>, skill: u16) -> Option<&'static str> {
    weapon_attack_sound_with(
        CastSounds::installed(),
        crate::play::cast_missile_sounds::CastMissileTables::installed(),
        items,
        unit_id,
        skill,
    )
}

/// Compute the exact classic 25 Hz trigger tick for a weapon attack / bow /
/// crossbow / throw / melee skill from `data/global/animdata.d2` (`<class_token><anim_mode><wclass>`) scaled by the
/// hero's actual attack rate (`HeroAnimContext::attack_rate_pct`), falling back to `StartDelay` when offline.
pub fn anim_attack_trigger_ticks(
    anim: Option<&AnimData>,
    class: Option<u8>,
    mode: &str,
    ctx: Option<HeroAnimContext>,
    delay: Option<StartDelay>,
    is_projectile_release: bool,
    is_xbow: bool,
) -> u32 {
    if let (Some(ad), Some(cls)) = (anim, class) {
        let wc = ctx.as_ref().map_or(if is_xbow { "XBW" } else if is_projectile_release { "BOW" } else { "HTH" }, HeroAnimContext::weapon_class_str);
        let rate = ctx.map_or(100, |c| c.attack_rate_pct());
        if let Some(ticks) = ad.player_action_ticks(cls, mode, wc, rate) {
            return if is_projectile_release { ticks } else { ticks.saturating_sub(3) };
        }
    }
    if is_projectile_release {
        return ranged_release_ticks(delay, is_xbow);
    }
    delay.and_then(StartDelay::frames).map_or(0, |f| f.max(0).unsigned_abs())
}

/// Classic release action frame delay (25 Hz ticks) fallback when `animdata.d2` is
/// unavailable (bow action frame ~6, crossbow ~7), scaled by `StartDelay::anim_speed` (`256` base).
pub fn ranged_release_ticks(delay: Option<StartDelay>, is_xbow: bool) -> u32 {
    let base_frames: u32 = if is_xbow { 7 } else { 6 };
    let speed = delay.map_or(ANIM_DATA_SPEED, |d| d.anim_speed.max(1));
    ((base_frames * 256 + 128) / speed).clamp(2, 12)
}

/// play.rs: play the local hero's throw, bow (`weapon_bow_draw_1` on draw + `weapon_bow_1` at the `animdata.d2` release
/// frame) or crossbow (`weapon_xbow_1` at the `animdata.d2` release frame) sound at the send. events: melee swings
/// are not played here; they play from the drawn clip's weapon event (see [`WEAPON_RELEASE_SKILLS`]).
pub fn play_ranged_attack(
    sounds: &mut crate::item_sounds::ItemSounds,
    items: &crate::live_items::LiveItems,
    class: Option<u8>,
    skill: u16,
    delay: Option<StartDelay>,
    anim_ctx: Option<HeroAnimContext>,
) {
    if !on() {
        return;
    }
    // Amazon bow skills (Multiple Shot 12, Guided Arrow 22, Strafe 26, Immolation Arrow 27, Freezing Arrow 31,
    // etc.) play `weapon_bow_draw_1` on draw start when holding a bow (their missile TravelSound fires on the
    // `AMA1BOW` release tick via `host_cast_missiles`, never doubling `weapon_bow_1`).
    if BOW_DRAW_SKILLS.contains(&skill) && ranged_attack_sound(items, 0) == Some("weapon_bow_1") {
        sounds.play_hero_after("weapon_bow_draw_1", 0);
        return;
    }
    if local_throw_travel_drawn(skill) {
        return;
    }
    // Use the sequence sound rows for skills such as Jab.
    if let (Some(cls), Some(ctx), Some(ad)) = (class, anim_ctx, AnimData::installed())
        && let Some(r) = CastSounds::installed().and_then(|r| r.row(u32::from(skill)))
        && let Some(seq) = sequence_sounds(r, ad, cls, ctx)
    {
        use std::sync::Mutex;
        static SAID: Mutex<std::collections::BTreeSet<u16>> = Mutex::new(std::collections::BTreeSet::new());
        if SAID.lock().map(|mut s| s.insert(skill)).unwrap_or(false) {
            eprintln!("cast sounds: skill {skill} plays {} at ticks {:?} ({})", seq.sound, seq.ticks, seq.source);
        }
        for &t in &seq.ticks {
            sounds.play_hero_after(&seq.sound, t);
        }
        return;
    }
    let Some(row) = weapon_attack_sound(items, skill) else { return };
    let mode = CastSounds::installed()
        .and_then(|r| r.row(u32::from(skill)))
        .and_then(|r| r.anim.as_deref())
        .unwrap_or(if matches!(skill, 2 | 140) { "TH" } else { "A1" });
    let ad = AnimData::installed();
    if row == "weapon_bow_1" {
        // Play `weapon_bow_draw_1` immediately and `weapon_bow_1` at the missile release tick in
        // `animdata.d2` (e.g. `AMA1BOW` frame 6 scaled by weapon speed and IAS).
        sounds.play_hero_after("weapon_bow_draw_1", 0);
        let release = if delay_on() {
            anim_attack_trigger_ticks(ad, class, mode, anim_ctx, delay, true, false)
        } else {
            0
        };
        sounds.play_hero_after(row, release);
        return;
    }
    // weapon_xbow_1 / weapon_throw_1: the release; clipless melee swings (Jab / 1HT Impale): classic melee tick.
    let is_xbow = row == "weapon_xbow_1";
    let release_tick = !CLIPLESS_SWING_SKILLS.contains(&skill) && skill != 19;
    let release = if delay_on() {
        anim_attack_trigger_ticks(ad, class, mode, anim_ctx, delay, release_tick, is_xbow)
    } else {
        0
    };
    sounds.play_hero_after(row, release);
}

/// Resolve all authentic `sounds.txt` cues for another connected player (`OtherPlayer`, `S2C 0x4C`/`0x4D`)
/// casting `skill` — `stsound` + class-matched `stsoundclass`, `dosound`/`tgtsound` (when `stsound` is blank or in
/// `DO_FRAME_SKILLS`), the throw / bow / crossbow release sound ([`WEAPON_RELEASE_SKILLS`]; their melee swings
/// play from their drawn clips' weapon events), and warcry shockwave travel (`barbarian_circle_1`).
pub fn other_cast_sounds_from_rows(
    rows: &CastSounds,
    items: &crate::live_items::LiveItems,
    class: Option<u8>,
    unit_id: u32,
    skill: u32,
) -> Vec<String> {
    // A deferred start must not trigger the empty-start fallback below.
    if rows.warlock_passive(skill) || rows.warlock_success_start(skill).is_some() {
        return Vec::new();
    }
    let mut out = rows.at_send(class, skill, None).play;
    if let Some(r) = rows.row(skill)
        && (out.is_empty() || DO_FRAME_SKILLS.contains(&skill))
    {
        for s in r.dosound.iter().chain(&r.tgtsound) {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
    }
    // a sequence sound rule (Jab) replaces the clipless swing; the first row plays at the send.
    if let Some(seq) = rows.row(skill).and_then(|r| sequence_sound_row(r, true)) {
        if !out.iter().any(|s| s == seq) {
            out.push(seq.to_owned());
        }
    } else if let Ok(skill_u16) = u16::try_from(skill)
        && let Some(swing) = weapon_attack_sound_with(
            Some(rows),
            crate::play::cast_missile_sounds::CastMissileTables::installed(),
            items,
            Some(unit_id),
            skill_u16,
        )
        && !out.iter().any(|s| s == swing)
    {
        out.push(swing.to_owned());
    }
    if matches!(skill, 130 | 138 | 146 | 149 | 154 | 155)
        && !out.iter().any(|s| s == "barbarian_circle_1")
    {
        out.push("barbarian_circle_1".to_owned());
    }
    // `at_send` already remaps silent `paladin_charge` (Vol 0/0) -> `paladin_charge_hd_dupe` (Vol 40/80).
    if skill == 107 && !out.iter().any(|s| s == "paladin_charge_hd_dupe") {
        out.push("paladin_charge_hd_dupe".to_owned());
    }
    out
}

/// Play 3D positional spell cast, warcry shockwave, and weapon swing/bow/throw audio for another connected
/// player (`OtherPlayer`) when their `S2C 0x4C`/`0x4D` cast arrives. Skip rows rejected by `keep` (a row
/// another owner starts, such as the remote Whirlwind `stsound` of `play::remote_whirlwind`).
#[allow(clippy::too_many_arguments)]
pub fn play_other_cast_filtered(
    sounds: &mut crate::item_sounds::ItemSounds,
    items: &crate::live_items::LiveItems,
    class: Option<u8>,
    unit_id: u32,
    skill: u32,
    emitter: Option<[f32; 2]>,
    listener: Option<[f32; 2]>,
    keep: impl Fn(&str) -> bool,
) {
    if !on() {
        return;
    }
    let Some(rows) = CastSounds::installed() else { return };
    for row in other_cast_sounds_from_rows(rows, items, class, unit_id, skill) {
        if !keep(&row) {
            continue;
        }
        match (emitter, listener) {
            (Some(e), Some(l)) => sounds.play_at(&row, e, l),
            _ => sounds.play_resolved(&row),
        }
    }
}

// # Do-frame sounds
//
// Play skills.txt `dosound` on the caster and `tgtsound` on the confirmed target at the action frame.
// - Find Potion (`cltdofunc` 38) needs a target and uses `tgtsound` barbarian_findheart_1. Find Item (40)
//   and Grim Ward (41) normally require a soft monster and use `dosound` barbarian_findheart_1 and
//   `tgtsound` barbarian_grimward_1 respectively.
// - Action frame: animdata.d2 `<class token>SC<weapon class>`; every Barbarian SC row has its one action event at
//   frame 9 at speed 256 (installed host 3.3.93847), game tick 9 (0.36 s). The tick is read from the table when all
//   weapon-class rows of the class agree; otherwise no do sound plays (printed once).
// For these three skills the client checks for a dead monster (mode 12) but omits the soft-monster check.
// The timing ignores cast rate. Sounds are centred (2D). Blood particles for Find Item and Find Potion
// remain unresolved. Set `D2R_DO_SOUNDS=0` to disable these sounds.

/// Corpse-target skills whose client do-frame sounds wait for a dead monster target (mode 12):
/// Necromancer corpse skills (Corpse Explosion 74, Poison Explosion 83, Revive 95) and
/// Barbarian corpse skills (Find Potion 131, Find Item 142, Grim Ward 150).
pub const CORPSE_DO_SKILLS: [u32; 6] = [74, 83, 95, 131, 142, 150];
/// Sorceress cast skills with installed `skills.txt` `dosound` (Frozen Armor 40, Telekinesis 43,
/// Shiver Armor 50, Meteor 56, Energy Shield 58, Chilling Armor 60).
pub const SORC_DO_SKILLS: [u32; 6] = [40, 43, 50, 56, 58, 60];
/// All skills whose client do-frame `dosound`/`tgtsound` plays at the class SC action tick.
pub const DO_FRAME_SKILLS: [u32; 12] = [40, 43, 50, 56, 58, 60, 74, 83, 95, 131, 142, 150];
pub const ENV_DO: &str = "D2R_DO_SOUNDS";
pub const PLRTYPE_TXT: &str = "data/global/excel/plrtype.txt";
pub const ANIMDATA_D2: &str = "data/global/animdata.d2";
/// The weapon-class tokens of the player composit (`COMPOSIT` weapon classes).
pub const WEAPON_CLASSES: [&str; 12] = ["HTH", "1HS", "1HT", "1JS", "1JT", "1SS", "1ST", "2HS", "2HT", "BOW", "STF", "XBW"];

pub fn do_on() -> bool {
    std::env::var(ENV_DO).map_or(true, |v| v.trim() != "0")
}

/// The do-frame sounds of one cast and the classic tick they wait for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoFrame {
    pub play: Vec<String>,
    pub tick: u32,
}

/// The one action tick shared by every weapon-class row of `cof_prefix` (e.g. `BASC`); Err when the rows disagree,
/// have no single action event or are missing. `record` returns (speed, action frames) of a row.
pub fn shared_action_tick(cof_prefix: &str, record: impl Fn(&str) -> Option<(u32, Vec<u32>)>) -> Result<u32, String> {
    let mut tick = None;
    for wc in WEAPON_CLASSES {
        let cof = format!("{cof_prefix}{wc}");
        let Some((speed, frames)) = record(&cof) else { continue };
        let [frame] = frames[..] else { return Err(format!("{cof}: {} action events", frames.len())) };
        if speed == 0 {
            return Err(format!("{cof}: speed 0"));
        }
        let t = (frame * 256).div_ceil(speed);
        if tick.is_some_and(|k| k != t) {
            return Err(format!("{cof}: action tick {t} differs from {}", tick.unwrap_or_default()));
        }
        tick = Some(t);
    }
    tick.ok_or_else(|| format!("animdata.d2 has no {cof_prefix} row"))
}

impl CastSounds {
    /// The do-frame sounds (`dosound` / `tgtsound`) of ANY non-`stsounddelay`
    /// skill in `skills.txt` at its `animdata.d2` action tick `tick` (no hardcoded 12-skill cap!).
    pub fn do_frame(&self, skill: u32, tick: u32) -> DoFrame {
        let mut out = DoFrame { play: Vec::new(), tick };
        if let Some(r) = self.rows.get(&skill).filter(|r| !r.delay) {
            if let Some(s) = &r.dosound
                && r.stsound.as_deref() != Some(s.as_str())
            {
                out.play.push(s.clone());
            }
            if let Some(s) = &r.tgtsound
                && !out.play.contains(s)
            {
                out.play.push(s.clone());
            }
        }
        out
    }

    /// True if `skill` has any do-frame sound (`dosound` / `tgtsound`) in `skills.txt`.
    pub fn has_do_sound(&self, skill: u32) -> bool {
        self.rows.get(&skill).is_some_and(|r| !r.delay && (r.dosound.is_some() || r.tgtsound.is_some()))
    }
}

/// True when `skill` scales with Faster Cast Rate (`cast_rate_pct`) rather than IAS (`attack_rate_pct`).
/// Includes `SQ`-mode caster skills (`Inferno 41`, `Lightning 49`, `Chain Lightning 53`, `Arctic Blast 230`) so
/// Lightning / Chain Lightning obey FCR breakpoints instead of IAS.
pub fn is_cast_skill(skill: u32, mode: &str) -> bool {
    matches!(mode, "SC" | "S1" | "S2" | "S3" | "S4") || matches!(skill, 41 | 49 | 53 | 230)
}

/// Hero cast or attack cycle duration in milliseconds for `skill` from `data/global/animdata.d2`
/// scaled by live FCR (`is_cast_skill`) or IAS (attack modes), used to gate cast-start/do sounds so rapid
/// clicks or held keys never double-fire while never dropping high-speed breakpoint hits (`200 FCR`, `4f Zeal/Fury`,
/// `3f Dragon Talon/Strafe`, `5f Frenzy/Jab/Fend`).
pub fn skill_cycle_ms(class: Option<u8>, skill: u32, anim_ctx: Option<HeroAnimContext>) -> u64 {
    let ctx = anim_ctx.unwrap_or_default();
    let mode = CastSounds::installed()
        .and_then(|rows| rows.row(skill))
        .and_then(|r| r.anim.as_deref())
        .unwrap_or("SC");
    let is_cast = is_cast_skill(skill, mode);
    let rate = if is_cast { ctx.cast_rate_pct } else { ctx.attack_rate_pct() };
    let ticks = class
        .and_then(|c| AnimData::installed()?.player_record(c, mode, ctx.weapon_class_str()))
        .map(|rec| {
            let raw = rec.cycle_ticks(rate);
            // Non-sequence SC ends one classic update earlier, matching `attack::spell_timing`.
            if mode == "SC" {
                raw.saturating_sub(1).max(4)
            } else if matches!(skill, 10 | 26 | 30 | 106 | 147 | 248 | 255) {
                // Multi-hit / rollback follow-up attack sequences (`Jab`, `Strafe`, `Fend`, `Zeal`, `Frenzy`, `Fury`,
                // `Dragon Talon`) repeat faster than a full standalone recovery clip (3-5 frames at high IAS).
                (raw / 2).max(3)
            } else {
                raw
            }
        })
        .unwrap_or(7);
    (u64::from(ticks) * 40).clamp(80, 1200)
}

/// play.rs: play any skill's `skills.txt` `dosound` / `tgtsound` at its exact `data/global/animdata.d2` action tick
/// (`<class_token><skill.anim><weapon_class>` scaled by actual FCR for casts or IAS for attacks!).
pub fn play_do(
    sounds: &mut crate::item_sounds::ItemSounds,
    class: Option<u8>,
    skill: u32,
    anim_ctx: Option<HeroAnimContext>,
) {
    if !on() || !do_on() {
        return;
    }
    let Some(rows) = CastSounds::installed() else { return };
    let Some(row) = rows.row(skill) else { return };
    if row.delay || (row.dosound.is_none() && row.tgtsound.is_none()) {
        return;
    }
    let mode = row.anim.as_deref().unwrap_or("SC");
    let ctx = anim_ctx.unwrap_or_default();
    let is_cast = is_cast_skill(skill, mode);
    let rate = if is_cast { ctx.cast_rate_pct } else { ctx.attack_rate_pct() };
    let tick = class
        .and_then(|c| AnimData::installed()?.player_action_ticks(c, mode, ctx.weapon_class_str(), rate))
        .unwrap_or(8);
    let d = rows.do_frame(skill, tick);
    for p in &d.play {
        let local_ward = skill == 387 && class == Some(7)
            && row.dosound.as_deref() == Some(p.as_str())
            && warlock_caps(crate::ruleset::negotiated_caps());
        sounds.play_scoped_after(p, d.tick, local_ward);
    }
}

/// Compute the local hero's `HeroAnimContext` (COF weapon class + IAS/FCR rate percentages) from live
/// equipped weapons, base attackrate (stat 68), IAS (stat 93), and FCR (stat 105).
pub fn hero_anim_context(
    items: &crate::live_items::LiveItems,
    attackrate: Option<i32>,
    faster_attack: i32,
    faster_cast: i32,
) -> HeroAnimContext {
    hero_anim_context_for_class(items, None, attackrate, faster_attack, faster_cast)
}

/// Class- and shield-aware [`hero_anim_context`] so Barbarian `1or2handed` swords resolve `1HS` with a
/// shield and `1SS` when dual-wielding, and Assassin dual claws resolve `HT2`.
pub fn hero_anim_context_for_class(
    items: &crate::live_items::LiveItems,
    class: Option<u8>,
    attackrate: Option<i32>,
    faster_attack: i32,
    faster_cast: i32,
) -> HeroAnimContext {
    let Some(table) = HitClasses::installed() else { return HeroAnimContext::default() };
    let (arms, has_shield) = worn_arms(items, |item| items.is_local(item));
    table.anim_context_for_class(class, [arms[0].as_deref(), arms[1].as_deref()], has_shield, attackrate, faster_attack, faster_cast)
}

/// The arm weapons (`[right, left]` weapons.txt codes) and whether an arm holds an armor row (a
/// shield) of the items `held` selects (equipped, not unequipped, deleted, broken or unusable).
pub fn worn_arms(items: &crate::live_items::LiveItems, held: impl Fn(&crate::live_items::LiveItem) -> bool) -> ([Option<String>; 2], bool) {
    use crate::live_items::Place;
    use d2r_assets::item_catalog::ItemTable;
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};
    let mut arms: [Option<String>; 2] = [None, None];
    let mut has_shield = false;
    for item in items.items().filter(|item| held(item)) {
        let Place::Equipped(body) = item.place else { continue };
        let arm = match body {
            b if b == BodyLoc::RightArm.raw() => 0,
            b if b == BodyLoc::LeftArm.raw() => 1,
            _ => continue,
        };
        if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
            || item.flags.is_some_and(|f| f.has(ItemFlags::DELETED) || f.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP) != 0)
            || hidden_peer_arm(items, item)
        {
            continue;
        }
        if let Some(entry) = items.entry(item) {
            if entry.table == ItemTable::Weapons {
                arms[arm] = item.code.as_ref().map(|c| c.as_str().to_owned());
            } else if entry.table == ItemTable::Armor {
                has_shield = true;
            }
        }
    }
    (arms, has_shield)
}

/// The COF weapon class and weapon speed ([`HitClasses::weapon_rate_for_class`]) of the arm
/// weapons another player unit (type 0, `unit_id`) wears; None without the installed tables.
pub fn unit_weapon_rate(items: &crate::live_items::LiveItems, unit_id: u32, class: u8) -> Option<([u8; 3], i32)> {
    let table = HitClasses::installed()?;
    let holder = crate::live_items::Holder::Unit { unit_type: 0, unit_id };
    let (arms, has_shield) = worn_arms(items, |item| item.holder == holder);
    Some(table.weapon_rate_for_class(Some(class), [arms[0].as_deref(), arms[1].as_deref()], has_shield))
}

/// The start delay inputs of the local hero from its current arm weapons, its confirmed attackrate (stat 68,
/// including skill-state buffs/debuffs) and its total faster attack rate; None (printed once) when an arm weapon has
/// no weapons.txt row or the tables are missing.
pub fn hero_delay(items: &crate::live_items::LiveItems, attackrate: Option<i32>, faster_attack: i32) -> Option<StartDelay> {
    use crate::live_items::Place;
    use d2r_assets::item_catalog::ItemTable;
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};
    if !delay_on() {
        return None;
    }
    let table = HitClasses::installed()?;
    let mut arms: [Option<String>; 2] = [None, None];
    for item in items.items().filter(|item| items.is_local(item)) {
        let Place::Equipped(body) = item.place else { continue };
        let arm = match body {
            b if b == BodyLoc::RightArm.raw() => 0,
            b if b == BodyLoc::LeftArm.raw() => 1,
            _ => continue,
        };
        if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
            || item.flags.is_some_and(|f| f.has(ItemFlags::DELETED) || f.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP) != 0)
        {
            continue;
        }
        if items.entry(item).is_some_and(|e| e.table == ItemTable::Weapons) {
            arms[arm] = item.code.as_ref().map(|c| c.as_str().to_owned());
        }
    }
    let attackrate = attackrate.and_then(|v| i32::try_from(v).ok());
    match table.hero([arms[0].as_deref(), arms[1].as_deref()], attackrate, faster_attack) {
        Ok(d) => Some(d),
        Err(e) => {
            use std::sync::Mutex;
            static SAID: Mutex<Option<String>> = Mutex::new(None);
            if SAID.lock().map(|mut s| s.replace(e.clone()).as_ref() != Some(&e)).unwrap_or(false) {
                eprintln!("cast sounds: start sound delay not applied: {e}");
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASSES: &str = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\nPaladin\tpal\nBarbarian\tbar\nExpansion\t\nDruid\tdru\nAssassin\tass\n";
    const SKILLS: &str = "skill\t*Id\tcharclass\tstsound\tstsoundclass\tstsounddelay\tstsuccessonly\n\
Bash\t126\tbar\t\tbarbarian_grunt_small_1\t1\t\n\
Leap\t132\tbar\t\tbarbarian_leap_1\t\t1\n\
Battle Orders\t149\tbar\t\tbarbarian_battleorders_1\t\t\n\
Whirlwind\t151\tbar\tbarbarian_whirlwind\t\t\t1\n\
Frenzy\t147\tbar\t\t\t\t\n\
Fire Bolt\t36\tsor\tsorceress_firebolt\t\t\t\n";

    fn fixture() -> CastSounds {
        CastSounds::parse(SKILLS.as_bytes(), CLASSES.as_bytes()).unwrap()
    }

    #[test]
    fn warlock_voices_installed_cast_routes_and_timing() {
        use d2r_assets::item_catalog::CatalogFiles;
        use d2r_audio::tables::Bank;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let mut rows = CastSounds::parse(&read(SKILLS_TXT), &read(PLAYERCLASS_TXT)).unwrap();
        let anim = AnimData::parse(&read(ANIMDATA_D2), Some(&read(PLRTYPE_TXT))).unwrap();
        let bank = Bank::load(&|rel| CatalogFiles::read(files, rel)).unwrap();
        let items = crate::live_items::LiveItems::new(None);
        let mut successes = WarlockStartSounds::default();
        let caps = d2_gs::d2r::ALL_CAPABILITIES;
        let mut decoded = std::collections::BTreeSet::new();
        let mut check_clip = |name: &str| {
            let group = bank.resolve(name).unwrap();
            for member in &bank.rows[group.base..group.base + group.count] {
                assert!(member.volume_max > 0 && !member.looped, "{}", member.sound);
                assert!(bank.channel_gain(&member.channel).unwrap().0 > 0.0);
                let path = member.paths().into_iter().find(|p| files.contains(p)).unwrap();
                if decoded.insert(path.clone()) {
                    let clip = d2r_audio::mix::Clip::decode(&path, read(&path)).unwrap();
                    assert!(clip.frames.iter().flatten().any(|&v| v != 0.0), "{path}");
                }
            }
        };
        rows.d2r = false;
        assert_eq!(rows.at_send(Some(7), 378, None).play, [rows.row(378).unwrap().stsound.clone().unwrap()]);
        rows.d2r = true;
        let mut counts = [0; 3];
        for id in 373..=402 {
            let row = rows.row(id).unwrap();
            assert_eq!(row.charclass, Some(7), "{id}");
            assert_eq!(row.passive, matches!(id, 374 | 378 | 383 | 397), "{id}");
            let local = rows.at_send(Some(7), id, None);
            let remote = other_cast_sounds_from_rows(&rows, &items, Some(7), 42, id);
            let success = successes.take_start(&rows, caps, id, id as u16);
            assert!(!row.delay && local.delay_ticks == 0, "{id}");
            if row.passive {
                assert!(local.play.is_empty() && remote.is_empty() && success.is_none(), "{id}");
                counts[0] += 1;
                continue;
            }
            let cue = row.stsound.as_deref().unwrap();
            check_clip(cue);
            let delay = bank.rows[bank.resolve(cue).unwrap().base].delay;
            assert_eq!(delay, if id == 385 { 2 } else { 0 }, "{id}");
            if matches!(id, 379 | 381 | 382) {
                assert!(local.play.is_empty() && remote.is_empty(), "{id}");
                assert_eq!(success, Some(cue), "{id}");
                counts[1] += 1;
            } else {
                assert_eq!(local.play, [cue], "{id}");
                assert_eq!(remote, [cue], "{id}");
                assert!(success.is_none(), "{id}");
                counts[2] += 1;
            }
            assert_eq!(rows.has_do_sound(id), id == 387, "{id}");
        }
        assert_eq!(counts, [4, 3, 23]);
        let action = rows.row(387).unwrap().dosound.as_deref().unwrap();
        check_clip(action);
        assert_ne!(Some(action), rows.row(387).unwrap().stsound.as_deref());
        for weapon in WEAPON_CLASSES {
            let tick = anim.player_action_ticks(7, "SC", weapon, 100).unwrap();
            assert_eq!(tick, 8, "{weapon}");
            assert_eq!(rows.do_frame(387, tick).play, [action]);
            assert!(anim.player_action_ticks(7, "SC", weapon, 150).unwrap() < tick);
        }
    }

    #[test]
    fn warlock_voices_installed_state_and_missile_impacts() {
        use crate::play::cast_missile_sounds::CastMissileTables;
        use crate::wire::state_cues::{Known, StateCues, StateRows};
        use d2_gs::unit_states::StateMessage;
        use d2r_assets::item_catalog::CatalogFiles;
        use d2r_audio::tables::{self, Bank, Tsv};
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let bank = Bank::load(&|rel| CatalogFiles::read(files, rel)).unwrap();
        let states = StateRows::parse(&read(tables::STATES_TXT)).unwrap();
        for state in [192, 193, 194, 199, 201, 212, 217] {
            let name = states.row(state).unwrap().on.as_deref().unwrap();
            let row = &bank.rows[bank.resolve(name).unwrap().base];
            assert_eq!(row.delay, if state == 199 { 2 } else { 0 });
            let mut cues = StateCues::default();
            let on = StateMessage::On { unit_type: 1, unit_id: 42, state };
            let off = StateMessage::Off { unit_type: 1, unit_id: 42, state };
            for event in [&on, &on, &off, &on] {
                cues.apply(event, Known::Alive, Some(&states), true);
            }
            assert_eq!(cues.sounds, [name, name], "{state}");
        }
        let bytes = read(tables::MISSILES_TXT);
        let missiles = Tsv::parse(&bytes);
        let fallback = CastMissileTables::parse(&bytes).unwrap();
        let skills = Tsv::parse(&read(SKILLS_TXT));
        let mut chain = std::collections::BTreeSet::new();
        for r in skills.rows.iter().filter(|r| skills.get(r, "charclass") == "war") {
            for col in ["cltmissile", "cltmissilea", "cltmissileb", "cltmissilec",
                        "srvmissile", "srvmissilea", "srvmissileb", "srvmissilec"] {
                let root = skills.get(r, col);
                if !root.is_empty() {
                    chain.extend(tables::missile_chain(&missiles, root).0);
                }
            }
        }
        let mut hits = 0;
        for missile in chain {
            let row = tables::missile_sounds(&missiles, &missile).unwrap();
            assert_eq!(fallback.travel(&missile), row.travel.as_deref(), "{missile}");
            assert_eq!(fallback.hit(&missile), row.hit.as_deref(), "{missile}");
            hits += usize::from(row.hit.is_some());
            for cue in row.travel.iter().chain(&row.hit).chain(&row.on_died) {
                let group = bank.resolve(cue).unwrap();
                for member in &bank.rows[group.base..group.base + group.count] {
                    assert_eq!(member.volume_max == 0, missile == "ringoffireexplode", "{cue}");
                    assert!(member.paths().iter().any(|p| files.contains(p)), "{cue}");
                }
            }
        }
        assert_eq!(hits, 6);
    }

    #[test]
    fn warlock_success_starts_require_native_mode_and_a_fresh_session_serial() {
        use d2_gs::d2r::{CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let caps = REQUIRED_CAPABILITIES | CAP_WARLOCK;
        let classes = format!("{CLASSES}Warlock\twar\n");
        let skills = format!("{SKILLS}Engorge\t379\twar\tfirst\t\t\t1\n\
Consume\t381\twar\tsecond\t\t\t1\n\
Bind Demon\t382\twar\tthird\t\t\t1\n\
Blood Boil\t380\twar\tordinary\t\t\t\n");
        let mut rows = CastSounds::parse(skills.as_bytes(), classes.as_bytes()).unwrap();
        let mut sounds = WarlockStartSounds::default();
        rows.d2r = false;
        assert_eq!(rows.at_send(Some(7), 379, None).play, ["first"]);
        assert_eq!(sounds.take_start(&rows, caps, 1, 379), None);
        rows.d2r = true;
        assert_eq!(rows.at_send(Some(4), 132, None).play, ["barbarian_leap_1"]);
        assert_eq!(rows.at_send(Some(7), 380, None).play, ["ordinary"]);
        assert_eq!(sounds.take_start(&rows, caps, 1, 132), None);
        assert_eq!(sounds.take_start(&rows, caps, 1, 380), None);
        assert_eq!(sounds.take_start(&rows, 0, 1, 379), None);
        assert_eq!(sounds.take_start(&rows, REQUIRED_CAPABILITIES, 1, 379), None);
        assert_eq!(sounds.take_start(&rows, caps, 0, 379), None);
        assert_eq!(sounds.take_start(&rows, caps, 1, 379), Some("first"));
        assert_eq!(sounds.take_start(&rows, caps, 1, 379), None);
        assert_eq!(sounds.take_start(&rows, caps, 1, 381), None);
        assert_eq!(sounds.take_start(&rows, caps, 4, 381), Some("second"));
        assert_eq!(sounds.take_start(&rows, caps, 3, 379), None);
        assert_eq!(sounds.take_start(&rows, caps, 5, 381), Some("second"));
        assert_eq!(sounds.take_start(&rows, caps, u32::MAX, 382), Some("third"));
        assert_eq!(sounds.take_start(&rows, caps, 1, 382), None);
        let mut next = WarlockStartSounds::default();
        assert_eq!(next.take_start(&rows, caps, 1, 382), Some("third"));
        rows.rows.get_mut(&382).unwrap().success_only = false;
        assert_eq!(rows.at_send(Some(7), 382, None).play, ["third"]);
        assert_eq!(next.take_start(&rows, caps, 2, 382), None);
    }

    #[test]
    fn warlock_success_starts_use_installed_rows_only_after_confirmation() {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let mut rows = CastSounds::parse(&read(SKILLS_TXT), &read(PLAYERCLASS_TXT)).unwrap();
        rows.d2r = true;
        let bank = d2r_audio::tables::Tsv::parse(&read(d2r_audio::tables::SOUNDS_TXT));
        let items = crate::live_items::LiveItems::new(None);
        let mut sounds = WarlockStartSounds::default();
        let caps = d2_gs::d2r::ALL_CAPABILITIES;
        for (serial, skill) in [(1, 379u16), (2, 381), (3, 382)] {
            let id = u32::from(skill);
            let row = rows.row(id).unwrap();
            let cue = row.stsound.as_deref().unwrap();
            assert!(bank.rows.iter().any(|r| bank.get(r, "Sound").trim() == cue), "{skill}: {cue}");
            for class in [Some(7), None] {
                assert!(rows.at_send(class, id, None).play.is_empty(), "{skill}");
                assert!(other_cast_sounds_from_rows(&rows, &items, class, 42, id).is_empty(), "{skill}");
            }
            assert!(rows.do_frame(id, 8).play.is_empty(), "{skill}");
            assert!(sequence_sound_row(row, true).is_none(), "{skill}");
            assert_eq!(sounds.take_start(&rows, caps, serial, skill), Some(cue));
            assert_eq!(sounds.take_start(&rows, caps, serial, skill), None);
        }
        let ward = rows.row(387).unwrap();
        assert_eq!(rows.at_send(Some(7), 387, None).play, [ward.stsound.clone().unwrap()]);
        assert_eq!(rows.do_frame(387, 8).play, [ward.dosound.clone().unwrap()]);
    }

    #[test]
    fn corpse_skills_play_their_do_frame_sounds() {
        let skills = "skill	*Id	charclass	stsound	stsoundclass	stsounddelay	stsuccessonly	dosound	tgtsound
Find Potion	131	bar		barbarian_findobject_1				barbarian_findheart_1
Find Item	142	bar		barbarian_findobject_1			barbarian_findheart_1	
Grim Ward	150	bar						barbarian_grimward_1
Bash	126	bar		barbarian_grunt_small_1	1		something	
";
        let rows = CastSounds::parse(skills.as_bytes(), CLASSES.as_bytes()).unwrap();
        assert_eq!(rows.do_frame(131, 9).play, ["barbarian_findheart_1"]);
        assert_eq!(rows.do_frame(142, 9).play, ["barbarian_findheart_1"]);
        assert_eq!(rows.do_frame(150, 9), DoFrame { play: vec!["barbarian_grimward_1".into()], tick: 9 });
        // only the checked do functions
        assert!(rows.do_frame(126, 9).play.is_empty());
        // the shared SC action tick: every weapon class at frame 9 / speed 256, else refused
        assert_eq!(shared_action_tick("BASC", |_| Some((256, vec![9]))), Ok(9));
        assert!(shared_action_tick("BASC", |c| Some((256, vec![if c.ends_with("BOW") { 8 } else { 9 }]))).is_err());
        assert!(shared_action_tick("BASC", |_| None).is_err());
    }

    #[test]
    fn class_codes_skip_the_expansion_row() {
        assert_eq!(class_codes(CLASSES.as_bytes()).unwrap(), ["ama", "sor", "nec", "pal", "bar", "dru", "ass"]);
    }

    /// barb's rule: `stsoundclass` only for the owning class, `stsound` for any caster; the Sorceress (the avatar
    /// class) sounds through this module too.
    #[test]
    fn start_sounds_for_every_class() {
        let s = fixture();
        assert_eq!(s.at_send(Some(4), 149, None).play, ["barbarian_battleorders_1"]);
        assert!(s.at_send(Some(0), 149, None).play.is_empty(), "another class casting a Barbarian skill: no class sound");
        assert!(s.at_send(None, 149, None).play.is_empty());
        assert_eq!(s.at_send(Some(0), 151, None).play, ["barbarian_whirlwind"]);
        assert!(s.at_send(Some(4), 147, None).play.is_empty());
        assert_eq!(s.at_send(Some(1), 36, None).play, ["sorceress_firebolt"], "the Sorceress avatar is not left to audio");
    }

    #[test]
    fn delay_and_success_flags_are_listed() {
        let s = fixture();
        let bash = s.at_send(Some(4), 126, None);
        assert_eq!(bash.play, ["barbarian_grunt_small_1"]);
        assert!(bash.notes.iter().any(|n| n.contains("stsounddelay not applied")) && bash.delay_ticks == 0);
        assert!(s.at_send(Some(4), 132, None).notes.iter().any(|n| n.contains("stsuccessonly")));
        assert!(s.at_send(Some(4), 999, None).notes[0].contains("no skills.txt row"));
    }

    const HITCLASS: &str = "Hit Class\tCode\nNone\t\nHand To Hand\thth\nOne Hand Swing vs. Small\t1hss\n\
One Hand Swing vs. Large\t1hsl\nTwo Hand Swing vs. Small\t2hss\nTwo Hand Swing vs. Large\t2hsl\n\
One Hand Thrust\t1ht\nTwo Hand Thrust\t2ht\nClub\tclub\nStaff\tstaf\nBow\tbow\nCrossbow\txbow\nClaw\tclaw\nOverlay\tover\n";
    /// Fixture rows (values chosen for the arithmetic, not copied from the installed table).
    const WEAPONS: &str = "name\tcode\thit class\tspeed\nSword A\tssd\t1hss\t0\nSword B\tlsd\t1hsl\t10\n\
Axe C\tgax\t2hsl\t-10\nBow D\tsbw\tbow\t0\n";

    /// Check the three-tick adjustment at speed 256 and with a faster swing.
    #[test]
    fn start_delay_frames_follow_the_unit_sound_table() {
        let at = |hit_class, anim_speed| StartDelay { hit_class, anim_speed }.frames();
        assert_eq!(at(HIT_CLASS_HTH, 256), Some(3));
        assert_eq!(at(2, 256), Some(3), "1hss");
        assert_eq!(at(5, 256), Some(5), "2hsl");
        assert_eq!(at(10, 256), Some(-3), "bow: no table entry, the sound starts at once");
        assert_eq!(at(2, 320), Some(2), "(6 x 256 + 128) / 320 = 5");
        assert_eq!(at(14, 256), None);
    }

    /// Check the 15..=175 attack rate clamp and diminished faster attack bonus.
    #[test]
    fn attack_animation_speed_law() {
        assert_eq!(attack_anim_speed(100, 0), 256);
        assert_eq!(attack_anim_speed(90, 0), 230);
        assert_eq!(attack_anim_speed(100, 20), 256 * 117 / 100, "120 x 20 / 140 = 17");
        assert_eq!(attack_anim_speed(400, 0), 256 * 175 / 100);
        assert_eq!(attack_anim_speed(-50, 0), 256 * 15 / 100);
    }

    #[test]
    fn hero_weapons_give_the_hit_class_and_the_speed() {
        let t = HitClasses::parse(WEAPONS.as_bytes(), HITCLASS.as_bytes()).unwrap();
        assert_eq!(t.weapon("SSD"), Some((2, 0)));
        let d = |arms, rate, ias| t.hero(arms, rate, ias).unwrap();
        assert_eq!(d([None, None], None, 0), StartDelay { hit_class: 1, anim_speed: 256 });
        assert_eq!(d([Some("lsd"), None], Some(100), 0), StartDelay { hit_class: 3, anim_speed: 230 });
        assert_eq!(d([None, Some("gax")], None, 0), StartDelay { hit_class: 5, anim_speed: 281 });
        assert_eq!(d([Some("ssd"), Some("lsd")], None, 0), StartDelay { hit_class: 2, anim_speed: 256 * 95 / 100 }, "mean of both");
        assert!(t.hero([Some("xyz"), None], None, 0).is_err());
        let bash = fixture().at_send(Some(4), 126, Some(d([Some("gax"), None], None, 0)));
        assert_eq!((bash.play.as_slice(), bash.delay_ticks), (["barbarian_grunt_small_1".to_owned()].as_slice(), 4));
        let bow = fixture().at_send(Some(4), 126, Some(d([Some("sbw"), None], None, 0)));
        assert_eq!(bow.delay_ticks, 0);
        assert_eq!(fixture().at_send(Some(4), 149, Some(d([Some("gax"), None], None, 0))).delay_ticks, 0, "no stsounddelay");
    }

    /// Check the COF weapon class and speed penalty, including the truncated mean for two weapons.
    #[test]
    fn unit_arms_give_the_weapon_class_and_speed() {
        let t = HitClasses::parse(WEAPONS.as_bytes(), HITCLASS.as_bytes()).unwrap();
        // (case, [right, left], expected (COF class, weapon speed))
        let cases: &[(&str, [Option<&str>; 2], (&[u8; 3], i32))] = &[
            ("bare hands", [None, None], (b"HTH", 0)),
            ("a short sword", [Some("ssd"), None], (b"1HS", 0)),
            ("a slow long sword", [Some("lsd"), None], (b"1HS", 10)),
            ("a fast axe in the left hand", [None, Some("gax")], (b"2HS", -10)),
            ("a bow", [Some("sbw"), None], (b"BOW", 0)),
            ("two swords: the mean speed", [Some("ssd"), Some("lsd")], (b"1SS", 5)),
            ("a slow and a fast weapon cancel (no wclass column: both 1HS)", [Some("lsd"), Some("gax")], (b"1SS", 0)),
            ("an unknown code counts as empty", [Some("xyz"), None], (b"HTH", 0)),
        ];
        for &(case, arms, (class, speed)) in cases {
            assert_eq!(t.weapon_rate_for_class(Some(1), arms, false), (*class, speed), "{case}");
        }
    }

    /// Installed hitclass.txt keeps the classic row order the unit sound table is indexed with, and the Barbarian
    /// start-delay skills take 3 frames with a Short Sword.
    #[test]
    fn installed_hit_classes_index_the_unit_sound_table() {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap();
        let h = d2r_audio::tables::Tsv::parse(&read(HITCLASS_TXT));
        let codes: Vec<&str> = h.rows.iter().map(|r| h.get(r, "Code").trim()).collect();
        assert_eq!(codes, ["", "hth", "1hss", "1hsl", "2hss", "2hsl", "1ht", "2ht", "club", "staf", "bow", "xbow", "claw", "over"]);
        let t = HitClasses::parse(&read(WEAPONS_TXT), &read(HITCLASS_TXT)).unwrap();
        let ssd = t.weapon("ssd").unwrap();
        println!("installed Short Sword hit class row {} speed {}", ssd.0, ssd.1);
        let s = CastSounds::parse(&read(SKILLS_TXT), &read(PLAYERCLASS_TXT)).unwrap();
        let hero = t.hero([Some("ssd"), None], None, 0).unwrap();
        for skill in [126, 139, 144, 152] {
            let a = s.at_send(Some(4), skill, Some(hero));
            println!("skill {skill}: {:?} after {} frames ({:?})", a.play, a.delay_ticks, a.notes);
            assert!(!a.play.is_empty() && a.delay_ticks > 0, "skill {skill}");
        }
    }

    /// Installed tables (`D2R_GAME_FILES`): every class's start sounds name sounds.txt rows.
    #[test]
    fn installed_start_sounds_of_every_class() {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::require();
        let read = |rel: &str| CatalogFiles::read(files, rel).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let s = CastSounds::parse(&read(SKILLS_TXT), &read(PLAYERCLASS_TXT)).unwrap();
        let sounds = d2r_audio::tables::Tsv::parse(&read(d2r_audio::tables::SOUNDS_TXT));
        let names: std::collections::BTreeSet<&str> = sounds.rows.iter().map(|r| sounds.get(r, "Sound").trim()).collect();
        let mut sounded = [0usize; 7];
        for (id, row) in &s.rows {
            let Some(class) = row.charclass.filter(|c| *c < 7) else { continue };
            let a = s.at_send(Some(class), *id, None);
            for p in &a.play {
                assert!(names.contains(p.as_str()), "skill {id}: {p} is not a sounds.txt row");
            }
            sounded[usize::from(class)] += usize::from(!a.play.is_empty());
        }
        println!("cast sounds skills with a start sound per class (ama sor nec pal bar dru ass): {sounded:?}");
        assert!(sounded.iter().all(|n| *n > 0), "{sounded:?}");
        assert_eq!(s.at_send(Some(4), 149, None).play, ["barbarian_battleorders_1"]);
    }

    /// A club plays the large one-hand swing. Bows, crossbows and claws play no swing.
    #[test]
    fn weapon_swing_hit_class_mapping() {
        assert_eq!(swing_sound_for_hit_class("1hss"), Some("weapon_1hs_small_1"));
        assert_eq!(swing_sound_for_hit_class("1hsl"), Some("weapon_1hs_large_1"));
        assert_eq!(swing_sound_for_hit_class("2hss"), Some("weapon_2hs_small_1"));
        assert_eq!(swing_sound_for_hit_class("2hsl"), Some("weapon_2hs_large_1"));
        assert_eq!(swing_sound_for_hit_class("1ht"), Some("weapon_1ht_1"));
        assert_eq!(swing_sound_for_hit_class("2ht"), Some("weapon_2ht_1"));
        assert_eq!(swing_sound_for_hit_class("club"), Some("weapon_1hs_large_1"));
        assert_eq!(swing_sound_for_hit_class("staf"), Some("weapon_staff_1"));
        assert_eq!(swing_sound_for_hit_class("hth"), Some("weapon_punch_1"));
        for none in ["bow", "xbow", "claw", "over", "", "unknown"] {
            assert_eq!(swing_sound_for_hit_class(none), None, "{none}");
        }
        assert_eq!(weapon_event_sound(0x31), Some("weapon_punch_1"), "the low four bits");
        assert_eq!(weapon_event_sound(14), None);
        assert_eq!(WEAPON_RELEASE_SKILLS, &[0, 2, 140]);
    }

    #[test]
    fn installed_remote_weapon_cues_follow_durability_without_changing_local_timing() {
        use crate::live_items::{Holder, InstanceTail, LiveItems};
        use crate::play::movement::others::worn_of;
        use d2_gs::item_commands::{ItemGuid, ItemStat};
        use d2_items::items::{ItemAction, ItemFlags, ItemTail, TailField, WireDurability};
        use d2r_assets::item_catalog::ItemCatalog;

        let files = d2r_assets::gamefiles::require();
        let mut items = LiveItems::new(Some(std::sync::Arc::new(ItemCatalog::load(files, "enUS"))));
        items.set_player(1);
        let peer = Holder::Unit { unit_type: 0, unit_id: 22 };
        let local = Holder::Unit { unit_type: 0, unit_id: 1 };
        items.test_insert_equipped(10, peer, 4, "fla", ItemFlags(0), ItemAction::Equip, None);
        items.test_insert_equipped(11, peer, 11, "sbw", ItemFlags(0), ItemAction::Equip, None);
        items.test_insert_equipped(20, local, 4, "dgr", ItemFlags(0), ItemAction::Equip, None);
        let mut flail = items.get(10).unwrap().clone();
        flail.tail = InstanceTail::Decoded {
            item_level: 1, sockets_filled: 0, stats: Default::default(),
            tail: ItemTail { durability: TailField::Value(WireDurability { max: 30, current: Some(1) }), ..Default::default() },
        };
        items.insert_for_test(flail);

        let local_timing = |items: &LiveItems| (hero_anim_context_for_class(items, Some(7), Some(100), 0, 0), hero_delay(items, Some(100), 0));
        let peer_cues = |items: &LiveItems| (unit_weapon_rate(items, 22, 7).unwrap(), player_hit_class(items, Some(22)).unwrap());
        let timing = local_timing(&items);
        let armed = peer_cues(&items);
        assert_eq!(armed.0.0, *b"1HS");
        assert_ne!(armed.1, 1);
        let durability = |value| ItemStat { item: ItemGuid(10), stat: 72, layer: 0, value };
        items.apply_stat(&durability(0));
        let broken = items.get(10).unwrap();
        assert!(items.is_item_broken(broken));
        assert!(!broken.flags.unwrap().has(ItemFlags::BROKEN), "peer stat update leaves the original flags intact");
        assert_eq!(worn_of(&items, 22).is_empty(), crate::live_items::broken_equip_on());
        let unarmed = ((*b"HTH", 0), 1);
        assert_eq!(peer_cues(&items), if crate::live_items::broken_equip_on() { unarmed } else { armed });
        items.apply_stat(&durability(1));
        assert_eq!(peer_cues(&items), armed);
        items.remove(10);
        assert_eq!(peer_cues(&items), unarmed, "the alternate bow is inactive");
        items.test_insert_equipped(11, peer, 5, "sbw", ItemFlags(0), ItemAction::WeaponSwitch, None);
        assert_eq!(unit_weapon_rate(&items, 22, 7).unwrap().0, *b"BOW");
        items.apply_tooltip_broken(20, 1, true);
        assert!(items.is_item_broken(items.get(20).unwrap()));
        assert_eq!(local_timing(&items), timing);
    }

    /// The first weapon equipped is primary (default `weapsel` and `weapsel` 3 at frame 0). Removing it
    /// promotes the other weapon, which stays primary after re-equipping. A lone weapon in either hand
    /// wins, and empty hands use `hth`. Uses installed tables (`D2R_GAME_FILES`).
    #[test]
    fn followups_dual_wield_swings_with_the_primary_weapon() {
        use crate::live_items::{Holder, LiveItems};
        use d2_items::items::{ItemAction, ItemFlags};
        use d2r_assets::item_catalog::ItemCatalog;
        let files = d2r_assets::gamefiles::require();
        let rows = HitClasses::installed().expect("installed weapons.txt / hitclass.txt");
        let hit = |code: &str| rows.weapon(code).unwrap().0;
        let (axe, dagger) = (hit("hax"), hit("dgr"));
        assert_ne!(axe, dagger, "Hand Axe and Dagger have different hit classes");
        let catalog = std::sync::Arc::new(ItemCatalog::load(files, "enUS"));
        let peer = Holder::Unit { unit_type: 0, unit_id: 22 };
        let mut items = LiveItems::new(Some(catalog));
        items.set_player(1);
        assert_eq!(player_hit_class(&items, Some(22)), Some(1), "no weapon: hth");
        // the left arm's axe first, then the right arm's dagger: the axe is primary (the old choice took the right arm)
        items.test_insert_equipped(10, peer, 5, "hax", ItemFlags(0), ItemAction::Equip, None);
        assert_eq!(player_hit_class(&items, Some(22)), Some(axe), "one weapon in the left arm");
        items.test_insert_equipped(11, peer, 4, "dgr", ItemFlags(0), ItemAction::Equip, None);
        assert_eq!(player_hit_class(&items, Some(22)), Some(axe), "the axe entered first");
        // the axe taken off: the dagger is primary; the axe put back keeps the dagger primary
        items.test_insert_equipped(10, peer, 5, "hax", ItemFlags(0), ItemAction::Unequip, None);
        assert_eq!(player_hit_class(&items, Some(22)), Some(dagger));
        items.test_insert_equipped(10, peer, 5, "hax", ItemFlags(0), ItemAction::Equip, None);
        assert_eq!(player_hit_class(&items, Some(22)), Some(dagger), "the dagger stays primary");
        // the local player alike
        items.test_insert_equipped(20, Holder::Own, 4, "dgr", ItemFlags(0), ItemAction::Equip, None);
        items.test_insert_equipped(21, Holder::Own, 5, "hax", ItemFlags(0), ItemAction::Equip, None);
        assert_eq!(player_hit_class(&items, None), Some(dagger));
        // an unknown arrival falls back to the right arm first
        assert_eq!(dual_wield_pick(&[(u64::MAX, true, 3), (u64::MAX, false, 7)]), Some(7));
        assert_eq!(dual_wield_pick(&[(5, true, 3), (9, false, 7)]), Some(3));
        assert_eq!(dual_wield_pick(&[]), None);
    }

    /// The installed Barbarian HD clips decide the hero's weapon sounds (events: the drawn clip's weapon event plays
    /// the swing): the `A1` attack clip of Bash, Stun, Concentrate and Berserk carries one weapon sound event
    /// (category 2). Leap Attack's air clip opens with it. The Double Throw clip
    /// carries only its two hand releases, so the local cast leaves its throw sounds to the two drawn missiles'
    /// `TravelSound`. None of these melee skills plays a swing at the send.
    #[test]
    fn barbarian_hd_clips_decide_stun_leap_attack_and_double_throw_sounds() {
        use d2r_assets::casc::CascSource;
        let mut game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let raw = game.read_raw("data/hd/character/player/barbarian/animation/combined.timelines").expect("Barbarian timelines");
        let tl: serde_json::Value = serde_json::from_slice(&raw).expect("timelines JSON");
        let events = |clip: &str| tl["timelines"][clip]["animationEvents"].as_array().cloned().unwrap_or_else(|| panic!("clip {clip}"));
        let weapon_events = |clip: &str| events(clip).iter().filter(|e| is_weapon_event(e)).count();
        let releases = |clip: &str| events(clip).iter().filter(|e| e["type"] == "AnimationReleasePoint").count();
        assert_eq!(weapon_events("1ss_attack1"), 1, "the A1 clip of Bash, Stun, Concentrate and Berserk");
        assert_eq!(weapon_events("1ss_doublethrow"), 0);
        assert_eq!(releases("1ss_doublethrow"), 2);
        let items = crate::live_items::LiveItems::new(None);
        for skill in [126u16, 139, 143, 144, 152] {
            assert!(!WEAPON_RELEASE_SKILLS.contains(&skill), "skill {skill} swings from its clip's weapon event");
            assert_eq!(weapon_attack_sound(&items, skill), None, "skill {skill}: no swing at the send");
            assert!(!local_throw_travel_drawn(skill));
        }
        assert_eq!(weapon_events("1ss_leap_air_attack"), 1, "Leap Attack swings in its air clip");
        let air_swing_at = events("1ss_leap_air_attack")
            .iter()
            .find(|e| is_weapon_event(e))
            .and_then(|e| e["eventTimestamp"].as_f64())
            .expect("air clip weapon event time");
        assert!(air_swing_at.abs() < 1e-6, "the air clip's weapon event opens the clip: {air_swing_at}");
        assert!(local_throw_travel_drawn(140), "Double Throw: the drawn missiles play the throw sounds");
        assert!(!local_throw_travel_drawn(2), "Throw keeps the hero's throw sound");
        assert_eq!(weapon_attack_sound(&items, 2), Some("weapon_throw_1"));
    }

    fn is_weapon_event(e: &serde_json::Value) -> bool {
        e["type"] == "PlaySoundByCategory"
            && e["eventParams"].as_array().into_iter().flatten().any(|p| p["parameterName"] == "category" && p["value"] == 2)
    }

    /// The weapon event table against the installed tables, and the
    /// weapon events of every hero class's clips.
    /// - hitclass.txt rows are [`HIT_CLASS_CODES`] in order; the table's sounds.txt `*Index` values name
    ///   [`WEAPON_EVENT_ROWS`] (each redirecting to an HD row); weapons.txt examples per class of weapon.
    /// - Each class: every `<pose>_attack1` clip carries exactly one weapon event, no clip more than one; throw and
    ///   kick clips none; weapon events sit only in attack, skill, leap and double swing clips; the swing of each
    ///   pose resolves to the expected row for a matching hit class.
    #[test]
    fn hero_weapon_events_of_every_class() {
        use d2r_assets::casc::CascSource;
        let _ = d2r_assets::gamefiles::require();
        let mut game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let hitclass = d2r_audio::tables::Tsv::parse(&game.read_raw(HITCLASS_TXT).expect("hitclass.txt"));
        let codes: Vec<String> = hitclass.rows.iter().map(|r| hitclass.get(r, "Code").trim().to_ascii_lowercase()).collect();
        assert_eq!(codes, HIT_CLASS_CODES.to_vec(), "hitclass.txt row order");
        let sounds = d2r_audio::tables::Tsv::parse(&game.read_raw("data/global/excel/sounds.txt").expect("sounds.txt"));
        for (index, name) in WEAPON_EVENT_ROWS {
            let row = sounds.rows.iter().find(|r| sounds.get(r, "*Index").trim() == index.to_string()).unwrap_or_else(|| panic!("*Index {index}"));
            assert_eq!(sounds.get(row, "Sound").trim(), name, "*Index {index}");
            assert!(sounds.get(row, "Redirect").trim().contains("_hd"), "{name} redirects to an HD row");
        }
        for (i, (index, _)) in d2r_audio::tables::PLAYER_WEAPON_SOUNDS.iter().enumerate() {
            assert!(*index == 0 || WEAPON_EVENT_ROWS.iter().any(|(j, _)| j == index), "hit class {i}: *Index {index}");
        }
        let hit = HitClasses::parse(&game.read_raw(WEAPONS_TXT).expect("weapons.txt"), &game.read_raw(HITCLASS_TXT).unwrap()).expect("weapon hit classes");
        for (code, want) in [
            ("ssd", Some("weapon_1hs_large_1")), // Short Sword: 1hsl
            ("hax", Some("weapon_1hs_large_1")), // Hand Axe: 1hsl
            ("ktr", Some("weapon_1hs_large_1")), // Katar (an Assassin claw): 1hsl, not claw
            ("clb", Some("weapon_1hs_large_1")), // Club: club
            ("sst", Some("weapon_1hs_large_1")), // Short Staff: club
            ("lst", Some("weapon_staff_1")),     // Long Staff: staf
            ("wnd", Some("weapon_1hs_small_1")), // Wand: 1hss
            ("2hs", Some("weapon_2hs_small_1")), // Two-Handed Sword: 2hss
            ("bax", Some("weapon_2hs_large_1")), // Broad Axe: 2hsl
            ("spr", Some("weapon_2ht_1")),       // Spear: 2ht
            ("jav", Some("weapon_1ht_1")),       // Javelin: 1ht
            ("dgr", Some("weapon_1ht_1")),       // Dagger: 1ht
            ("sbw", None),                       // Short Bow: bow
            ("lxb", None),                       // Light Crossbow: xbow
        ] {
            let (row, _) = *hit.weapons.get(code).unwrap_or_else(|| panic!("weapons.txt {code}"));
            assert_eq!(weapon_event_sound(row), want, "{code}: hit class {row} ({})", HIT_CLASS_CODES[usize::from(row)]);
        }
        // Per pose prefix: a hit class the pose is drawn with (its weapon event resolves to that hit class's row; no
        // installed weapon has the claw hit class).
        let pose_hit = |pose: &str| -> Option<u8> {
            Some(match pose {
                "hth" => 1,
                "1hs" | "1ss" | "1js" => 3,
                "1ht" | "1jt" | "1st" => 6,
                "2hs" => 5,
                "2ht" => 7,
                "stf" => 9,
                "bow" => 10,
                "xbw" => 11,
                "ht1" | "ht2" => 3, // katars and claws: 1hsl
                _ => return None,
            })
        };
        let mut summary = Vec::new();
        for class in ["amazon", "sorceress", "necromancer", "paladin", "barbarian", "druid", "assassin"] {
            let raw = game.read_raw(&format!("data/hd/character/player/{class}/animation/combined.timelines")).expect("class timelines");
            let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(&raw);
            let tl: serde_json::Value = serde_json::from_slice(raw).expect("timelines JSON");
            let clips = tl["timelines"].as_object().expect("timelines");
            if class == "amazon" {
                // CLIPLESS_SWING_SKILLS: Jab's drawn clips have no timeline entry, so no weapon event.
                for jab in ["2ht_jab", "1ht_jab"] {
                    assert!(!clips.contains_key(jab), "amazon {jab} now has a timeline: Jab can leave CLIPLESS_SWING_SKILLS");
                }
                let unarmed = crate::live_items::LiveItems::new(None);
                assert_eq!(weapon_attack_sound(&unarmed, 10), Some("weapon_punch_1"), "Jab keeps the classic swing at the send");
            }
            let (mut with, mut attack1, mut sounding) = (0, 0, 0);
            for (clip, v) in clips {
                let n = v["animationEvents"].as_array().into_iter().flatten().filter(|e| is_weapon_event(e)).count();
                assert!(n <= 1, "{class} {clip}: {n} weapon events");
                let (pose, action) = clip.split_once('_').unwrap_or((clip, ""));
                if action.contains("throw") || action.contains("kick") {
                    assert_eq!(n, 0, "{class} {clip}: a throw / kick clip has no weapon event");
                }
                if action == "attack1" {
                    attack1 += 1;
                    assert_eq!(n, 1, "{class} {clip}: every attack1 clip has its weapon event");
                }
                if n == 0 {
                    continue;
                }
                with += 1;
                assert!(
                    action.starts_with("attack") || action.starts_with("skill") || action.contains("leap") || action.contains("doubleswing"),
                    "{class} {clip}: weapon event in an unexpected clip"
                );
                let hc = pose_hit(pose).unwrap_or_else(|| panic!("{class} {clip}: pose {pose}"));
                if weapon_event_sound(hc).is_some() {
                    sounding += 1;
                }
            }
            assert!(attack1 >= 7, "{class}: {attack1} attack1 clips");
            summary.push(format!("{class}: {with} clips with a weapon event ({attack1} attack1, {sounding} with a sounding pose)"));
        }
        println!("events weapon events: {}", summary.join("; "));
    }

    #[test]
    fn other_player_cast_sounds_cover_spells_warcries_and_remote_weapons() {
        let skills = "skill\t*Id\tcharclass\tstsound\tstsoundclass\tstsounddelay\tstsuccessonly\tdosound\ttgtsound\n\
            Attack\t0\t\t\t\t\t\t\t\n\
            Throw\t2\t\t\t\t\t\t\t\n\
            Fire Ball\t47\tsor\tsorceress_fireball_1\t\t\t\t\t\n\
            Teleport\t54\tsor\tsorceress_teleport\t\t\t\t\t\n\
            Meteor\t56\tsor\tsorceress_cast_fire\t\t\t\tsorceress_meteor_launch\t\n\
            Blessed Hammer\t112\tpal\tpaladin_blessedhammer\t\t\t\t\t\n\
            Battle Orders\t149\tbar\t\tbarbarian_battleorders_1\t\t\t\t\n";
        let classes = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\nPaladin\tpal\nBarbarian\tbar\n";
        let rows = CastSounds::parse(skills.as_bytes(), classes.as_bytes()).unwrap();
        let items = crate::live_items::LiveItems::new(None);
        // Remote Sorceress Teleport & Meteor (includes do-frame sound!).
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(1), 9, 54), vec!["sorceress_teleport"]);
        assert_eq!(
            other_cast_sounds_from_rows(&rows, &items, Some(1), 9, 56),
            vec!["sorceress_cast_fire", "sorceress_meteor_launch"]
        );
        // Remote Paladin casting Enigma Teleport (54) & Blessed Hammer (112) & CtA Battle Orders (149: travel ring without Barb voice!).
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(3), 9, 54), vec!["sorceress_teleport"]);
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(3), 9, 112), vec!["paladin_blessedhammer"]);
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(3), 9, 149), vec!["barbarian_circle_1"]);
        // Remote Barbarian casting Battle Orders (149): Barbarian voice + travel ring!
        assert_eq!(
            other_cast_sounds_from_rows(&rows, &items, Some(4), 9, 149),
            vec!["barbarian_battleorders_1", "barbarian_circle_1"]
        );
        // Remote Throw (2); the unarmed Attack (0) swing plays from the drawn clip's weapon event, not here.
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(0), 9, 2), vec!["weapon_throw_1"]);
        assert_eq!(
            other_cast_sounds_from_rows(&rows, &items, Some(0), 9, 0),
            Vec::<String>::new()
        );
    }

    #[test]
    #[ignore = "installed GameFiles: Barbarian melee hit classes across 1H, dual-wield, 2H, and weapon swap"]
    fn barbarian_melee_weapons_resolve_hit_classes_and_swap_cleanly() {
        use crate::live_items::{Holder, LiveItems};
        use d2_items::items::{ItemAction, ItemFlags};
        use d2r_assets::item_catalog::ItemCatalog;
        use std::sync::Arc;
        let files = d2r_assets::gamefiles::require();
        let catalog = Arc::new(ItemCatalog::load(files, "enUS"));
        let me = Holder::Unit { unit_type: 0, unit_id: 42 };
        let cases: &[(&str, &[(u8, &str)], &str)] = &[
            ("unarmed", &[], "weapon_punch_1"),
            ("1H short sword", &[(4, "ssd")], "weapon_1hs_large_1"),
            ("1H phase blade", &[(4, "7cr")], "weapon_1hs_large_1"),
            ("1H hand axe", &[(4, "hax")], "weapon_1hs_large_1"),
            ("1H club", &[(4, "clb")], "weapon_1hs_large_1"),
            ("1H mace", &[(4, "mac")], "weapon_1hs_large_1"),
            ("1H dagger", &[(4, "dgr")], "weapon_1ht_1"),
            ("dual-wield axe + dagger (primary axe)", &[(4, "hax"), (5, "dgr")], "weapon_1hs_large_1"),
            ("dual-wield dagger + axe (primary dagger)", &[(5, "dgr"), (4, "hax")], "weapon_1ht_1"),
            ("2H sword", &[(4, "2hs")], "weapon_2hs_small_1"),
            ("2H broad axe", &[(4, "bax")], "weapon_2hs_large_1"),
            ("2H spear", &[(4, "spr")], "weapon_2ht_1"),
            ("inactive weapon-swap slots ignored", &[(11, "bax"), (12, "2hs")], "weapon_punch_1"),
            ("active 1H axe with inactive 2H axe on swap", &[(4, "hax"), (11, "bax")], "weapon_1hs_large_1"),
        ];
        for &(label, equipped, want_sound) in cases {
            let mut items = LiveItems::new(Some(catalog.clone()));
            items.set_player(42);
            for (idx, &(slot, code)) in equipped.iter().enumerate() {
                items.test_insert_equipped(100 + idx as u32, me, slot, code, ItemFlags(0), ItemAction::Equip, None);
            }
            let hc = player_hit_class(&items, None).expect("installed hit class table");
            assert_eq!(weapon_event_sound(hc), Some(want_sound), "{label}: hit class {hc}");
        }
    }

    #[test]
    fn bow_and_xbow_release_ticks_scale_with_ias() {
        let base_bow = StartDelay { hit_class: 10, anim_speed: 256 };
        let fast_bow = StartDelay { hit_class: 10, anim_speed: 384 };
        let base_xbow = StartDelay { hit_class: 11, anim_speed: 256 };
        assert_eq!(ranged_release_ticks(Some(base_bow), false), 6);
        assert_eq!(ranged_release_ticks(Some(fast_bow), false), 4);
        assert_eq!(ranged_release_ticks(Some(base_xbow), true), 7);
    }

    /// Verify that installed `data/global/animdata.d2` drives exact
    /// per-class/per-weapon action ticks (Amazon bow AMA1BOW frame 6, xbow AMA1XBW frame 9, Druid cast DZSCBOW
    /// speed 208, Assassin claw AIA1HT1 speed 208, Barbarian 1HS/2HS/throw, Assassin Fire Blast 251 `dosound`)
    /// and check 48 kHz stereo PCM onsets for `weapon_bow_draw_1` at 0 ms followed by `weapon_bow_1`
    /// at the `AMA1BOW` action frame (about 160?240 ms).
    #[test]
    fn animdata_driven_sound_timing_and_48k_pcm_onsets() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::items::{CueAt, ItemCue};
        use d2r_audio::mix::Mixer;
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).unwrap();
        let ad = AnimData::parse(&read_raw(ANIMDATA_D2), Some(&read_raw(PLRTYPE_TXT))).expect("animdata.d2");
        // Verify real animdata.d2 speeds & action frames across classes & weapon classes!
        assert_eq!(ad.record("AMA1BOW").unwrap().action_frame, Some(6));
        assert_eq!(ad.record("AMA1XBW").unwrap().action_frame, Some(9));
        assert_eq!(ad.record("DZSCBOW").unwrap().anim_speed, 208);
        assert_eq!(ad.record("AIA1HT1").unwrap().anim_speed, 208);
        // Amazon bow AMA1BOW: base 100% -> 6 ticks (240 ms); fast bow (-10 speed + 20 IAS -> rate 127%) -> 5 ticks (200 ms).
        let t_ama_bow_base = ad.player_action_ticks(0, "A1", "BOW", 100).unwrap();
        let t_ama_bow_fast = ad.player_action_ticks(0, "A1", "BOW", rate_percent(110, 20)).unwrap();
        let t_ama_xbow = ad.player_action_ticks(0, "A1", "XBW", 100).unwrap();
        let t_dru_cast = ad.player_action_ticks(5, "SC", "BOW", 100).unwrap();
        let t_asn_claw = ad.player_action_ticks(6, "A1", "HT1", 100).unwrap();
        assert_eq!(t_ama_bow_base, 6);
        assert!((4..=5).contains(&t_ama_bow_fast), "fast Amazon bow ticks={t_ama_bow_fast}");
        assert_eq!(t_ama_xbow, 9);
        assert_eq!(t_dru_cast, 10, "Druid DZSCBOW frame 8 / speed 208 -> 10 ticks");
        assert_eq!(t_asn_claw, 8, "Assassin AIA1HT1 (6 * 256 + 128) / 208 = 8 ticks");
        // All 16 player skills with dosound/tgtsound are now accepted generically (not just the old 12-skill list)!
        let cs = CastSounds::parse(&read_raw(SKILLS_TXT), &read_raw(PLAYERCLASS_TXT)).expect("skills.txt");
        assert_eq!(cs.do_frame(251, 8).play, vec!["weapon_throw_1"], "Fire Blast 251 dosound");
        assert_eq!(cs.do_frame(253, 8).play, vec!["paladin_holybolt_impact_1"], "Psychic Hammer 253 tgtsound");
        assert_eq!(cs.do_frame(256, 8).play, vec!["weapon_throw_1"], "Shock Web 256 dosound");
        // Real 48 kHz stereo PCM timing proof: schedule `weapon_bow_draw_1` at tick 0 and `weapon_bow_1` at `t_ama_bow_fast`
        // ticks, render 40 ms blocks on the real Mixer, and measure exact onset timestamps!
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let draw_played = player.play("weapon_bow_draw_1", CueAt::Ui);
        assert!(matches!(draw_played, Played::Started { .. }));
        let _ = player.schedule(vec![ItemCue {
            sound: "weapon_bow_1".into(),
            at: CueAt::Ui,
            delay_ticks: t_ama_bow_fast,
        }]);
        let mut release_started_ms = None;
        let mut draw_pcm_peak = 0.0f32;
        let mut release_pcm_peak = 0.0f32;
        for tick in 0..12u32 {
            let pcm = mixer.lock().unwrap().pull(1920).expect("40ms 48kHz stereo");
            let pk = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
            if tick < t_ama_bow_fast {
                draw_pcm_peak = draw_pcm_peak.max(pk);
            } else {
                release_pcm_peak = release_pcm_peak.max(pk);
            }
            let started = player.advance(0.04);
            if started.iter().any(|p| matches!(p, Played::Started { sound, .. } if sound == "weapon_bow_1")) {
                release_started_ms = Some((tick + 1) * 40);
            }
        }
        eprintln!(
            "ANIM_PCM_CHECK: AMA1BOW fast release_ticks={t_ama_bow_fast} release_ms={release_started_ms:?} draw_peak={draw_pcm_peak:.4} release_peak={release_pcm_peak:.4}"
        );
        assert_eq!(release_started_ms, Some(t_ama_bow_fast * 40));
        assert!(draw_pcm_peak > 1e-4 && release_pcm_peak > 1e-3);
        // Sorceress Ice Blast (45) and Glacial Spike (55) cycle durations scale with FCR.
        // so cast-start/do sounds gate rapid hold/click spam while allowing legitimate back-to-back casts.
        let sor_sc = ad.player_record(1, "SC", "STF").expect("SOSCSTF record");
        let base_ticks = sor_sc.cycle_ticks(100);
        let fast_ticks = sor_sc.cycle_ticks(rate_percent(100, 105));
        assert!(base_ticks >= 12, "Sorceress base SC cycle ticks should be >= 12 (got {base_ticks})");
        assert!(fast_ticks < base_ticks && fast_ticks >= 7, "105 FCR Sorceress SC cycle ticks={fast_ticks}");
    }

    /// Jab plays skills.txt `dosound a` at the three sound event rows of its sequence (module
    /// "Sequence sound rows"), timed on the `SQ` record speed (else 256) under [`sequence_rate_pct`]; only
    /// Jab has the rule; a monster caster takes `dosound b`; another player's Jab plays `dosound a`, not the
    /// hit-class swing.
    #[test]
    fn jab_plays_its_sequence_sound_rows() {
        use d2r_assets::casc::CascSource;
        let mut game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let rows = CastSounds::parse(&game.read_raw(SKILLS_TXT).expect("skills.txt"), &game.read_raw(PLAYERCLASS_TXT).expect("playerclass.txt")).expect("skills rows");
        let ad = AnimData::parse(&game.read_raw(ANIMDATA_D2).expect("animdata.d2"), Some(&game.read_raw(PLRTYPE_TXT).expect("plrtype.txt"))).expect("animdata");
        let jab = rows.row(10).expect("Jab row");
        assert_eq!((jab.anim.as_deref(), jab.cltdofunc, jab.seqnum, jab.seqtrans.as_deref()), (Some("SQ"), Some(16), Some(1), Some("A1")));
        assert_eq!((jab.dosound_a.as_deref(), jab.dosound_b.as_deref()), (Some("weapon_1ht_1"), Some("weapon_2ht_1")));
        let users: Vec<u32> = rows.rows.iter().filter(|(_, r)| sequence_sound_row(r, true).is_some()).map(|(id, _)| *id).collect();
        assert_eq!(users, vec![10], "only Jab has cltdofunc 16 with a sequence");
        assert_eq!(sequence_sound_row(jab, false), Some("weapon_2ht_1"), "a monster caster: dosound b");
        for other in [19, 30, 107, 133, 147] {
            assert!(sequence_sound_row(rows.row(other).expect("row"), true).is_none(), "skill {other}: no sound trigger");
        }
        assert_eq!(sequence_sound_rows(1, "1ht"), &[1, 7, 13]);
        assert_eq!(sequence_sound_rows(1, "2HT"), &[1, 8, 15]);
        assert!(sequence_sound_rows(1, "HTH").is_empty() && sequence_sound_rows(1, "1JT").is_empty());
        assert_eq!(sequence_sound_rows(4, "1HS"), &[10]);
        assert!(sequence_sound_rows(4, "BOW").is_empty());
        let ctx = |wc: &[u8; 3], rate: i32| HeroAnimContext { weapon_class: *wc, attack_rate: rate, ..Default::default() };
        for (wc, points) in [(b"1HT", [1u32, 7, 13]), (b"2HT", [1, 8, 15])] {
            let cof = format!("AMSQ{}", std::str::from_utf8(wc).unwrap());
            let speed = ad.record(&cof).map_or(SEQUENCE_DEFAULT_SPEED, |r| r.anim_speed);
            for rate in [100, 130, 40, 175] {
                let s = sequence_sounds(jab, &ad, 0, ctx(wc, rate)).unwrap_or_else(|| panic!("{cof} rate {rate}"));
                assert_eq!(s.sound, "weapon_1ht_1", "a player plays dosound a whatever spear it holds");
                let step = speed * sequence_rate_pct(rate, 100, jab.use_attack_rate) / 100;
                let want: Vec<u32> = points.iter().map(|p| (p * 256).div_ceil(step)).collect();
                assert_eq!(s.ticks, want, "{cof} rate {rate}: {}", s.source);
                assert!(s.ticks.windows(2).all(|w| w[0] < w[1]));
                if rate == 100 {
                    eprintln!("jab: {cof} speed {speed} at rate 100: ticks {:?} ({})", s.ticks, s.source);
                }
            }
        }
        assert!(sequence_sounds(jab, &ad, 0, ctx(b"HTH", 100)).is_none(), "the hand-to-hand Jab table has no sound row");
        let items = crate::live_items::LiveItems::new(None);
        let other = other_cast_sounds_from_rows(&rows, &items, Some(0), 7, 10);
        assert!(other.iter().any(|s| s == "weapon_1ht_1"), "{other:?}");
        assert!(!other.iter().any(|s| s == "weapon_2ht_1"), "{other:?}");
    }

    #[test]
    fn sequence_sounds_take_the_sq_record_speed_not_seqtrans() {
        let skills = "skill\t*Id\tcharclass\tstsound\tstsoundclass\tstsounddelay\tstsuccessonly\tanim\tcltdofunc\tdosound a\tseqtrans\tseqnum\tUseAttackRate\n\
            Rated\t500\tama\t\t\t\t\tSQ\t16\tsnd\tA1\t1\t1\n\
            Fixed\t501\tama\t\t\t\t\tSQ\t16\tsnd\tA1\t1\t\n";
        let rows = CastSounds::parse(skills.as_bytes(), CLASSES.as_bytes()).unwrap();
        let ticks = |records: &[(&str, u32)], skill: u32, rate: i32, other: i32| {
            let mut bin = (records.len() as u32).to_le_bytes().to_vec();
            for (name, speed) in records {
                let mut rec = [0u8; 160];
                rec[..name.len()].copy_from_slice(name.as_bytes());
                rec[8..12].copy_from_slice(&13u32.to_le_bytes());
                rec[12..16].copy_from_slice(&speed.to_le_bytes());
                bin.extend(rec);
            }
            bin.extend([0u8; 255 * 4]);
            let ad = AnimData::parse(&bin, None).unwrap();
            let ctx = HeroAnimContext { weapon_class: *b"1HT", attack_rate: rate, other_anim_rate: other, ..Default::default() };
            sequence_sounds(rows.row(skill).unwrap(), &ad, 0, ctx).unwrap().ticks
        };
        let a1_only = [("AMA11HT", 384)];
        assert_eq!(ticks(&a1_only, 500, 100, 100), vec![2, 11, 19], "no SQ record: 256 at rate 70");
        assert_eq!(ticks(&a1_only, 501, 175, 100), vec![1, 7, 13], "no UseAttackRate: the attack rate is ignored");
        assert_eq!(ticks(&[("AMA11HT", 384), ("AMSQ1HT", 128)], 501, 100, 100), vec![2, 14, 26], "the SQ record's speed");
        assert_eq!(ticks(&a1_only, 501, 100, 50), vec![2, 14, 26], "a slowed stat 69 lengthens the cycle");
        assert_eq!(ticks(&a1_only, 500, 200, 100), vec![1, 5, 8], "170%, not 175 - 30");
    }

    #[test]
    fn sequence_penalty_comes_off_the_unclamped_attack_rate() {
        assert_eq!(raw_rate(200, 0), 200);
        assert_eq!(sequence_rate_pct(200, 100, true), 170);
        assert_eq!(HeroAnimContext { attack_rate: 200, ..Default::default() }.attack_rate_pct(), 175);
        assert_eq!(sequence_rate_pct(200, 50, false), 50);
    }

    #[cfg(feature = "world")]
    #[test]
    fn sequence_law_matches_the_renderer() {
        use d2r_render::attack;
        assert_eq!(SEQUENCE_DEFAULT_SPEED, attack::SEQUENCE_DEFAULT_SPEED);
        for rate in [15, 45, 70, 100, 175, 200] {
            for used in [false, true] {
                for other in [0, 50, 100, 220] {
                    let rates = attack::AttackRates { attack: rate, other_anim: other };
                    assert_eq!(sequence_rate_pct(rate, other, used), attack::sequence_rate_pct(rates, used), "{rate} {other} {used}");
                }
            }
        }
    }

    #[test]
    fn throw_anim_skills_resolve_release_sound_from_missile_or_fallback() {
        use crate::play::cast_missile_sounds::CastMissileTables;
        let skills = concat!(
            "skill\t*Id\tcharclass\tstsound\tstsoundclass\tstsounddelay\tstsuccessonly\tdosound\tanim\tcltmissile\tsrvmissile\tcltmissilea\n",
            "ThrowMissile\t401\tama\t\t\t\t\t\tTH\tcustom_throw_msl\t\t\n",
            "ThrowSrvMissile\t402\tama\t\t\t\t\t\tTH\t\tsrv_throw_msl\t\n",
            "ThrowAltMissile\t407\tama\t\t\t\t\t\tTH\t\t\talt_throw_msl\n",
            "ThrowFallback\t403\tama\t\t\t\t\t\tTH\tsilent_throw_msl\t\t\n",
            "ThrowWithDo\t404\tass\t\t\t\t\tweapon_throw_1\tTH\tcustom_throw_msl\t\t\n",
            "ThrowWithStart\t405\tpal\tsome_cast_snd\t\t\t\t\tTH\tcustom_throw_msl\t\t\n",
            "SpellMissile\t406\tsor\t\t\t\t\t\tSC\tcustom_throw_msl\t\t\n",
        );
        let missiles = concat!(
            "Missile\tTravelSound\tHitSound\n",
            "custom_throw_msl\tweapon_throw_1\t\n",
            "srv_throw_msl\tcustom_spin_sfx\t\n",
            "alt_throw_msl\tcustom_alt_sfx\t\n",
            "silent_throw_msl\t\t\n",
        );
        let rows = CastSounds::parse(skills.as_bytes(), CLASSES.as_bytes()).unwrap();
        let mt = CastMissileTables::parse(missiles.as_bytes()).unwrap();
        let items = crate::live_items::LiveItems::new(None);
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 401), Some("weapon_throw_1"));
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 402), Some("custom_spin_sfx"));
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 407), Some("custom_alt_sfx"));
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 403), Some("weapon_throw_1"));
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 404), None);
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 405), None);
        assert_eq!(weapon_attack_sound_with(Some(&rows), Some(&mt), &items, None, 406), None);
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(0), 7, 403), vec!["weapon_throw_1"]);
        assert_eq!(other_cast_sounds_from_rows(&rows, &items, Some(6), 7, 404), vec!["weapon_throw_1"]);

        let files = d2r_assets::gamefiles::require();
        use d2r_assets::item_catalog::CatalogFiles;
        let installed_rows = CastSounds::parse(
            &CatalogFiles::read(files, SKILLS_TXT).unwrap(),
            &CatalogFiles::read(files, PLAYERCLASS_TXT).unwrap(),
        )
        .unwrap();
        let installed_mt = CastMissileTables::parse(
            &CatalogFiles::read(files, crate::play::cast_missile_sounds::MISSILES_TXT).unwrap(),
        )
        .unwrap();
        assert_eq!(weapon_attack_sound_with(Some(&installed_rows), Some(&installed_mt), &items, None, 2), Some("weapon_throw_1"));
        assert_eq!(weapon_attack_sound_with(Some(&installed_rows), Some(&installed_mt), &items, None, 140), Some("weapon_throw_1"));
        for retail_non_release in [15u16, 20, 25, 35, 251, 256] {
            assert_eq!(
                weapon_attack_sound_with(Some(&installed_rows), Some(&installed_mt), &items, None, retail_non_release),
                None,
                "retail skill {retail_non_release} must not double-play"
            );
        }
    }
}
