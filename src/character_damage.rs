//! Character sheet damage range of the two mouse skills (vigor-shock): the original physical damage bounds of an
//! ordinary weapon attack, plus the elemental adds, over the same verified sources as the attack rating
//! (`character_attack`), the defense and the resistances (`resistance_feed`: join gate, base attributes, states,
//! the items layer). `Err` (a blank value) wherever an input is unknown or a rule is not ported; never a partial
//! value. The row gates (`descdam`, the line order) stay `character_panel::attack`'s (ui).
//!
//! Classic damage assumptions, with D2R parity unconfirmed
//!
//! - Use `secondary_mindamage` and `secondary_maxdamage` for wield type 2, otherwise `mindamage` and
//!   `maxdamage`. Unarmed bounds start at least at 1 and 2. Shift each bound and `item_normaldamage` left
//!   by 8 before adding. A minimum below 1 becomes 256. A maximum at or below the minimum becomes minimum + 256.
//! - Combine skill damage percent, `damagepercent`, weapon mastery and the strength and dexterity bonuses
//!   (`StrBonus * strength / 100` and `DexBonus * dexterity / 100`, or strength alone when unarmed). Clamp
//!   the sum to at least -90. Apply it plus `item_mindamage_percent` or `item_maxdamage_percent` to each
//!   bound using `character_defense::apply_ratio`. `SrcDam` 128 leaves both unchanged.
//! - In itemstatcost.txt, op 13 applies `item_maxdamage_percent` (17) and `item_mindamage_percent` (18) to
//!   the weapon's base stats. Op 4 adds `(level * value) >> 3` for `item_maxdamage_perlevel` (218).
//!   `item_maxdamage_percent_perlevel` (219) uses op 5.
//! - **Sheet composition**
//!   - weapons.txt `mindam` / `maxdam` / `2handmindam` / `2handmaxdam` are the base stats (ethereal: `3 * base /
//!     2`); a weapon's flat 23 / 24 falls back to its 21 / 22 when 0 and the row has `2handmindam` (or no
//!     `mindam`), likewise for the max;
//!   - the weapon's own 17 / 18 / 218 / 219 are consumed in its list and do not reach the unit's 17 / 18; those of
//!     other lists do (the `item_*damage_percent` term above);
//!   - on a non-weapon list 218 adds `(level * value) >> 3` to its 22 / 24, and a list's 23 / 24 fall back to its
//!     21 / 22 when 0;
//!   - A single weapon gives wield type 2 for `2handed`, or `1or2handed` for a Barbarian.
//!   - each elemental add: `max << 8` below 8 adds nothing; else both bounds `+= percentage(bound, mastery)`, at
//!     least 0, `>> 8`; poison adds over its duration (not ported here);
//!   - the shown range is the sum of the physical and the elemental bounds.
//!   - Op 13 rounding is uncertain. The strict check leaves the range blank if integer and floating-point
//!     percentages disagree after truncation.
//!
//! - **Skill damage display** (`skilldesc.txt` `descdam`; public documentation, D2R Data Guide (corrected),
//!   locbones.github.io/D2R_DataGuide, `skilldesc.txt` and `SkillCalc.txt`): `descdam` 7 "calculates the damage of a
//!   skill, including damage bonuses", with `ddam calc1` as a percent bonus and `ddam calc2` as a flat bonus;
//!   `descdam` 1 is the basic Attack damage through function 7. The calc codes: `lnXY` = `parX + (lvl - 1) * parY`,
//!   `parN` = skills.txt `ParamN`, `clcN` = skills.txt `calcN`, `lvl` = the skill level with bonuses.
//!   Apply the skill percentage with the other damage bonuses. Jab uses `3 * (lvl - 1) - 15`, Fend uses
//!   `70 + 10 * (lvl - 1)` and Impale uses `300 + 25 * (lvl - 1)`. Truncate negative percentages toward zero.
//!   Add flat damage afterward and clamp at zero.
//!
//! Known here: the skill Attack (0: skills.txt `SrcDam` 128, no skill damage columns, skilldesc `descdam` 1) at a
//! level above 0, with no arm weapon or with one merging arm weapon whose code has a weapons.txt row.
//! Ordinary Throw (`descdam` 3) uses a sole right-arm throwable weapon's `minmisdam` / `maxmisdam`
//! and its confirmed throw stats even without mastery. Confirmed mastery (`weapon_mastery`) adds a
//! percentage to matching attacks. Also supported on the same input terms is a `descdam` 7 skill at an
//! exact level whose `ddam calc1` / `ddam calc2` are
//! sums of integers, `lvl`, `parN`, `lnXY` and `clcN` of the same forms, with `SrcDam` 128, no `EType` conversion,
//! not a kick, no `itypeb` / `etypeb` columns, and a weapon of one of its `itypea` types and none of its `etypea`
//! types (installed: Jab, Impale and Fend). Guided Arrow reads its installed Multiple Shot hard-rank term
//! separately (Blizzard 2.4 patch notes and installed skills.txt / skilldesc.txt).
//! Spell ranges use confirmed connected-player facts. Telekinesis reads its exact rank and joined lightning
//! skill damage. Blessed Hammer (descdam 12) uses its own exact rank, the two hard synergies and the
//! Concentration state list's individual damagepercent. Both apply percentages before display truncation.
//! Deferred (unknown, UNRESOLVED): every other skill (synergy terms `skill('…'.blvl)`, `min`, `dm`, conditionals,
//! srcdam other than 128, conversions, kicks, the other `descdam` handlers, skills without `itypea` such as the
//! shapeshift skills, a skill whose weapon does not fit or that is used without a weapon, an inexact level), two arm
//! weapons (dual wield, claws), an arm weapon that does not merge (broken, requirements unmet, unidentified), a
//! mastery with unknown action or source, op 5 / 6 / 7 sources (219, by time), weapon enhanced damage carried by more than one list
//! (runewords, socketed jewels: per-list rounding), a non-weapon list with 21 xor 23 (or 22 xor 24) in a two-handed
//! wield (per-list fallback), poison adds, an elemental add with a hidden mastery, the level 0 display and value
//! colours (`damblue` / `damred`).

use std::collections::{BTreeSet, HashMap};

use d2r_ui::character_panel::resistance_sources::{OpRules, StatValue};
use d2_items::items::{ItemFlags, ItemQuality};

use crate::character_attack::{mastery_bonus, total, SkillLevel};
use crate::character_defense::apply_ratio;
use crate::live_items::{OwnStats, Place};
use crate::resistance_items::{item_groups, set_bonuses, Held, ItemRules};
use crate::weapon_mastery::{Inputs as MasteryInputs, THROW};

pub const WEAPONS: &str = "data/global/excel/weapons.txt";
pub const SKILLDESC: &str = "data/global/excel/skilldesc.txt";

pub const STRENGTH: u16 = 0;
pub const DEXTERITY: u16 = 2;
pub const ITEM_MAXDAMAGE_PERCENT: u16 = 17;
pub const ITEM_MINDAMAGE_PERCENT: u16 = 18;
pub const MINDAMAGE: u16 = 21;
pub const MAXDAMAGE: u16 = 22;
pub const SECONDARY_MINDAMAGE: u16 = 23;
pub const SECONDARY_MAXDAMAGE: u16 = 24;
const THROW_MINDAMAGE: u16 = 159;
const THROW_MAXDAMAGE: u16 = 160;
const THROW_STATS: [u16; 2] = [THROW_MINDAMAGE, THROW_MAXDAMAGE];
pub const DAMAGEPERCENT: u16 = 25;
pub const POISONMAXDAM: u16 = 58;
pub const ITEM_NORMALDAMAGE: u16 = 111;
pub const ITEM_MAXDAMAGE_PERLEVEL: u16 = 218;
pub const ITEM_MAXDAMAGE_PERCENT_PERLEVEL: u16 = 219;
pub const ITEM_MAXDAMAGE_BYTIME: u16 = 272;
pub const ITEM_MAXDAMAGE_PERCENT_BYTIME: u16 = 273;
pub const MASTERY_MELEE_DMG: u16 = 343;
pub const MASTERY_THROW_DMG: u16 = 346;
/// skills.txt `Attack`: the plain weapon attack.
pub const ATTACK: u16 = 0;
pub const GUIDED_ARROW: u16 = 22;
pub const MULTIPLE_SHOT: u16 = 12;
/// playerclass.txt id of the Barbarian for weapons usable in one or two hands.
const BARBARIAN: u8 = 4;

const PALADIN: u8 = 3;
const SORCERESS: u8 = 1;
pub const BLESSED_HAMMER: u16 = 112;
const TELEKINESIS: u16 = 43;
const LIGHTNING_SKILL_DAMAGE: u16 = 330;
pub(crate) const MAGIC_SKILL_DAMAGE: u16 = 357;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum ConcentrationDamage {
    Unknown,
    Inactive,
    /// The confirmed Expansion state list's layer-zero damagepercent (25), before Hammer scaling.
    ExpansionActive(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct HammerFacts {
    pub vigor_hard: Option<u8>,
    pub blessed_aim_hard: Option<u8>,
    pub concentration: ConcentrationDamage,
    /// Exact same-hero stat 357. Until current retail treatment is confirmed, only zero qualifies.
    pub magic_skill_damage_percent: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SpellDamage {
    base: [i32; 2],
    increments: [[i32; 5]; 2],
    shift: u8,
}

impl SpellDamage {
    fn read(headers: &[&str], row: &[&str], element: &str) -> Option<Self> {
        let read = |key: &str| row.get(headers.iter().position(|col| *col == key)?).copied();
        let number = |key: &str| match read(key)? {
            "" => Some(0),
            value => value.parse::<i32>().ok().filter(|n| *n >= 0),
        };
        if read("EType")? != element || !matches!(read("SrcDam")?, "" | "0")
            || !matches!(read("Kick")?, "" | "0") || !read("DmgSymPerCalc")?.is_empty()
            || ["MinDam", "MaxDam"].into_iter().any(|key| number(key) != Some(0))
        {
            return None;
        }
        let mut increments = [[0; 5]; 2];
        for (bound, steps) in ["Min", "Max"].into_iter().zip(&mut increments) {
            for (i, step) in steps.iter_mut().enumerate() {
                if number(&format!("{bound}LevDam{}", i + 1))? != 0 {
                    return None;
                }
                *step = number(&format!("E{bound}Lev{}", i + 1))?;
            }
        }
        let base = [number("EMin")?, number("EMax")?];
        let shift = read("HitShift")?.parse::<u8>().ok().filter(|s| *s <= 8)?;
        (base[0] > 0 && base[0] <= base[1]).then_some(Self { base, increments, shift })
    }

    fn scaled(self, level: SkillLevel, percentages: &[i64]) -> Option<[u32; 2]> {
        let SkillLevel::Exact(level @ 1..=255) = level else { return None };
        let ranks = [level.min(8) - 1, (level - 8).clamp(0, 8), (level - 16).clamp(0, 6),
                     (level - 22).clamp(0, 6), (level - 28).max(0)];
        let mut output = [0; 2];
        for ((value, base), increments) in output.iter_mut().zip(self.base).zip(self.increments) {
            let damage = ranks.into_iter().zip(increments).fold(i64::from(base), |sum, (count, step)| {
                sum + i64::from(count) * i64::from(step)
            });
            let mut q8 = damage << self.shift;
            for &percent in percentages {
                let scale = 100i64.checked_add(percent)?;
                if scale < 0 {
                    return None;
                }
                q8 = q8.checked_mul(scale)? / 100;
            }
            *value = u32::try_from(q8 >> 8).ok()?;
        }
        (output[0] <= output[1]).then_some(output)
    }

    fn scaled_with_synergy(self, level: SkillLevel, synergy_pct: i64, mastery_pct: i64) -> Option<[u32; 2]> {
        let SkillLevel::Exact(level @ 1..=255) = level else { return None };
        let ranks = [level.min(8) - 1, (level - 8).clamp(0, 8), (level - 16).clamp(0, 6),
                     (level - 22).clamp(0, 6), (level - 28).max(0)];
        let mut output = [0; 2];
        for (bound, ((value, base), increments)) in output.iter_mut().zip(self.base).zip(self.increments).enumerate() {
            let damage = ranks.into_iter().zip(increments).fold(i64::from(base), |sum, (count, step)| {
                sum + i64::from(count) * i64::from(step)
            });
            let mut q8 = damage << self.shift;
            // Classic elemental minimum omits synergy for a 1-point minimum with zero first increment.
            if bound == 1 || q8 > 256 || increments[0] > 0 {
                let syn_scale = 100i64.checked_add(synergy_pct)?;
                if syn_scale < 0 {
                    return None;
                }
                q8 = q8.checked_mul(syn_scale)? / 100;
            }
            let mast_scale = 100i64.checked_add(mastery_pct)?;
            if mast_scale < 0 {
                return None;
            }
            q8 = q8.checked_mul(mast_scale)? / 100;
            *value = u32::try_from(q8 >> 8).ok()?;
        }
        (output[0] <= output[1]).then_some(output)
    }
}

/// Character sheet damage for pure elemental `descdam == 5` spells.
pub(crate) fn descdam5_synergy_ids(rules: &DamageRules, skill: u16) -> Option<Vec<u16>> {
    if !descdam5_on() || rules.is_telekinesis(skill) {
        return None;
    }
    let rule = rules.descdam5_spells.get(&skill)?;
    Some(rule.synergies.iter().map(|&(id, _)| id).collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn descdam5_spell_range(
    rules: &DamageRules,
    skill: u16,
    skill_level: SkillLevel,
    hard_rank: impl Fn(u16) -> Option<u8>,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    items: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
) -> Option<Result<[u32; 2], String>> {
    if !descdam5_on() || rules.is_telekinesis(skill) {
        return None;
    }
    let rule = rules.descdam5_spells.get(&skill)?;
    let stat = rule.mastery_stat;
    if hidden.contains(&stat) || ops.stats.iter().any(|(id, op)| op.targets.contains(&stat) && hidden.contains(id)) {
        return Some(Err(format!("skill {skill}: elemental skill damage stat {stat} is not fully known")));
    }
    let mastery = match total(base, states, held, items, ops, level, stat) {
        Ok(v) => i64::from(v),
        Err(e) => return Some(Err(e)),
    };
    let mut synergy_pct = 0i64;
    for &(syn_id, pct) in &rule.synergies {
        let Some(rank) = hard_rank(syn_id) else {
            return Some(Err(format!("skill {skill}: synergy skill {syn_id} hard rank unknown")));
        };
        synergy_pct += i64::from(rank) * i64::from(pct);
    }
    Some(
        rule.damage
            .scaled_with_synergy(skill_level, synergy_pct, mastery)
            .ok_or_else(|| format!("skill {skill}: exact descdam 5 spell range unavailable")),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HammerRule {
    damage: SpellDamage,
    synergy_percent: i32,
    concentration_eighths: i32,
}

impl HammerRule {
    fn read(headers: &[&str], row: &[&str], display: &SkillDamage) -> Option<Self> {
        let read = |key: &str| row.get(headers.iter().position(|col| *col == key)?).copied();
        if display.descdam != 12 || display.ddam.iter().any(|calc| !calc.is_empty()) || display.calcs[0] != "par1"
            || read("charclass")? != "pal" || read("srvdofunc")? != "73"
            || read("EDmgSymPerCalc")? != "(skill('Vigor'.blvl)+skill('Blessed Aim'.blvl))*par8"
        {
            return None;
        }
        let damage = SpellDamage::read(headers, row, "mag")?;
        let synergy_percent = read("Param8")?.parse::<i32>().ok().filter(|value| *value >= 0)?;
        let concentration_eighths = read("Param1")?.parse::<i32>().ok().filter(|value| (0..=8).contains(value))?;
        Some(Self { damage, synergy_percent, concentration_eighths })
    }
}

/// Connected Character presentation only. Supply the same hero's hard ranks (including confirmed zero),
/// exact skill level, state 42's own stat 25 and known magic damage percent from the joined frame.
pub(crate) fn blessed_hammer_range(
    rules: &DamageRules, level: SkillLevel, class: Option<u8>, facts: HammerFacts,
) -> Result<[u32; 2], String> {
    let range = || {
        if class != Some(PALADIN) || facts.magic_skill_damage_percent != Some(0) {
            return None;
        }
        let rule = rules.hammer?;
        let (vigor, aim) = (facts.vigor_hard?, facts.blessed_aim_hard?);
        let synergy = (i64::from(vigor) + i64::from(aim)) * i64::from(rule.synergy_percent);
        let concentration = match facts.concentration {
            ConcentrationDamage::Inactive => 0,
            ConcentrationDamage::ExpansionActive(percent) if percent > 0 =>
                i64::from(percent) * i64::from(rule.concentration_eighths) / 8,
            _ => return None,
        };
        rule.damage.scaled(level, &[synergy, concentration])
    };
    range().ok_or_else(|| "Blessed Hammer: incomplete or unsupported sheet inputs".into())
}

/// Support multi-list runeword / socketed weapon enhanced damage, socketed
/// gem/rune elemental & damage property functions (`gems.txt` funcs 5/6/7/15/16/17), integer
/// ratios for weapon enhanced damage, and poison additions over their duration.
/// Kill-switch: `D2R_RUNEWORD_DAMAGE=0` disables and restores strict deferral.
pub fn runeword_damage() -> bool {
    !matches!(
        std::env::var("D2R_RUNEWORD_DAMAGE").ok().as_deref().map(str::trim),
        Some("0" | "false" | "FALSE" | "off" | "OFF")
    )
}

/// Compute Character Sheet damage for pure elemental `descdam == 5`
/// spells (Glacial Spike, Frozen Orb, Fire Ball, Ice Blast, Blizzard, Nova, Lightning, Bone Spear, etc.) from
/// installed `skills.txt` (`EMin..EMaxLev5`, `HitShift`, `EType`, `EDmgSymPerCalc`) + confirmed hard synergy ranks
/// and elemental mastery/skill damage stats (`329/330/331/357`). `D2R_DESCDAM5=0` disables.
pub fn descdam5_on() -> bool {
    !matches!(
        std::env::var("D2R_DESCDAM5").ok().as_deref().map(str::trim),
        Some("0" | "false" | "FALSE" | "off" | "OFF")
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ElementalSpellRule {
    damage: SpellDamage,
    mastery_stat: u16,
    synergies: Vec<(u16, i32)>,
}

fn parse_edmg_synergies(
    expr: &str,
    self_skill: u16,
    params: &[Option<i32>],
    charclass: &str,
    by_class_name: &HashMap<(&str, &str), u16>,
    by_name: &HashMap<&str, u16>,
) -> Option<Vec<(u16, i32)>> {
    let s = expr.trim().trim_matches('"').trim();
    if s.is_empty() {
        return Some(Vec::new());
    }
    let resolve_skill = |name: &str| -> Option<u16> {
        by_class_name
            .get(&(charclass, name))
            .copied()
            .or_else(|| by_name.get(name).copied())
    };
    let resolve_param_token = |token: &str| -> Option<i32> {
        let idx = if let Some(n) = token.strip_prefix("par") {
            n.parse::<usize>().ok()?.checked_sub(1)?
        } else if let Some(n) = token.strip_prefix("pa") {
            let n = n.parse::<usize>().ok()?;
            (10..=20).contains(&n).then_some(n - 1)?
        } else {
            return token.parse::<i32>().ok();
        };
        params.get(idx).copied().flatten()
    };
    let resolve_param = |token: &str| -> Option<i32> {
        let mut t = token.trim();
        while t.starts_with('(') && t.ends_with(')') {
            t = t[1..t.len() - 1].trim();
        }
        if let Some(rest) = t.strip_prefix("skill('") {
            let (name, field) = rest.split_once("'.")?;
            let field = field.strip_suffix(')')?;
            if resolve_skill(name) == Some(self_skill) {
                return resolve_param_token(field);
            }
            return None;
        }
        resolve_param_token(t.trim_end_matches(')'))
    };
    let parse_skill_blvl = |term: &str| -> Option<u16> {
        let mut t = term.trim();
        while t.starts_with('(') {
            t = t[1..].trim();
        }
        let inner = t.strip_prefix("skill('")?;
        let name = inner.strip_suffix("'.blvl)")
            .or_else(|| inner.trim_end_matches(')').strip_suffix("'.blvl"))?;
        resolve_skill(name)
    };
    // Form 1: `(skill('A'.blvl)+skill('B'.blvl)+...)*parN` or `...*(skill('Self'.parN))`
    if let Some((lhs, rhs)) = s.rsplit_once('*')
        && let Some(mult) = resolve_param(rhs)
    {
        let inner = lhs.trim();
        let inner = inner.strip_prefix('(').and_then(|x| x.strip_suffix(')')).unwrap_or(inner);
        if !inner.contains('*') {
            let mut out = Vec::new();
            for part in inner.split('+') {
                out.push((parse_skill_blvl(part)?, mult));
            }
            return (!out.is_empty()).then_some(out);
        }
    }
    // Form 2: sum of `skill('A'.blvl)*parN` terms
    let stripped = s.trim_start_matches('(').trim_end_matches(')');
    let mut out = Vec::new();
    for part in stripped.split('+') {
        let (lhs, rhs) = part.split_once('*')?;
        out.push((parse_skill_blvl(lhs)?, resolve_param(rhs)?));
    }
    (!out.is_empty()).then_some(out)
}

/// Elemental adds (min, max, mastery): fire, lightning, cold, magic (installed itemstatcost.txt ids).
const ELEMENTS: [(u16, u16, u16); 4] = [(48, 49, 329), (50, 51, 330), (54, 55, 331), (52, 53, 357)];
const POISONMINDAM: u16 = 57;
const POISONLENGTH: u16 = 59;
const POISON_COUNT: u16 = 326;
const PASSIVE_POIS_MASTERY: u16 = 332;

/// The damage stats read per item list (module note); the op stats among them are evaluated here, not by the
/// shared reducer (which leaves op 4 / 5 / 13 unevaluated).
const LOCAL: [u16; 10] = [
    ITEM_MAXDAMAGE_PERCENT,
    ITEM_MINDAMAGE_PERCENT,
    MINDAMAGE,
    MAXDAMAGE,
    SECONDARY_MINDAMAGE,
    SECONDARY_MAXDAMAGE,
    ITEM_MAXDAMAGE_PERLEVEL,
    ITEM_MAXDAMAGE_PERCENT_PERLEVEL,
    ITEM_MAXDAMAGE_BYTIME,
    ITEM_MAXDAMAGE_PERCENT_BYTIME,
];

/// Body locations of the two arms (right, left); the weapon switch (11, 12) never merges.
const ARMS: [u8; 2] = [4, 5];

/// The weapons.txt columns of one row that the damage reads (an empty cell is 0).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeaponRow {
    pub min: i32,
    pub max: i32,
    pub two_min: i32,
    pub two_max: i32,
    pub throw_damage: Option<[i32; 2]>,
    pub str_bonus: i32,
    pub dex_bonus: i32,
    pub two_handed: bool,
    pub one_or_two: bool,
}

/// The skills.txt and skilldesc.txt columns of one skill that its damage display reads (module note).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillDamage {
    /// skilldesc.txt `descdam`.
    pub descdam: i32,
    /// skilldesc.txt `ddam calc1` (percent bonus) and `ddam calc2` (flat bonus).
    pub ddam: [String; 2],
    /// skills.txt `calc1` ..= `calc4` (`clc1` ..= `clc4`).
    pub calcs: [String; 4],
    /// skills.txt `Param1` ..: an empty cell is 0, a cell that is not a number is `None`.
    pub params: Vec<Option<i32>>,
    /// skills.txt `SrcDam` (0 reads as 128). `None` indicates a nonnumeric value.
    pub src_dam: Option<i32>,
    /// skills.txt `EType` is set (a damage conversion).
    pub conversion: bool,
    /// skills.txt `Kick`.
    pub kick: bool,
    /// skills.txt `itypea1` ..= `itypea3` and `etypea1` / `etypea2` (blank cells left out).
    pub itypes: Vec<String>,
    pub etypes: Vec<String>,
    /// An `itypeb*` / `etypeb*` cell is set (the other hand's types).
    pub other_hand: bool,
}

/// The table facts of the damage, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DamageRules {
    /// weapons.txt rows by lowercase `code`, as `ItemCode` holds it.
    pub weapons: HashMap<String, WeaponRow>,
    /// Strength and dexterity minimums (`MinAccr`, `ValShift`) when `fMin` is set.
    pub str_min: Option<(i32, u8)>,
    pub dex_min: Option<(i32, u8)>,
    /// skills.txt rows with a skilldesc.txt row, by `*Id` ([`DamageRules::add_skills`]); empty: only Attack.
    pub skills: HashMap<u16, SkillDamage>,
    hammer: Option<HammerRule>,
    telekinesis: Option<SpellDamage>,
    telekinesis_row: bool,
    descdam5_spells: HashMap<u16, ElementalSpellRule>,
}

fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

impl DamageRules {
    /// Whether id 43 is still the Sorceress Telekinesis row in the tables read.
    fn is_telekinesis(&self, skill: u16) -> bool {
        skill == TELEKINESIS && self.telekinesis_row
    }

    /// Columns by name: itemstatcost.txt `*ID`, `fMin`, `MinAccr`, `ValShift`; weapons.txt `code`, `mindam`,
    /// `maxdam`, `2handmindam`, `2handmaxdam`, `StrBonus`, `DexBonus`, `2handed`, `1or2handed`. An empty number cell
    /// reads as 0, as the game's table loader does; an `Expansion` separator row is not a record.
    pub fn parse(itemstatcost: &str, weapons_txt: &str) -> Result<Self, String> {
        let (h, r) = rows(itemstatcost);
        let c = |n: &str| h.iter().position(|x| x.eq_ignore_ascii_case(n));
        let (id, fmin, accr, shift) = (c("*ID"), c("fMin"), c("MinAccr"), c("ValShift"));
        fn cell<'a>(row: &[&'a str], col: Option<usize>) -> &'a str {
            col.and_then(|i| row.get(i).copied()).unwrap_or("")
        }
        let min_of = |stat: u16| {
            r.iter().find(|row| cell(row, id).parse::<u16>().ok() == Some(stat)).and_then(|row| {
                (cell(row, fmin) == "1").then(|| (cell(row, accr).parse::<i32>().unwrap_or(0), cell(row, shift).parse::<u8>().unwrap_or(0)))
            })
        };
        let (str_min, dex_min) = (min_of(STRENGTH), min_of(DEXTERITY));
        let (h, r) = rows(weapons_txt);
        let col = |n: &str| h.iter().position(|c| *c == n).ok_or_else(|| format!("weapons.txt has no `{n}` column"));
        let code = col("code")?;
        let nums = [col("mindam")?, col("maxdam")?, col("2handmindam")?, col("2handmaxdam")?, col("StrBonus")?, col("DexBonus")?];
        let (two, one_or_two) = (col("2handed")?, col("1or2handed")?);
        let mut weapons = HashMap::new();
        for row in r.iter().filter(|row| row.first().copied() != Some("Expansion")) {
            let text = |c: usize| row.get(c).copied().unwrap_or("");
            let num = |c: usize| match text(c) {
                "" => Ok(0),
                v => v.parse::<i32>().map_err(|_| format!("weapons.txt `{}`: `{v}` is not a number", text(code))),
            };
            let n = nums.iter().map(|&c| num(c)).collect::<Result<Vec<i32>, String>>()?;
            let [min, max, two_min, two_max, str_bonus, dex_bonus] = [n[0], n[1], n[2], n[3], n[4], n[5]];
            let throw_damage = (|| {
                let min = num(col("minmisdam").ok()?).ok()?;
                let max = num(col("maxmisdam").ok()?).ok()?;
                (min > 0 && max > min).then_some([min, max])
            })();
            let w = WeaponRow { min, max, two_min, two_max, throw_damage, str_bonus, dex_bonus, two_handed: num(two)? != 0, one_or_two: num(one_or_two)? != 0 };
            weapons.entry(text(code).to_ascii_lowercase()).or_insert(w);
        }
        Ok(DamageRules { weapons, str_min, dex_min, ..Default::default() })
    }

    /// Reads the skill display columns by name: skilldesc.txt `skilldesc`, `descdam`, `ddam calc1`, `ddam calc2`;
    /// skills.txt `*Id`, `skilldesc`, `SrcDam`, `EType`, `Kick`, `calc1` ..= `calc4`, `Param1` .., and the
    /// `itypea*` / `etypea*` / `itypeb*` / `etypeb*` columns that exist. The first row of an id or a name counts.
    /// On an error nothing is added (Attack stays known).
    pub fn add_skills(&mut self, skills_txt: &str, skilldesc_txt: &str) -> Result<(), String> {
        let (h, r) = rows(skilldesc_txt);
        let col = |n: &str| h.iter().position(|c| *c == n).ok_or_else(|| format!("skilldesc.txt has no `{n}` column"));
        let (name, descdam, c1, c2) = (col("skilldesc")?, col("descdam")?, col("ddam calc1")?, col("ddam calc2")?);
        let mut desc: HashMap<&str, (i32, [String; 2])> = HashMap::new();
        for row in &r {
            let text = |c: usize| row.get(c).copied().unwrap_or("");
            desc.entry(text(name)).or_insert((text(descdam).parse().unwrap_or(0), [text(c1).to_owned(), text(c2).to_owned()]));
        }
        let (h, r) = rows(skills_txt);
        let col = |n: &str| h.iter().position(|c| *c == n).ok_or_else(|| format!("skills.txt has no `{n}` column"));
        let (id, sd, src, etype, kick) = (col("*Id")?, col("skilldesc")?, col("SrcDam")?, col("EType")?, col("Kick")?);
        let calcs = [col("calc1")?, col("calc2")?, col("calc3")?, col("calc4")?];
        let params: Vec<usize> = (1..).map_while(|n| h.iter().position(|c| *c == format!("Param{n}"))).collect();
        let named = |names: &[&str]| names.iter().filter_map(|n| h.iter().position(|c| c == n)).collect::<Vec<usize>>();
        let (ia, ea) = (named(&["itypea1", "itypea2", "itypea3"][..]), named(&["etypea1", "etypea2"][..]));
        let ib = named(&["itypeb1", "itypeb2", "itypeb3", "etypeb1", "etypeb2"][..]);
        let mut skills = HashMap::new();
        let mut hammer = None;
        let mut telekinesis = None;
        let mut telekinesis_row = false;
        let mut descdam5_spells = HashMap::new();
        let skill_name_col = h.iter().position(|c| *c == "skill");
        let charclass_col = h.iter().position(|c| *c == "charclass");
        let edmg_sym_col = h.iter().position(|c| *c == "EDmgSymPerCalc");
        let mut by_class_name: HashMap<(&str, &str), u16> = HashMap::new();
        let mut by_name: HashMap<&str, u16> = HashMap::new();
        if let Some(nc) = skill_name_col {
            for row in &r {
                let text = |c: usize| row.get(c).copied().unwrap_or("");
                if let Ok(sid) = text(id).parse::<u16>() {
                    let sname = text(nc);
                    if !sname.is_empty() {
                        let cc = charclass_col.map(text).unwrap_or("");
                        by_class_name.entry((cc, sname)).or_insert(sid);
                        by_name.entry(sname).or_insert(sid);
                    }
                }
            }
        }
        for row in &r {
            let text = |c: usize| row.get(c).copied().unwrap_or("");
            let Ok(skill) = text(id).parse::<u16>() else { continue };
            let Some((descdam, ddam)) = desc.get(text(sd)) else { continue };
            let num = |c: usize| match text(c) {
                "" => Some(0),
                v => v.parse::<i32>().ok(),
            };
            let codes = |cols: &[usize]| cols.iter().map(|&c| text(c)).filter(|t| !t.is_empty()).map(str::to_owned).collect::<Vec<String>>();
            let entry = SkillDamage {
                descdam: *descdam,
                ddam: ddam.clone(),
                calcs: calcs.map(|c| text(c).to_owned()),
                params: params.iter().map(|&c| num(c)).collect(),
                src_dam: num(src).map(|v| if v == 0 { 128 } else { v }),
                conversion: !text(etype).is_empty(),
                kick: !matches!(text(kick), "" | "0"),
                itypes: codes(&ia[..]),
                etypes: codes(&ea[..]),
                other_hand: !codes(&ib[..]).is_empty(),
            };
            if let std::collections::hash_map::Entry::Vacant(slot) = skills.entry(skill) {
                if skill == TELEKINESIS {
                    let value = |key| h.iter().position(|col| *col == key).map(text);
                    telekinesis_row = value("charclass") == Some("sor") && value("srvdofunc") == Some("21");
                }
                match skill {
                    BLESSED_HAMMER => hammer = HammerRule::read(&h, row, &entry),
                    TELEKINESIS if entry.descdam == 5 && entry.ddam.iter().all(String::is_empty) => {
                        let value = |key| h.iter().position(|col| *col == key).map(text);
                        if value("EDmgSymPerCalc") == Some("") && value("charclass") == Some("sor")
                            && value("srvdofunc") == Some("21")
                        {
                            telekinesis = SpellDamage::read(&h, row, "ltng");
                        }
                    }
                    _ => {}
                }
                if entry.descdam == 5 && entry.ddam.iter().all(String::is_empty) {
                    let elem = text(etype);
                    let mastery_stat = match elem {
                        "fire" => Some(329u16),
                        "ltng" => Some(330u16),
                        "cold" => Some(331u16),
                        "mag" => Some(357u16),
                        _ => None,
                    };
                    if let Some(mastery_stat) = mastery_stat
                        && let Some(damage) = SpellDamage::read(&h, row, elem)
                    {
                        let sym_expr = edmg_sym_col.map(text).unwrap_or("");
                        let cc = charclass_col.map(text).unwrap_or("");
                        if let Some(synergies) = parse_edmg_synergies(
                            sym_expr,
                            skill,
                            &entry.params,
                            cc,
                            &by_class_name,
                            &by_name,
                        ) {
                            descdam5_spells.insert(skill, ElementalSpellRule { damage, mastery_stat, synergies });
                        }
                    }
                }
                slot.insert(entry);
            }
        }
        self.skills = skills;
        self.hammer = hammer;
        self.telekinesis = telekinesis;
        self.telekinesis_row = telekinesis_row;
        self.descdam5_spells = descdam5_spells;
        Ok(())
    }
}

/// A skill calc in the forms read here (module note): terms joined by `+`, each an integer, `lvl`, `parN`, `lnXY`
/// (`parX + (lvl - 1) * parY`) or `clcN` (skills.txt `calcN` in the same forms); an empty calc is 0. Any other form
/// (synergies `skill('…'.blvl)`, `min`, `dmXY`, conditionals, `-`, `*`, `/`) is not ported.
pub fn evaluate(formula: &str, skill: &SkillDamage, lvl: i32) -> Result<i32, String> {
    fn eval(f: &str, s: &SkillDamage, lvl: i32, depth: u8) -> Result<i32, String> {
        let f = f.trim();
        if f.is_empty() {
            return Ok(0);
        }
        let not_ported = |t: &str| format!("skill calc `{f}`: term `{t}` not ported");
        let par = |t: &str, n: &str| -> Result<i64, String> {
            let i = n.parse::<usize>().ok().filter(|&i| i >= 1).ok_or_else(|| not_ported(t))?;
            s.params.get(i - 1).copied().flatten().map(i64::from).ok_or_else(|| format!("skill calc `{f}`: Param{i} not read"))
        };
        let mut total = 0i64;
        for term in f.split('+') {
            let t = term.trim();
            let value = if let Ok(v) = t.parse::<i32>() {
                i64::from(v)
            } else if t == "lvl" {
                i64::from(lvl)
            } else if let Some(n) = t.strip_prefix("par") {
                par(t, n)?
            } else if let Some(xy) = t.strip_prefix("ln").filter(|xy| xy.len() == 2 && xy.bytes().all(|b| b.is_ascii_digit())) {
                let (x, y) = xy.split_at(1);
                par(t, x)? + i64::from(lvl - 1) * par(t, y)?
            } else if let Some(n) = t.strip_prefix("clc") {
                let i = n.parse::<usize>().ok().filter(|i| (1..=4).contains(i)).ok_or_else(|| not_ported(t))?;
                if depth >= 4 {
                    return Err(format!("skill calc `{f}`: clc nesting too deep"));
                }
                i64::from(eval(&s.calcs[i - 1], s, lvl, depth + 1)?)
            } else {
                return Err(not_ported(t));
            };
            total += value;
        }
        i32::try_from(total).map_err(|_| format!("skill calc `{f}`: out of range"))
    }
    eval(formula, skill, lvl, 0)
}

/// The skill's terms on the sheet (module note): its damage percent, its flat damage and, for a `descdam` 7 skill,
/// its row (for the weapon types).
fn skill_terms(
    rules: &DamageRules,
    skill: u16,
    skill_level: SkillLevel,
    multiple_shot_hard_rank: Option<u8>,
) -> Result<(i32, i32, Option<&SkillDamage>), String> {
    match skill_level {
        SkillLevel::Exact(l) if l <= 0 => return Err("skill level 0: the sheet's no-damage display is UNRESOLVED".into()),
        SkillLevel::Unknown => return Err("skill level unknown".into()),
        _ => {}
    }
    if skill == ATTACK {
        return Ok((0, 0, None));
    }
    let s = rules.skills.get(&skill).ok_or_else(|| format!("skill {skill}: no skills.txt / skilldesc.txt damage columns"))?;
    if skill == THROW {
        if s.descdam == 3 && s.ddam.iter().all(String::is_empty)
            && s.src_dam == Some(128) && !s.conversion && !s.kick
            && !s.other_hand && s.itypes == ["thro"] && s.etypes.is_empty()
        {
            return Ok((0, 0, Some(s)));
        }
        return Err("Throw: unsupported skill description row".into());
    }
    if s.descdam != 7 {
        return Err(format!("skill {skill}: descdam {} handler not ported", s.descdam));
    }
    if s.src_dam != Some(128) {
        return Err(format!("skill {skill}: SrcDam {:?} on the sheet is UNRESOLVED", s.src_dam));
    }
    if s.conversion {
        return Err(format!("skill {skill}: EType conversion not ported"));
    }
    if s.kick {
        return Err(format!("skill {skill}: a kick (its own damage rule) not ported"));
    }
    if s.other_hand {
        return Err(format!("skill {skill}: itypeb / etypeb (the other hand's types) not ported"));
    }
    if s.itypes.is_empty() {
        return Err(format!("skill {skill}: no itypea (shapeshift form skills): its weapon rule is UNRESOLVED"));
    }
    let SkillLevel::Exact(lvl) = skill_level else {
        return Err(format!("skill {skill}: its calc needs the exact level (bonus not current)"));
    };
    let pct = if skill == GUIDED_ARROW {
        const FORMULA: &str = "ln34 + (skill('Multiple Shot'.blvl)*par8)";
        if s.ddam[0] != FORMULA || s.calcs[0] != FORMULA || !s.ddam[1].is_empty() || s.itypes != ["miss"] {
            return Err("Guided Arrow: unrecognized installed damage row".into());
        }
        let hard = multiple_shot_hard_rank.ok_or("Guided Arrow: Multiple Shot hard rank unknown")?;
        let base = evaluate("ln34", s, lvl)?;
        let per_point = evaluate("par8", s, lvl)?;
        base.checked_add(per_point.checked_mul(i32::from(hard)).ok_or("Guided Arrow: synergy out of range")?)
            .ok_or("Guided Arrow: damage percentage out of range")?
    } else {
        evaluate(&s.ddam[0], s, lvl)?
    };
    Ok((pct, evaluate(&s.ddam[1], s, lvl)?, Some(s)))
}

/// Reject an ambiguous op 13 percentage when integer and floating-point calculations disagree.
pub fn local_percentage(base: i32, pct: i32) -> Result<i32, String> {
    if pct == 0 {
        return Ok(0);
    }
    let int = apply_ratio(base, pct, 100);
    let float = (f64::from(base) * (f64::from(pct) / 100.0)) as i32;
    if int == float {
        Ok(int)
    } else {
        Err(format!("enhanced damage {pct} % of {base}: integer and floating-point rounding disagree ({int} / {float})"))
    }
}

fn is_arm(h: &Held) -> bool {
    matches!(h.place, Place::Equipped(slot) if ARMS.contains(&slot))
}

fn is_weapon(h: &Held) -> Result<bool, String> {
    h.types.map(|t| t.weapon).ok_or_else(|| format!("item {}: item type unknown (weapon?)", h.id))
}

/// The sum of `stat` in one list of values; a nonzero param leaves it undefined.
fn sum(values: &[StatValue], stat: u16) -> Result<i32, String> {
    let mut total = 0i64;
    for v in values.iter().filter(|v| v.stat == stat) {
        if v.param != 0 {
            return Err(format!("stat {stat} with param {}", v.param));
        }
        total += i64::from(v.value);
    }
    i32::try_from(total).map_err(|_| format!("stat {stat} out of range"))
}

/// Throw uses only confirmed throw-specific flat stats. Conversion and per-list fallback for melee-only
/// stats remain unresolved.
fn throw_flat(values: &[StatValue]) -> Result<[i32; 2], String> {
    let output = [sum(values, THROW_MINDAMAGE)?, sum(values, THROW_MAXDAMAGE)?];
    if (output[0] == 0 && sum(values, MINDAMAGE)? != 0)
        || (output[1] == 0 && sum(values, MAXDAMAGE)? != 0)
    {
        return Err("Throw: flat melee damage without a confirmed throwing stat".into());
    }
    Ok(output)
}

/// How many lists of the weapon and its socket fillers carry its enhanced damage (17 / 18).
fn ed_lists(weapon: &Held, held: &[Held]) -> Result<usize, String> {
    let mut count = 0;
    let fillers = held.iter().filter(|c| c.place == Place::Socket { parent: weapon.id });
    for h in std::iter::once(weapon).chain(fillers) {
        match h.tail.own_stats() {
            OwnStats::Lists(stats) => {
                count += stats.lists.iter().filter(|l| l.stats.iter().any(|s| matches!(s.id, ITEM_MAXDAMAGE_PERCENT | ITEM_MINDAMAGE_PERCENT))).count();
            }
            OwnStats::Nothing => {}
            _ => return Err(format!("item {}: stat lists unknown", h.id)),
        }
    }
    Ok(count)
}

/// `(level * value) >> 3` of item_maxdamage_perlevel (op 4, param 3, base level).
fn per_level(value: i32, level: Option<i32>) -> Result<i32, String> {
    if value == 0 {
        return Ok(0);
    }
    let level = level.ok_or("item_maxdamage_perlevel needs the character level")?;
    Ok(if level > 0 { (level * value) >> 3 } else { 0 })
}

fn at_least(value: i32, min: Option<(i32, u8)>) -> i32 {
    match min {
        Some((m, shift)) if value != 0 && value < m => m << shift,
        _ => value,
    }
}

/// The sheet damage range (min, max) of `skill` (module note). `class`: playerclass.txt id; `is_type(item id,
/// itemtypes.txt code)`: whether a held item is of that type (`None`: not known).
#[allow(clippy::too_many_arguments)]
pub fn damage_range(
    mastery: Option<&MasteryInputs<'_>>,
    rules: &DamageRules,
    skill: u16,
    skill_level: SkillLevel,
    multiple_shot_hard_rank: Option<u8>,
    class: Option<u8>,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    items: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
    is_type: &dyn Fn(u32, &str) -> Option<bool>,
) -> Result<[u32; 2], String> {
    if rules.is_telekinesis(skill) {
        let stat = LIGHTNING_SKILL_DAMAGE;
        let spell = rules.telekinesis.filter(|_| class == Some(SORCERESS)).ok_or("Telekinesis: unsupported skill data or class")?;
        if hidden.contains(&stat) || ops.stats.iter().any(|(id, op)| op.targets.contains(&stat) && hidden.contains(id)) {
            return Err("Telekinesis: lightning skill damage is not fully known".into());
        }
        let percent = total(base, states, held, items, ops, level, stat)?;
        return spell.scaled(skill_level, &[i64::from(percent)]).ok_or_else(|| "Telekinesis: exact spell range unavailable".into());
    }
    let (skill_pct, skill_flat, skill_row) = skill_terms(rules, skill, skill_level, multiple_shot_hard_rank)?;
    let throwing = skill == THROW;
    let local_stat = |id| LOCAL.contains(&id) || (throwing && THROW_STATS.contains(&id));
    let groups = item_groups(held, items, level, &local_stat, &|h: &Held| is_arm(h))?;
    let mut weapon: Option<(&Held, &[StatValue])> = None;
    let mut has_secondary_weapon = false;
    let mut others: Vec<&[StatValue]> = Vec::new();
    for (h, v) in &groups {
        if is_arm(h) && is_weapon(h)? {
            if h.secondary_weapon {
                if has_secondary_weapon {
                    return Err("two secondary arm weapons".into());
                }
                has_secondary_weapon = true;
                continue;
            }
            if weapon.replace((*h, v.as_slice())).is_some() {
                return Err("two arm weapons: primary hand not selected".into());
            }
        } else {
            others.push(v.as_slice());
        }
    }
    let mut arm_weapons = 0;
    for h in held.iter().filter(|h| is_arm(h)) {
        arm_weapons += usize::from(is_weapon(h)?);
    }
    if arm_weapons != usize::from(weapon.is_some()) + usize::from(has_secondary_weapon) {
        return Err("an arm weapon that does not merge (broken, requirements, unidentified): its use is not ported".into());
    }
    if throwing && has_secondary_weapon {
        return Err("Throw: dual-wield throwing hand is unconfirmed".into());
    }
    if let Some(s) = skill_row {
        // skills.txt `itypea*` / `etypea*`: the item types the skill can be used with (module note).
        let (h, _) = weapon.ok_or_else(|| format!("skill {skill} without a weapon: its sheet value is UNRESOLVED"))?;
        let fits = |code: &str| is_type(h.id, code).ok_or_else(|| format!("item {}: item type `{code}` not known", h.id));
        let (mut included, mut excluded) = (false, false);
        for code in &s.itypes {
            included |= fits(code)?;
        }
        for code in &s.etypes {
            excluded |= fits(code)?;
        }
        if !included || excluded {
            return Err(format!("skill {skill}: the weapon is not of its item types (an unusable skill's sheet value is UNRESOLVED)"));
        }
    }
    if throwing && !weapon.is_some_and(|(weapon, _)| mastery.is_some_and(|m| m.is_throw(skill, weapon))) {
        return Err("Throw: the ordinary throwing weapon and hand are unconfirmed".into());
    }
    if throwing && weapon.is_some_and(|(weapon, _)| {
        matches!(weapon.quality, None | Some(ItemQuality::Inferior | ItemQuality::Other(_)))
    }) {
        return Err("Throw: unsupported weapon base quality".into());
    }
    let row = match weapon {
        Some((h, _)) => {
            let code = h.code.ok_or_else(|| format!("item {}: no code", h.id))?;
            Some(*rules.weapons.get(code).ok_or_else(|| format!("weapon `{code}`: no weapons.txt row"))?)
        }
        None => None,
    };
    let two = if has_secondary_weapon {
        false
    } else {
        match row {
            Some(r) if r.two_handed => true,
            Some(r) if r.one_or_two => class.ok_or("1or2handed weapon: class unknown")? == BARBARIAN,
            _ => false,
        }
    };
    // Hidden passive inputs (nosend states, masteries) make the value unknown.
    let mut inputs = vec![STRENGTH, DEXTERITY, DAMAGEPERCENT, ITEM_NORMALDAMAGE, POISONMINDAM, POISONMAXDAM, POISONLENGTH, POISON_COUNT];
    inputs.extend(LOCAL);
    if throwing {
        inputs.extend(THROW_STATS);
    }
    inputs.extend(ELEMENTS.iter().flat_map(|e| [e.0, e.1]));
    if weapon.is_some() {
        inputs.extend([MASTERY_MELEE_DMG, MASTERY_THROW_DMG]);
    }
    let op_sources: Vec<u16> = ops.stats.iter().filter(|(_, o)| o.targets.iter().any(|t| inputs.contains(t))).map(|(&id, _)| id).collect();
    if let Some(stat) = inputs.iter().chain(&op_sources).find(|s| hidden.contains(*s)) {
        return Err(format!("stat {stat} is a hidden passive (nosend state; weapon masteries)"));
    }
    let total = |stat: u16| total(base, states, held, items, ops, level, stat);
    let mastery_pct = match weapon {
        Some((weapon, _)) => mastery_bonus(
            mastery, skill, weapon, [MASTERY_MELEE_DMG, MASTERY_THROW_DMG], base, states, held, items, ops, level,
        )?,
        None => 0,
    };
    // The unit's 17, 18, 21..24 (module note): base and states, the other lists, the weapon's own values.
    let mut unit = [0i32; 6];
    let mut thrown = [0i32; 2];
    let sets = set_bonuses(held, items, &local_stat)?;
    // With op 1 rows the percentages of the unit scale its summed damage.
    let scales_total = |stat: u16| ops.stats.get(&stat).is_some_and(|op| op.op == 1);
    for v in [base, states, &sets] {
        for (slot, stat) in unit.iter_mut().zip(&LOCAL[..6]) {
            *slot += sum(v, *stat)?;
        }
        if throwing {
            let ft = throw_flat(v)?;
            thrown[0] += ft[0];
            thrown[1] += ft[1];
        }
        for stat in LOCAL[6..].iter().filter(|_| !std::ptr::eq(v, sets.as_slice())) {
            if sum(v, *stat)? != 0 {
                return Err(format!("stat {stat} outside an item list: not evaluated"));
            }
        }
    }
    for v in &others {
        let get = |stat: u16| sum(v, stat);
        for stat in [ITEM_MAXDAMAGE_PERCENT_PERLEVEL, ITEM_MAXDAMAGE_BYTIME, ITEM_MAXDAMAGE_PERCENT_BYTIME] {
            if get(stat)? != 0 {
                return Err(format!("stat {stat}: op 5 / 6 / 7 not evaluated"));
            }
        }
        let [mut d17, mut d18, d21, d22, d23, d24] = [get(17)?, get(18)?, get(21)?, get(22)?, get(23)?, get(24)?];
        // An item with damage of its own keeps its percentage to itself.
        if scales_total(17) && [d22, d24, get(160)?].iter().any(|v| *v != 0) {
            d17 = 0;
        }
        if scales_total(18) && [d21, d23, get(159)?].iter().any(|v| *v != 0) {
            d18 = 0;
        }
        if two && ((d21 != 0) != (d23 != 0) || (d22 != 0) != (d24 != 0)) {
            return Err("a non-weapon list with one-hand damage only: the per-list secondary fallback is not evaluated".into());
        }
        let extra = per_level(get(ITEM_MAXDAMAGE_PERLEVEL)?, level)?;
        if throwing {
            let ft = throw_flat(v)?;
            thrown[0] += ft[0];
            thrown[1] += ft[1] + extra;
        }
        let (d23, d24) = (if d23 == 0 { d21 } else { d23 }, if d24 == 0 { d22 } else { d24 });
        for (slot, add) in unit.iter_mut().zip([d17, d18, d21, d22 + extra, d23, d24 + extra]) {
            *slot += add;
        }
    }
    if let (Some((h, v)), Some(r)) = (weapon, row) {
        let get = |stat: u16| sum(v, stat);
        for stat in [ITEM_MAXDAMAGE_PERCENT_PERLEVEL, ITEM_MAXDAMAGE_BYTIME, ITEM_MAXDAMAGE_PERCENT_BYTIME] {
            if get(stat)? != 0 {
                return Err(format!("weapon stat {stat}: op 5 / 6 / 7 not evaluated"));
            }
        }
        let runeword = runeword_damage();
        let (ed_max, ed_min) = (get(ITEM_MAXDAMAGE_PERCENT)?, get(ITEM_MINDAMAGE_PERCENT)?);
        if !runeword && (ed_max != 0 || ed_min != 0) && ed_lists(h, held)? > 1 {
            return Err("weapon enhanced damage from more than one list: per-list rounding not ported".into());
        }
        let ethereal = h.flags.is_some_and(|f| f.has(ItemFlags::ETHEREAL));
        let extra = per_level(get(ITEM_MAXDAMAGE_PERLEVEL)?, level)?;
        let (w21, w22) = (get(MINDAMAGE)?, get(MAXDAMAGE)?);
        let local = |stat: u16, base: i32, flat: i32, fallback: bool, fallback_flat: i32, is_max: bool| -> Result<i32, String> {
            let base = if ethereal { 3 * base / 2 } else { base };
            let flat = if flat == 0 && fallback { fallback_flat } else { flat };
            let mut value = base + flat;
            if base != 0 {
                let ed = if is_max { ed_max } else { ed_min };
                value += if runeword {
                    apply_ratio(base, ed, 100)
                } else {
                    local_percentage(base, ed).map_err(|e| format!("stat {stat}: {e}"))?
                };
            }
            Ok(if is_max { value + extra } else { value })
        };
        if throwing {
            let [min, max] = r.throw_damage.ok_or("Throw: weapon has no installed throwing damage")?;
            let [flat_min, flat_max] = throw_flat(v)?;
            thrown[0] += local(THROW_MINDAMAGE, min, flat_min, false, 0, false)?;
            thrown[1] += local(THROW_MAXDAMAGE, max, flat_max, false, 0, true)?;
        } else {
            unit[2] += local(MINDAMAGE, r.min, w21, false, 0, false)?;
            unit[3] += local(MAXDAMAGE, r.max, w22, false, 0, true)?;
            unit[4] += local(SECONDARY_MINDAMAGE, r.two_min, get(SECONDARY_MINDAMAGE)?, r.two_min != 0 || r.min == 0, w21, false)?;
            unit[5] += local(SECONDARY_MAXDAMAGE, r.two_max, get(SECONDARY_MAXDAMAGE)?, r.two_max != 0 || r.max == 0, w22, true)?;
        }
    }
    for (percent, stat, [one, two], throw) in [(0, 17, [3, 5], 1), (1, 18, [2, 4], 0)] {
        if scales_total(stat) && (unit[one] != 0 || unit[two] != 0) {
            for slot in [one, two] {
                unit[slot] += apply_ratio(unit[slot], unit[percent], 100);
            }
            thrown[throw] += apply_ratio(thrown[throw], unit[percent], 100);
            unit[percent] = 0;
        }
    }
    let [u17, u18, u21, u22, u23, u24] = unit;
    let strength = at_least(total(STRENGTH)?, rules.str_min);
    let dexterity = at_least(total(DEXTERITY)?, rules.dex_min);
    // The skill damage percent (`ddam calc1`; Attack: none) joins the unit's (module note).
    let mut pct = mastery_pct + skill_pct + total(DAMAGEPERCENT)?;
    let (min, max) = match row {
        Some(r) => {
            if r.str_bonus != 0 {
                pct += r.str_bonus * strength / 100;
            }
            if r.dex_bonus != 0 {
                pct += r.dex_bonus * dexterity / 100;
            }
            if throwing {
                (thrown[0] << 8, thrown[1] << 8)
            } else if two {
                (u23 << 8, u24 << 8)
            } else {
                (u21 << 8, u22 << 8)
            }
        }
        None => {
            pct += strength;
            (u21.max(1) << 8, u22.max(2) << 8)
        }
    };
    let normal = total(ITEM_NORMALDAMAGE)? << 8;
    if throwing && (normal != 0 || min <= 0 || max <= min || pct < -90) {
        return Err("Throw: unsupported flat damage, bounds, or damage penalty".into());
    }
    let mut lo = normal + min;
    let mut hi = normal + max;
    if lo < 1 {
        lo = 256;
    }
    if hi <= lo {
        hi = lo + 256;
    }
    let pct = pct.max(-90);
    if hi > 0 {
        lo += apply_ratio(lo, pct + u18, 100);
        hi += apply_ratio(hi, pct + u17, 100);
    }
    // The flat skill damage (`ddam calc2`) after the percentage, at least 0; srcdam 128 leaves it as it is.
    let flat = skill_flat << 8;
    let (mut lo, mut hi) = ((lo + flat).max(0) >> 8, (hi + flat).max(0) >> 8);
    for (min_stat, max_stat, mastery) in ELEMENTS {
        let max256 = total(max_stat)? << 8;
        if max256 < 8 {
            continue;
        }
        if hidden.contains(&mastery) {
            return Err(format!("stat {mastery}: elemental mastery is a hidden passive"));
        }
        let m = total(mastery)?;
        let min256 = total(min_stat)? << 8;
        lo += (min256 + apply_ratio(min256, m, 100)).max(0) >> 8;
        hi += (max256 + apply_ratio(max256, m, 100)).max(0) >> 8;
    }
    let poison_max = total(POISONMAXDAM)?;
    if poison_max > 0 {
        if !runeword_damage() {
            return Err("poison adds over their duration: not ported".into());
        }
        let poison_len = total(POISONLENGTH)?;
        if poison_len <= 0 {
            return Err("poison adds without duration".into());
        }
        if hidden.contains(&PASSIVE_POIS_MASTERY) {
            return Err(format!("stat {PASSIVE_POIS_MASTERY}: poison mastery is a hidden passive"));
        }
        let poison_min = total(POISONMINDAM)?;
        let m = total(PASSIVE_POIS_MASTERY)?;
        let mut poison_count = total(POISON_COUNT)?;
        if poison_count <= 0 {
            let mut count = 0i32;
            let sets = set_bonuses(held, items, &|id| id == POISONMAXDAM)?;
            for layer in [base, states, &sets] {
                if sum(layer, POISONMAXDAM).unwrap_or(0) > 0 {
                    count += 1;
                }
            }
            if set_bonuses(held, items, &|id| id == POISONMAXDAM).is_ok_and(|v| sum(&v, POISONMAXDAM).unwrap_or(0) > 0) {
                count += 1;
            }
            if let Ok(pgroups) = item_groups(held, items, level, &|id| id == POISONMAXDAM, &|_| false) {
                for (_, vals) in pgroups {
                    if sum(&vals, POISONMAXDAM).unwrap_or(0) > 0 {
                        count += 1;
                    }
                }
            }
            poison_count = count.max(1);
        }
        let avg_len = i64::from(poison_len / poison_count.max(1));
        let p_lo = ((i64::from(poison_min) + i64::from(apply_ratio(poison_min, m, 100))) * avg_len) >> 8;
        let p_hi = ((i64::from(poison_max) + i64::from(apply_ratio(poison_max, m, 100))) * avg_len) >> 8;
        lo += p_lo.max(0) as i32;
        hi += p_hi.max(0) as i32;
    }
    Ok([u32::try_from(lo).map_err(|e| e.to_string())?, u32::try_from(hi).map_err(|e| e.to_string())?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_items::InstanceTail;
    use crate::resistance_items::Types;
    use d2r_assets::item_catalog::{WireNames, WireRow};
    use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
    use d2_items::items::{ItemQuality, ItemTail, StatLists};
    use SkillLevel::{AtLeastOne, Exact};

    /// Installed rows (itemstatcost.txt, host 3.3.93847), trimmed to the columns read.
    const ISC: &str = "Stat\t*ID\tValShift\tfMin\tMinAccr\top\top param\top base\top stat1\top stat2\top stat3\n\
                       strength\t0\t0\t1\t1\t\t\t\t\t\t\n\
                       dexterity\t2\t0\t1\t1\t\t\t\t\t\t\n\
                       level\t12\t0\t\t\t\t\t\t\t\t\n\
                       item_maxdamage_percent\t17\t0\t\t\t13\t\t\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                       item_mindamage_percent\t18\t0\t\t\t13\t\t\tmindamage\tsecondary_mindamage\titem_throw_mindamage\n\
                       mindamage\t21\t0\t\t\t\t\t\t\t\t\n\
                       maxdamage\t22\t0\t\t\t\t\t\t\t\t\n\
                       secondary_mindamage\t23\t0\t\t\t\t\t\t\t\t\n\
                       secondary_maxdamage\t24\t0\t\t\t\t\t\t\t\t\n\
                       damagepercent\t25\t0\t\t\t\t\t\t\t\t\n\
                       firemindam\t48\t0\t\t\t\t\t\t\t\t\n\
                       firemaxdam\t49\t0\t\t\t\t\t\t\t\t\n\
                       lightmindam\t50\t0\t\t\t\t\t\t\t\t\n\
                       lightmaxdam\t51\t0\t\t\t\t\t\t\t\t\n\
                       magicmindam\t52\t0\t\t\t\t\t\t\t\t\n\
                       magicmaxdam\t53\t0\t\t\t\t\t\t\t\t\n\
                       coldmindam\t54\t0\t\t\t\t\t\t\t\t\n\
                       coldmaxdam\t55\t0\t\t\t\t\t\t\t\t\n\
                       poisonmindam\t57\t0\t\t\t\t\t\t\t\t\n\
                       poisonmaxdam\t58\t0\t\t\t\t\t\t\t\t\n\
                       item_normaldamage\t111\t0\t\t\t\t\t\t\t\t\n\
                       item_throw_mindamage\t159\t0\t\t\t\t\t\t\t\t\n\
                       item_throw_maxdamage\t160\t0\t\t\t\t\t\t\t\t\n\
                       item_maxdamage_perlevel\t218\t0\t\t\t4\t3\tlevel\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                       item_maxdamage_percent_perlevel\t219\t0\t\t\t5\t3\tlevel\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                       item_strength_perlevel\t220\t0\t\t\t2\t3\tlevel\tstrength\t\t\n\
                       item_maxdamage_bytime\t272\t0\t\t\t6\t\t\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                       item_maxdamage_percent_bytime\t273\t0\t\t\t7\t\t\tmaxdamage\tsecondary_mindamage\titem_throw_mindamage\n\
                       item_fire_damagemax_bytime\t281\t0\t\t\t6\t\t\tfiremaxdam\t\t\n\
                       passive_fire_mastery\t329\t0\t\t\t\t\t\t\t\t\n\
                       passive_ltng_mastery\t330\t0\t\t\t\t\t\t\t\t\n\
                       passive_cold_mastery\t331\t0\t\t\t\t\t\t\t\t\n\
                       passive_mastery_melee_dmg\t343\t0\t\t\t\t\t\t\t\t\n\
                       passive_mastery_throw_dmg\t346\t0\t\t\t\t\t\t\t\t\n\
                       passive_mag_mastery\t357\t0\t\t\t\t\t\t\t\t\n";

    /// Installed weapons.txt rows (host 3.3.93847), trimmed to the columns read, with a separator row.
    const WEAPONS_TXT: &str = "name\ttype\tcode\tmindam\tmaxdam\t1or2handed\t2handed\t2handmindam\t2handmaxdam\tStrBonus\tDexBonus\n\
                               Short Sword\tswor\tssd\t2\t7\t\t\t\t\t100\t\n\
                               Two-Handed Sword\tswor\t2hs\t2\t9\t1\t1\t8\t17\t100\t\n\
                               Expansion\t\t\t\t\t\t\t\t\t\t\n\
                               Long Bow\tbow\tlbw\t\t\t\t1\t3\t10\t\t100\n";

    fn s(stat: u16, value: i32) -> StatValue {
        StatValue { stat, param: 0, value }
    }

    fn tail(lists: Vec<(StatListKind, Vec<(u16, i64)>)>) -> InstanceTail {
        let stats = ItemStats {
            lists: lists
                .into_iter()
                .map(|(kind, stats)| StatList { kind, stats: stats.into_iter().map(|(id, value)| ItemStat { id, param: 0, value, val_shift: 0 }).collect(), complete: true })
                .collect(),
            stop: None,
            end_bit: Some(100),
            trailing_bits: Some(2),
        };
        let tail = ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() };
        InstanceTail::Decoded { item_level: 30, sockets_filled: 0, tail, stats }
    }

    fn item(stats: Vec<(u16, i64)>) -> InstanceTail {
        tail(vec![(StatListKind::Base, stats)])
    }

    fn held<'a>(id: u32, slot: u8, code: &'a str, weapon: bool, flags: u32, tail: &'a InstanceTail) -> Held<'a> {
        Held {
            id,
            code: Some(code),
            place: Place::Equipped(slot),
            flags: Some(ItemFlags(flags)),
            quality: Some(ItemQuality::Magic),
            row: WireRow::NotDecoded,
            names: WireNames::Magic { prefix: 0, suffix: 0 },
            tail,
            types: Some(Types { weapon, ..Types::default() }),
            secondary_weapon: false,
        }
    }

    const ID: u32 = ItemFlags::IDENTIFIED;

    #[test]
    fn rules_from_installed_columns() {
        let r = DamageRules::parse(ISC, WEAPONS_TXT).unwrap();
        assert_eq!(r.weapons.len(), 3, "Expansion row skipped");
        assert_eq!(r.weapons["lbw"], WeaponRow { two_min: 3, two_max: 10, dex_bonus: 100, two_handed: true, ..WeaponRow::default() });
        assert_eq!(r.weapons["2hs"], WeaponRow { min: 2, max: 9, two_min: 8, two_max: 17, str_bonus: 100, two_handed: true, one_or_two: true, ..WeaponRow::default() });
        assert_eq!((r.str_min, r.dex_min), (Some((1, 0)), Some((1, 0))));
        assert!(DamageRules::parse(ISC, "name\tcode\n").unwrap_err().contains("mindam"));
    }

    #[test]
    fn enhanced_damage_requires_consistent_rounding() {
        // 7 * 50 %: 3 both ways; 2 * 50 %: 1
        assert_eq!(local_percentage(7, 50), Ok(3));
        assert_eq!(local_percentage(2, 50), Ok(1));
        assert_eq!(local_percentage(9, 0), Ok(0));
        // 100 * 29 %: integer 29, float 100 * 0.29 = 28.999999999999996 -> 28
        assert!(local_percentage(100, 29).is_err());
    }

    #[test]
    fn damage_ranges_of_ordinary_weapons() {
        let rules = DamageRules::parse(ISC, WEAPONS_TXT).unwrap();
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        // level 10, strength 30, dexterity 20 as base attributes
        let base = [s(12, 10), s(0, 30), s(2, 20)];
        let dmg = |class: u8, base: &[StatValue], states: &[StatValue], gear: &[Held], hidden: &BTreeSet<u16>| {
            damage_range(None, &rules, ATTACK, Exact(1), None, Some(class), base, states, gear, &items, &ops, Some(10), hidden, &|_, _| None)
        };
        // A: Paladin, a plain Short Sword (2-7, StrBonus 100): pct 30; 512 + 153 = 665 >> 8 = 2, 1792 + 537 = 2329 >> 8 = 9
        let plain = item(vec![]);
        assert_eq!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID, &plain)], &none), Ok([2, 9]));
        // B: the sword with 50 % enhanced damage and +3 max (min 2 + 1 = 3, max 7 + 3 + 3 = 13); a shield with off-weapon
        // 20 % (17 / 18); a ring with 218:8 ((10 * 8) >> 3 = 10 max) and fire 3-6; a state with damagepercent 100.
        // pct 130: min 768 + 768 * 150 / 100 = 1920 >> 8 = 7; max 23 << 8 = 5888 + 8832 = 14720 >> 8 = 57; + fire 3-6
        let sword = item(vec![(17, 50), (18, 50), (22, 3)]);
        let shield = item(vec![(17, 20), (18, 20)]);
        let ring = item(vec![(218, 8), (48, 3), (49, 6)]);
        let gear = [held(1, 4, "ssd", true, ID, &sword), held(2, 5, "buc", false, ID, &shield), held(3, 7, "rin", false, ID, &ring)];
        assert_eq!(dmg(3, &base, &[s(25, 100)][..], &gear[..], &none), Ok([10, 63]));
        // C: Amazon, ethereal Long Bow (3-10 -> 4-15) with +2 min damage as 21 only (23 falls back to it): 6-15;
        // DexBonus 100 at dexterity 50: pct 50: 1536 + 768 = 2304 >> 8 = 9, 3840 + 1920 = 5760 >> 8 = 22
        let bow = item(vec![(21, 2)]);
        let quiver = item(vec![]);
        let amazon = [s(12, 10), s(0, 20), s(2, 50)];
        let bow_gear = [held(1, 4, "lbw", true, ID | ItemFlags::ETHEREAL, &bow), held(2, 5, "aqv", false, ID, &quiver)];
        assert_eq!(dmg(0, &amazon, &[], &bow_gear[..], &none), Ok([9, 22]));
        // D: no weapon (Sorceress, strength 10): max(0, 1) - max(0, 2), pct 10: 281 >> 8 = 1, 563 >> 8 = 2
        let sorc = [s(12, 10), s(0, 10), s(2, 15)];
        assert_eq!(dmg(1, &sorc, &[], &[], &none), Ok([1, 2]));
        // E: a Two-Handed Sword (2handed): 8-17 at pct 30: 2662 >> 8 = 10, 5657 >> 8 = 22
        let big = item(vec![]);
        assert_eq!(dmg(3, &base, &[], &[held(1, 4, "2hs", true, ID, &big)], &none), Ok([10, 22]));

        // unknown: another skill, an unknown or zero level, two weapons, a broken weapon, a weapon without a row
        let sword_gear = [held(1, 4, "ssd", true, ID, &plain)];
        let other = |skill: u16, lvl: SkillLevel| damage_range(None, &rules, skill, lvl, None, Some(3), &base, &[], &sword_gear, &items, &ops, Some(10), &none, &|_, _| None);
        assert!(other(106, Exact(5)).is_err(), "Zeal: skill damage terms");
        assert!(other(ATTACK, SkillLevel::Unknown).is_err());
        assert!(other(ATTACK, Exact(0)).is_err());
        assert_eq!(other(ATTACK, AtLeastOne), Ok([2, 9]));
        assert!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID, &plain), held(2, 5, "ssd", true, ID, &plain)], &none).is_err());
        assert!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID | ItemFlags::BROKEN, &plain)], &none).is_err());
        assert!(dmg(3, &base, &[], &[held(1, 4, "xyz", true, ID, &plain)], &none).is_err());
        // a weapon mastery input (hidden, or present) with a weapon; none without one
        assert!(dmg(3, &base, &[], &sword_gear, &BTreeSet::from([343])).is_err());
        assert!(dmg(3, &base, &[s(343, 30)][..], &sword_gear, &none).is_err());
        assert_eq!(dmg(1, &sorc, &[], &[], &BTreeSet::from([343])), Ok([1, 2]));
        // poison, op 5 on the weapon, op 6 on a ring, a one-hand-only list in a two-handed wield
        let poison = item(vec![(57, 10), (58, 20)]);
        assert!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID, &plain), held(3, 7, "rin", false, ID, &poison)], &none).is_err());
        let op5 = item(vec![(219, 8)]);
        assert!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID, &op5)], &none).is_err());
        let op6 = item(vec![(272, 8)]);
        assert!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID, &plain), held(3, 7, "rin", false, ID, &op6)], &none).is_err());
        let one_hand = item(vec![(21, 2)]);
        assert!(dmg(3, &base, &[], &[held(1, 4, "2hs", true, ID, &big), held(3, 7, "rin", false, ID, &one_hand)], &none).is_err());
        let both = item(vec![(21, 2), (23, 2)]);
        assert_eq!(dmg(3, &base, &[], &[held(1, 4, "2hs", true, ID, &big), held(3, 7, "rin", false, ID, &both)], &none), Ok([13, 22]));
        // fire with a hidden fire mastery; weapon enhanced damage in two lists (a runeword: 20%+30%=50% ED on 2-7 -> 3-10, +30% str -> 3-13)
        assert!(dmg(3, &base, &[], &gear[..], &BTreeSet::from([329])).is_err());
        let runeword = tail(vec![(StatListKind::Base, vec![(17, 20), (18, 20)]), (StatListKind::Runeword, vec![(17, 30), (18, 30)])]);
        assert_eq!(dmg(3, &base, &[], &[held(1, 4, "ssd", true, ID | ItemFlags::RUNEWORD, &runeword)], &none), Ok([3, 13]));
    }

    #[test]
    fn op_one_tables_scale_the_summed_damage_and_codes_ignore_case() {
        let isc = ISC.replace("\t13\t", "\t1\t");
        let rules = DamageRules::parse(&isc, &WEAPONS_TXT.replace("ssd", "4@A")).unwrap();
        let ops = OpRules::parse_for(&isc, |_| true).unwrap();
        let base = [s(12, 10), s(0, 0), s(2, 20)];
        let dmg = |gear: &[Held]| {
            damage_range(None, &rules, ATTACK, Exact(1), None, Some(3), &base, &[], gear, &ItemRules::default(), &ops, Some(10), &BTreeSet::new(), &|_, _| None)
        };
        let (plain, amulet, ring) = (item(vec![]), item(vec![(17, 100), (18, 100)]), item(vec![(17, 100), (21, 3), (22, 3)]));
        let sword = || held(1, 4, "4@a", true, ID, &plain);
        assert_eq!(dmg(&[sword()]), Ok([2, 7]));
        // the amulet's percentage doubles the unit's 2-7 and the ring's flat 3
        assert_eq!(dmg(&[sword(), held(2, 2, "amu", false, ID, &amulet)]), Ok([4, 14]));
        assert_eq!(dmg(&[sword(), held(2, 2, "amu", false, ID, &amulet), held(3, 7, "rin", false, ID, &ring)]), Ok([10, 20]));
    }

    #[test]
    fn runeword_socketed_weapons_and_poison_adds() {
        let isc = format!(
            "{ISC}coldlength\t56\t0\t\t\t\t\t\t\t\t\n\
             poisonlength\t59\t0\t\t\t\t\t\t\t\t\n\
             item_poison_count\t326\t0\t\t\t\t\t\t\t\t\n\
             passive_pois_mastery\t332\t0\t\t\t\t\t\t\t\t\n"
        );
        let weapons = format!(
            "{WEAPONS_TXT}Flail\tmace\tfla\t1\t24\t\t\t\t\t100\t\n\
             Javelin\tjave\tjav\t1\t5\t\t\t\t\t75\t75\n"
        );
        let rules = DamageRules::parse(&isc, &weapons).unwrap();
        let ops = OpRules::parse_for(&isc, |_| true).unwrap();
        let tables: HashMap<&str, &str> = HashMap::from([
            ("data/global/excel/weapons.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nFlail\tfla\t0\t41\t35\t0\nShort Sword\tssd\t0\t0\t0\t0\nLong Bow\tlbw\t0\t0\t0\t0\nJavelin\tjav\t0\t0\t0\t0\n"),
            ("data/global/excel/armor.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nCap\tcap\t0\t0\t0\t1\n"),
            ("data/global/excel/misc.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nThul Rune\tr10\t23\t0\t0\t0\nOhm Rune\tr27\t57\t0\t0\t0\nTal Rune\tr07\t17\t0\t0\t0\n"),
            (
                "data/global/excel/gems.txt",
                "name\tcode\tweaponMod1Code\tweaponMod1Param\tweaponMod1Min\tweaponMod1Max\tweaponMod2Code\tweaponMod2Param\tweaponMod2Min\tweaponMod2Max\tweaponMod3Code\tweaponMod3Param\tweaponMod3Min\tweaponMod3Max\thelmMod1Code\thelmMod1Param\thelmMod1Min\thelmMod1Max\thelmMod2Code\thelmMod2Param\thelmMod2Min\thelmMod2Max\thelmMod3Code\thelmMod3Param\thelmMod3Min\thelmMod3Max\tshieldMod1Code\tshieldMod1Param\tshieldMod1Min\tshieldMod1Max\tshieldMod2Code\tshieldMod2Param\tshieldMod2Min\tshieldMod2Max\tshieldMod3Code\tshieldMod3Param\tshieldMod3Min\tshieldMod3Max\n\
                 Thul Rune\tr10\tdmg-cold\t75\t3\t14\t\t\t\t\t\t\t\t\tres-cold\t\t30\t30\t\t\t\t\t\t\t\t\tres-cold\t\t35\t35\t\t\t\t\t\t\t\t\n\
                 Ohm Rune\tr27\tdmg%\t\t50\t50\t\t\t\t\t\t\t\t\tmax-cold\t\t5\t5\t\t\t\t\t\t\t\t\tmax-cold\t\t5\t5\t\t\t\t\t\t\t\t\n\
                 Tal Rune\tr07\tdmg-pois\t125\t154\t154\t\t\t\t\t\t\t\t\tres-pois\t\t30\t30\t\t\t\t\t\t\t\t\tres-pois\t\t35\t35\t\t\t\t\t\t\t\t\n",
            ),
            (
                "data/global/excel/properties.txt",
                "code\tfunc1\tstat1\tfunc2\tstat2\tfunc3\tstat3\tfunc4\tstat4\tfunc5\tstat5\tfunc6\tstat6\tfunc7\tstat7\n\
                 dmg-cold\t15\tcoldmindam\t16\tcoldmaxdam\t17\tcoldlength\t\t\t\t\t\t\t\t\n\
                 dmg-pois\t15\tpoisonmindam\t16\tpoisonmaxdam\t17\tpoisonlength\t\t\t\t\t\t\t\t\n\
                 dmg%\t7\t\t\t\t\t\t\t\t\t\t\t\t\t\n\
                 res-cold\t1\tcoldresist\t\t\t\t\t\t\t\t\t\t\t\t\n\
                 max-cold\t1\tmaxcoldresist\t\t\t\t\t\t\t\t\t\t\t\t\n\
                 res-pois\t1\tpoisonresist\t\t\t\t\t\t\t\t\t\t\t\t\n",
            ),
        ]);
        let items = ItemRules::parse(&isc, |p| tables.get(p).map(|s| s.to_string()));
        let none = BTreeSet::new();
        let base = [s(12, 99), s(0, 100), s(2, 100)];
        let compact = InstanceTail::Compact;
        let rune = Types { rune: true, ..Types::default() };

        // 1. Heart of the Oak Flail (1-24, StrBonus 100) with Thul rune socketed (3-14 cold):
        //    Physical at 100 str (+100%): 2-48; + cold 3-14 => [5, 62]
        let mut hoto_tail = tail(vec![(StatListKind::Base, vec![]), (StatListKind::Runeword, vec![])]);
        if let InstanceTail::Decoded { sockets_filled, .. } = &mut hoto_tail {
            *sockets_filled = 1;
        }
        let mut thul = held(10, 4, "r10", false, ID, &compact);
        thul.place = Place::Socket { parent: 1 };
        thul.types = Some(rune);
        let hoto_gear = [held(1, 4, "fla", true, ID | ItemFlags::RUNEWORD, &hoto_tail), thul];
        let got = damage_range(None, &rules, ATTACK, Exact(1), None, Some(3), &base, &[], &hoto_gear, &items, &ops, Some(99), &none, &|_, _| None);
        assert_eq!(got, Ok([5, 62]));

        // 2. Superior (+15% ED base) + Runeword (+300% ED) + Ohm (+50% ED socket) = +365% ED on Short Sword (2-7):
        //    min = 2 + (2*365)/100 = 9; max = 7 + (7*365)/100 = 32; at 100 str (+100%): [18, 64]
        let mut sup_rw = tail(vec![
            (StatListKind::Base, vec![(17, 15), (18, 15)]),
            (StatListKind::Runeword, vec![(17, 300), (18, 300)]),
        ]);
        if let InstanceTail::Decoded { sockets_filled, .. } = &mut sup_rw {
            *sockets_filled = 1;
        }
        let mut ohm = held(11, 4, "r27", false, ID, &compact);
        ohm.place = Place::Socket { parent: 2 };
        ohm.types = Some(rune);
        let rw_gear = [held(2, 4, "ssd", true, ID | ItemFlags::RUNEWORD, &sup_rw), ohm];
        let got_rw = damage_range(None, &rules, ATTACK, Exact(1), None, Some(4), &base, &[], &rw_gear, &items, &ops, Some(99), &none, &|_, _| None);
        assert_eq!(got_rw, Ok([18, 64]));

        // 3. Tal rune socketed into Long Bow (3-10, DexBonus 100, +100% dex => 6-20) + 154*125>>8 = 75 poison => [81, 95]
        let mut bow_tail = tail(vec![(StatListKind::Base, vec![])]);
        if let InstanceTail::Decoded { sockets_filled, .. } = &mut bow_tail {
            *sockets_filled = 1;
        }
        let mut tal = held(12, 4, "r07", false, ID, &compact);
        tal.place = Place::Socket { parent: 3 };
        tal.types = Some(rune);
        let bow_gear = [held(3, 4, "lbw", true, ID, &bow_tail), tal];
        let got_bow = damage_range(None, &rules, ATTACK, Exact(1), None, Some(0), &base, &[], &bow_gear, &items, &ops, Some(99), &none, &|_, _| None);
        assert_eq!(got_bow, Ok([81, 95]));

        // 4. Javelin melee attack (1-5, StrBonus 75 + DexBonus 75 at 100 str / 100 dex => +150%):
        //    min 256 + 384 = 640>>8 = 2; max 1280 + 1920 = 3200>>8 = 12
        let plain_jav = item(vec![]);
        let jav_gear = [held(4, 4, "jav", true, ID, &plain_jav)];
        let got_jav = damage_range(None, &rules, ATTACK, Exact(1), None, Some(0), &base, &[], &jav_gear, &items, &ops, Some(99), &none, &|_, _| None);
        assert_eq!(got_jav, Ok([2, 12]));
    }

    /// Installed skills.txt rows (host 3.3.93847), trimmed to the columns read (Param9 .. Param20 left out).
    const SKILLS_TXT: &str = "skill\t*Id\tskilldesc\tSrcDam\tEType\tKick\tcalc1\tcalc2\tcalc3\tcalc4\tParam1\tParam2\tParam3\tParam4\tParam5\tParam6\tParam7\tParam8\titypea1\titypea2\titypea3\tetypea1\tetypea2\titypeb1\titypeb2\titypeb3\tetypeb1\tetypeb2\n\
                              Attack\t0\tattack\t128\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tweap\t\t\ttpot\t\t\t\t\t\t\n\
                              Jab\t10\tjab\t128\t\t\tln34\t\t\t0\t\t\t-15\t3\t\t\t\t\tspea\t\t\t\t\t\t\t\t\t\n\
                              Multiple Shot\t12\tmultiple shot\t96\t\t\tmin(ln12,24)\tpar3\t\t\t\t\t\t\t\t\t\t\tmiss\t\t\t\t\t\t\t\t\t\n\
                              Impale\t19\timpale\t128\t\t\tln12\tpar6-dm34\tpar5\t0\t300\t25\t0\t30\t1\t50\t0\t75\tspea\t\t\t\t\t\t\t\t\t\n\
                              Fend\t30\tfend\t128\t\t\t12\tln34\t\t0\t1\t30\t70\t10\t\t\t\t\tspea\t\t\t\t\t\t\t\t\t\n\
                              Zeal\t106\tzeal\t128\t\t\tmin((par5 + lvl -1), par6)\t((lvl < 5) ? 0 : ((lvl-4) * par4))+skill('Sacrifice'.blvl)*par8\t\t0\t\t100\t0\t6\t2\t5\t\t12\tmele\t\t\t\t\t\t\t\t\t\n\
                              Bash\t126\tbash\t128\t\t\tln12+skill('Stun'.blvl)*par8\tln34\t0\t0\t50\t5\t1\t1\t\t\t5\t5\tmele\t\t\t\t\t\t\t\t\t\n\
                              Concentrate\t144\tconcentrate\t128\tmag\t\tln12+skill('Bash'.blvl)*par8+skill('Battle Orders'.blvl)*par7\t0\t0\tskill('Berserk'.blvl)\t70\t5\t100\t10\t\t\t10\t5\tmele\t\t\t\t\t\t\t\t\t\n\
                              Whirlwind\t151\twhirlwind\t128\t\t\tln12\t\t\t\t\t\t\t\t\t\t\t\tmele\t\t\t\t\t\t\t\t\t\n\
                              Fury\t248\tfury\t128\t\t\tmin((par5 + lvl -1), par6)\tln34\t\t0\t\t70\t100\t17\t2\t5\t\t\t\t\t\t\t\t\t\t\t\t\n";

    /// Installed skilldesc.txt rows (host 3.3.93847), trimmed to the columns read.
    const SKILLDESC_TXT: &str = "skilldesc\tdescdam\tddam calc1\tddam calc2\n\
                                 attack\t1\t\t\n\
                                 jab\t7\tln34\t\n\
                                 multiple shot\t7\tskill('Guided Arrow'.blvl) * par4\t\n\
                                 impale\t7\tln12\t\n\
                                 fend\t7\tln34\t\n\
                                 zeal\t7\t((lvl < 5) ? 0 : ((lvl-4) * par4) )+skill('Sacrifice'.blvl)*par8\t\n\
                                 bash\t7\tclc1\tln34\n\
                                 concentrate\t7\tclc1\t\n\
                                 whirlwind\t1\tclc1\t\n\
                                 fury\t7\tln34\t\n";

    /// Installed weapons.txt Spear and Short Sword rows (host 3.3.93847).
    const SPEAR_TXT: &str = "name\ttype\tcode\tmindam\tmaxdam\t1or2handed\t2handed\t2handmindam\t2handmaxdam\tStrBonus\tDexBonus\n\
                             Short Sword\tswor\tssd\t2\t7\t\t\t\t\t100\t\n\
                             Spear\tspea\tspr\t\t\t\t1\t3\t15\t100\t\n";

    #[test]
    fn skill_calcs_and_display_columns_from_the_installed_rows() {
        let mut rules = DamageRules::parse(ISC, SPEAR_TXT).unwrap();
        rules.add_skills(SKILLS_TXT, SKILLDESC_TXT).unwrap();
        let jab = &rules.skills[&10];
        assert_eq!((jab.descdam, jab.ddam[0].as_str(), jab.src_dam), (7, "ln34", Some(128)));
        assert_eq!((jab.itypes.clone(), jab.etypes.clone(), jab.other_hand, jab.conversion, jab.kick), (vec!["spea".to_owned()], Vec::<String>::new(), false, false, false));
        assert_eq!(rules.skills[&0].etypes, ["tpot"]);
        assert!(rules.skills[&144].conversion);
        // SkillCalc.txt ln34 = par3 + (lvl - 1) * par4. Jab starts at -15 and gains 3 per level, Fend at 70
        // and gains 10. Impale uses ln12, starting at 300 and gaining 25.
        assert_eq!(evaluate("ln34", jab, 1), Ok(-15));
        assert_eq!(evaluate("ln34", jab, 20), Ok(42));
        assert_eq!(evaluate("ln34", &rules.skills[&30], 3), Ok(90));
        assert_eq!(evaluate("ln12", &rules.skills[&19], 2), Ok(325));
        assert_eq!(evaluate("clc1", &rules.skills[&30], 7), Ok(12), "Fend calc1 is 12");
        assert_eq!(evaluate("par3 + lvl + 4", jab, 5), Ok(-6));
        assert_eq!(evaluate("", jab, 5), Ok(0));
        // not ported: synergies (through clc1), min, dm, `-`, a Param that is not read, a nested clc loop
        assert!(evaluate("clc1", &rules.skills[&126], 5).is_err());
        assert!(evaluate("min(ln12,24)", jab, 5).is_err());
        assert!(evaluate("par6-dm34", &rules.skills[&19], 5).is_err());
        assert!(evaluate("par21", jab, 5).is_err());
        let looping = SkillDamage { calcs: ["clc1".into(), String::new(), String::new(), String::new()], ..SkillDamage::default() };
        assert!(evaluate("clc1", &looping, 1).is_err());
        assert!(rules.clone().add_skills(SKILLS_TXT, "skilldesc\tdescdam\n").is_err());
        // A negative skill percentage truncates toward zero (-38.4 becomes -38) before display scaling.
        assert_eq!(apply_ratio(768, -5, 100), -38);
    }

    #[test]
    fn guided_arrow_sheet_damage_uses_bow_and_confirmed_hard_synergy() {
        let weapons = format!(
            "{SPEAR_TXT}Long Bow\tbow\tlbw\t\t\t\t1\t3\t10\t\t100\nLight Crossbow\txbow\tlxb\t\t\t\t1\t6\t9\t\t100\n"
        );
        let mut rules = DamageRules::parse(ISC, &weapons).unwrap();
        // Installed row excerpts. Only the columns the sheet reader consumes are included.
        let skills = [
            ["skill", "*Id", "skilldesc", "SrcDam", "EType", "Kick", "calc1", "calc2", "calc3", "calc4",
                "Param1", "Param2", "Param3", "Param4", "Param5", "Param6", "Param7", "Param8", "itypea1"],
            ["Guided Arrow", "22", "guided arrow", "128", "", "", "ln34 + (skill('Multiple Shot'.blvl)*par8)", "", "", "",
                "", "", "0", "7", "", "", "", "12", "miss"],
        ].map(|row| row.join("\t")).join("\n");
        let desc = "skilldesc\tdescdam\tddam calc1\tddam calc2\nguided arrow\t7\tln34 + (skill('Multiple Shot'.blvl)*par8)\t\n";
        rules.add_skills(&skills, desc).unwrap();

        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let hidden = BTreeSet::new();
        let base = [s(12, 30), s(0, 35), s(2, 40)];
        let empty = item(vec![]);
        let bow = [held(1, 4, "lbw", true, ID, &empty)];
        let crossbow = [held(2, 4, "lxb", true, ID, &empty)];
        let spear = [held(3, 4, "spr", true, ID, &empty)];
        let inactive = [held(1, 11, "lbw", true, ID, &empty)];
        let broken = [held(1, 4, "lbw", true, ID | ItemFlags::BROKEN, &empty)];
        let types = |id, code: &str| match id {
            1 | 2 => Some(code == "miss"),
            3 => Some(false),
            _ => None,
        };
        let damage = |rank, hard, gear, states| {
            damage_range(None, &rules, GUIDED_ARROW, rank, hard, Some(0), &base, states, gear, &items,
                &ops, Some(30), &hidden, &types)
        };
        assert_eq!(damage(Exact(1), Some(0), &bow, &[]), Ok([4, 14]));
        assert_eq!(damage(Exact(5), Some(0), &bow, &[]), Ok([5, 16]));
        assert_eq!(damage(Exact(5), Some(4), &bow, &[]), Ok([6, 21]));
        assert_eq!(damage(Exact(20), Some(20), &bow, &[]), Ok([15, 51]));
        assert_eq!(damage(Exact(5), Some(4), &crossbow, &[]), Ok([12, 19]));
        let fire = [s(48, 3), s(49, 5)];
        assert_eq!(damage(Exact(5), Some(4), &bow, &fire), Ok([9, 26]));

        assert!(damage(Exact(5), None, &bow, &[]).is_err());
        assert!(damage(AtLeastOne, Some(4), &bow, &[]).is_err());
        for gear in [&spear[..], &inactive, &broken, &[]] {
            assert!(damage(Exact(5), Some(4), gear, &[]).is_err());
        }

        let mut drifted = rules.clone();
        drifted.skills.get_mut(&GUIDED_ARROW).unwrap().ddam[0] = "ln34".into();
        assert!(skill_terms(&drifted, GUIDED_ARROW, Exact(5), Some(4)).is_err());
    }

    #[test]
    fn damage_ranges_of_descdam_7_skills() {
        let mut rules = DamageRules::parse(ISC, SPEAR_TXT).unwrap();
        rules.add_skills(SKILLS_TXT, SKILLDESC_TXT).unwrap();
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        // installed itemtypes.txt chains (trimmed): Spear spea -> sppl; Short Sword swor -> blde; both weapons
        let types = |id: u32, code: &str| -> Option<bool> {
            let of: &[&str] = match id {
                1 => &["spea", "sppl", "weap"],
                2 => &["swor", "blde", "weap"],
                _ => return None,
            };
            Some(of.iter().any(|t| *t == code))
        };
        let spear = item(vec![]);
        let sword = item(vec![]);
        let spear_gear = [held(1, 4, "spr", true, ID, &spear)];
        // Amazon (0), level 10, strength 30, dexterity 20; a plain Spear (2handed, 3-15, StrBonus 100)
        let amazon = [s(12, 10), s(0, 30), s(2, 20)];
        let dmg = |skill: u16, lvl: SkillLevel, base: &[StatValue], gear: &[Held]| {
            damage_range(None, &rules, skill, lvl, None, Some(0), base, &[], gear, &items, &ops, Some(10), &none, &types)
        };
        // Attack: pct 30: 768 + 230 = 998 >> 8 = 3, 3840 + 1152 = 4992 >> 8 = 19
        assert_eq!(dmg(ATTACK, Exact(1), &amazon, &spear_gear), Ok([3, 19]));
        // Jab 1: pct -15 + 30 = 15: 768 + 115 = 883 >> 8 = 3, 3840 + 576 = 4416 >> 8 = 17
        assert_eq!(dmg(10, Exact(1), &amazon, &spear_gear), Ok([3, 17]));
        // Jab 20: pct 42 + 30 = 72: 768 + 552 = 1320 >> 8 = 5, 3840 + 2764 = 6604 >> 8 = 25
        assert_eq!(dmg(10, Exact(20), &amazon, &spear_gear), Ok([5, 25]));
        // Jab 1 at strength 10: pct -5: 768 - 38 = 730 >> 8 = 2, 3840 - 192 = 3648 >> 8 = 14
        let weak = [s(12, 10), s(0, 10), s(2, 20)];
        assert_eq!(dmg(10, Exact(1), &weak, &spear_gear), Ok([2, 14]));
        // Fend 3: pct 90 + 30 = 120: 768 + 921 = 1689 >> 8 = 6, 3840 + 4608 = 8448 >> 8 = 33
        assert_eq!(dmg(30, Exact(3), &amazon, &spear_gear), Ok([6, 33]));
        // Impale 2: pct 325 + 30 = 355: 768 + 2726 = 3494 >> 8 = 13, 3840 + 13632 = 17472 >> 8 = 68
        assert_eq!(dmg(19, Exact(2), &amazon, &spear_gear), Ok([13, 68]));

        // blank: the formula needs the exact level; level 0; Jab with a Short Sword, without a weapon, with a weapon of
        // unknown type; Bash and Concentrate (synergies), Zeal (conditional), Multiple Shot (SrcDam 96), Concentrate
        // (conversion), Whirlwind (descdam 1 with a calc), Fury (no itypea), a skill without a row
        assert!(dmg(10, AtLeastOne, &amazon, &spear_gear).is_err());
        assert!(dmg(10, Exact(0), &amazon, &spear_gear).is_err());
        assert!(dmg(10, Exact(1), &amazon, &[held(2, 4, "ssd", true, ID, &sword)]).is_err());
        assert!(dmg(10, Exact(1), &amazon, &[]).is_err());
        assert!(dmg(10, Exact(1), &amazon, &[held(3, 4, "spr", true, ID, &spear)]).is_err());
        for skill in [126, 144, 106, 12, 151, 248, 999] {
            assert!(dmg(skill, Exact(5), &amazon, &spear_gear).is_err(), "skill {skill}");
        }
        // Attack unarmed keeps its rules (no item type check): max(0, 1) - max(0, 2) at pct 30: 332 >> 8 = 1, 665 >> 8 = 2
        assert_eq!(dmg(ATTACK, AtLeastOne, &amazon, &[]), Ok([1, 2]));
    }
}

#[cfg(test)]
mod spell_tests {
    use super::*;

    const SKILLS: &str = "data/global/excel/skills.txt";
    const ITEMSTATCOST: &str = "data/global/excel/itemstatcost.txt";

    fn installed_tables() -> d2r_assets::casc::CascSource {
        d2r_assets::casc::CascSource::locate().expect("installed D2R data")
    }

    #[test]
    #[ignore = "requires installed D2R tables"]
    fn character_damage_blessed_hammer_installed_synergies_and_concentration() {
        let mut tables = installed_tables();
        let read = |tables: &mut d2r_assets::casc::CascSource, path| {
            String::from_utf8_lossy(&tables.read_raw(path).unwrap()).into_owned()
        };
        let desc = read(&mut tables, SKILLDESC);
        let skills = read(&mut tables, SKILLS);
        let mut rules = DamageRules::default();
        rules.add_skills(&skills, &desc).unwrap();
        let facts = HammerFacts {
            vigor_hard: Some(2), blessed_aim_hard: Some(3),
            concentration: ConcentrationDamage::ExpansionActive(75),
            magic_skill_damage_percent: Some(0),
        };
        let range = |level, facts| blessed_hammer_range(&rules, level, Some(PALADIN), facts);
        assert_eq!(range(SkillLevel::Exact(20), facts), Ok([456, 465]));
        assert_eq!(range(SkillLevel::Exact(20), HammerFacts { concentration: ConcentrationDamage::Inactive, ..facts }), Ok([333, 340]));
        let zero = HammerFacts { vigor_hard: Some(0), blessed_aim_hard: Some(0), concentration: ConcentrationDamage::Inactive, ..facts };
        for (rank, min) in [(1, 12), (8, 68), (9, 78), (16, 148), (17, 160), (22, 220), (23, 233), (28, 298), (29, 312)] {
            assert_eq!(range(SkillLevel::Exact(rank), zero), Ok([min, min + 4]));
        }
        for unknown in [
            HammerFacts { vigor_hard: None, ..facts },
            HammerFacts { blessed_aim_hard: None, ..facts },
            HammerFacts { concentration: ConcentrationDamage::Unknown, ..facts },
            HammerFacts { concentration: ConcentrationDamage::ExpansionActive(0), ..facts },
            HammerFacts { magic_skill_damage_percent: None, ..facts },
            HammerFacts { magic_skill_damage_percent: Some(10), ..facts },
        ] {
            assert!(range(SkillLevel::Exact(20), unknown).is_err());
        }
        assert!(range(SkillLevel::AtLeastOne, facts).is_err());
        assert!(blessed_hammer_range(&rules, SkillLevel::Exact(20), None, facts).is_err());
        let inconsistent = skills.replace("(skill('Vigor'.blvl)+skill('Blessed Aim'.blvl))*par8", "par8");
        rules.add_skills(&inconsistent, &desc).unwrap();
        assert!(blessed_hammer_range(&rules, SkillLevel::Exact(20), Some(PALADIN), facts).is_err());
    }

    #[test]
    #[ignore = "requires installed D2R tables"]
    fn character_damage_telekinesis_uses_confirmed_lightning_only() {
        let mut tables = installed_tables();
        let read = |tables: &mut d2r_assets::casc::CascSource, path| {
            String::from_utf8_lossy(&tables.read_raw(path).unwrap()).into_owned()
        };
        let mut rules = DamageRules::default();
        rules.add_skills(&read(&mut tables, SKILLS), &read(&mut tables, SKILLDESC)).unwrap();
        let ops = OpRules::parse(&read(&mut tables, ITEMSTATCOST)).unwrap();
        let damage = |skill_level, state: &[StatValue], hidden: &BTreeSet<u16>| {
            damage_range(None, &rules, TELEKINESIS, skill_level, None, Some(SORCERESS), &[], state, &[], &ItemRules::default(),
                         &ops, Some(25), hidden, &|_, _| None)
        };
        let stats = [StatValue { stat: LIGHTNING_SKILL_DAMAGE, param: 0, value: 37 },
                     StatValue { stat: DAMAGEPERCENT, param: 0, value: 230 }];
        assert_eq!(damage(SkillLevel::Exact(10), &stats, &BTreeSet::new()), Ok([13, 15]));
        assert_eq!(damage(SkillLevel::Exact(10), &[], &BTreeSet::new()), Ok([10, 11]));
        assert!(damage(SkillLevel::AtLeastOne, &stats, &BTreeSet::new()).is_err());
        assert!(damage(SkillLevel::Exact(10), &stats, &BTreeSet::from([LIGHTNING_SKILL_DAMAGE])).is_err());
    }

    #[test]
    fn descdam5_glacial_spike_and_frozen_orb_ranges() {
        let skilldesc = "\
skilldesc\tdescdam\tddam calc1\tddam calc2
ice bolt\t5\t\t
ice blast\t5\t\t
glacial spike\t5\t\t
frozen orb\t5\t\t
";
        let skills = "\
*Id\tskill\tcharclass\tskilldesc\tSrcDam\tEType\tKick\tcalc1\tcalc2\tcalc3\tcalc4\tParam1\tParam2\tParam3\tParam4\tParam5\tParam6\tParam7\tParam8\tMinDam\tMaxDam\tMinLevDam1\tMinLevDam2\tMinLevDam3\tMinLevDam4\tMinLevDam5\tMaxLevDam1\tMaxLevDam2\tMaxLevDam3\tMaxLevDam4\tMaxLevDam5\tEMin\tEMax\tEMinLev1\tEMinLev2\tEMinLev3\tEMinLev4\tEMinLev5\tEMaxLev1\tEMaxLev2\tEMaxLev3\tEMaxLev4\tEMaxLev5\tHitShift\tDmgSymPerCalc\tEDmgSymPerCalc
39\tIce Bolt\tsor\tice bolt\t\tcold\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t15\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t6\t10\t2\t4\t6\t8\t10\t3\t5\t7\t9\t11\t7\t\t
45\tIce Blast\tsor\tice blast\t\tcold\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t8\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t16\t24\t14\t28\t42\t56\t70\t15\t29\t43\t57\t71\t7\t\t
55\tGlacial Spike\tsor\tglacial spike\t\tcold\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t5\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t32\t48\t14\t24\t26\t28\t30\t15\t25\t27\t29\t31\t7\t\t(skill('Ice Bolt'.blvl)+skill('Ice Blast'.blvl)+skill('Frozen Orb'.blvl))*par8
64\tFrozen Orb\tsor\tfrozen orb\t\tcold\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t2\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t80\t90\t20\t24\t28\t30\t32\t21\t25\t29\t31\t33\t7\t\t(skill('Ice Bolt'.blvl))*par8
";
        let mut rules = DamageRules::default();
        rules.add_skills(skills, skilldesc).unwrap();
        let ops = OpRules::default();
        let items = ItemRules::default();
        // Level 1 Glacial Spike (HitShift 7 => >> 1): base [16, 24], 0 synergies, 0% cold skill dmg.
        let gs1 = descdam5_spell_range(
            &rules, 55, SkillLevel::Exact(1), |_| Some(0),
            &[], &[], &[], &items, &ops, Some(99), &BTreeSet::new(),
        ).unwrap().unwrap();
        assert_eq!(gs1, [16, 24]);
        // Level 1 Glacial Spike with 20 hard Ice Bolt (+100% synergy) and +20% cold skill damage (stat 331):
        // [16*2*1.2, 24*2*1.2] = [38, 57].
        let cold_dmg = [StatValue { stat: 331, param: 0, value: 20 }];
        let gs1_syn = descdam5_spell_range(
            &rules, 55, SkillLevel::Exact(1), |id| Some(if id == 39 { 20 } else { 0 }),
            &[], &cold_dmg, &[], &items, &ops, Some(99), &BTreeSet::new(),
        ).unwrap().unwrap();
        assert_eq!(gs1_syn, [38, 57]);
        // Level 1 Frozen Orb (HitShift 7 => >> 1): base [40, 45], 20 hard Ice Bolt (+40% synergy) => [56, 63].
        let fo1 = descdam5_spell_range(
            &rules, 64, SkillLevel::Exact(1), |id| Some(if id == 39 { 20 } else { 0 }),
            &[], &[], &[], &items, &ops, Some(99), &BTreeSet::new(),
        ).unwrap().unwrap();
        assert_eq!(fo1, [56, 63]);
    }

    #[test]
    fn descdam5_warlock_quoted_and_self_param_synergies() {
        let skilldesc = "\
skilldesc\tdescdam\tddam calc1\tddam calc2
miasma bolt\t5\t\t
miasma chains\t5\t\t
abyss\t5\t\t
";
        let skills = "\
*Id\tskill\tcharclass\tskilldesc\tSrcDam\tEType\tKick\tcalc1\tcalc2\tcalc3\tcalc4\tParam1\tParam2\tParam3\tParam4\tParam5\tParam6\tParam7\tParam8\tMinDam\tMaxDam\tMinLevDam1\tMinLevDam2\tMinLevDam3\tMinLevDam4\tMinLevDam5\tMaxLevDam1\tMaxLevDam2\tMaxLevDam3\tMaxLevDam4\tMaxLevDam5\tEMin\tEMax\tEMinLev1\tEMinLev2\tEMinLev3\tEMinLev4\tEMinLev5\tEMaxLev1\tEMaxLev2\tEMaxLev3\tEMaxLev4\tEMaxLev5\tHitShift\tDmgSymPerCalc\tEDmgSymPerCalc
395\tMiasma Bolt\twar\tmiasma bolt\t\tmag\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t12\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t10\t20\t2\t4\t6\t8\t10\t3\t5\t7\t9\t11\t8\t\t
399\tMiasma Chains\twar\tmiasma chains\t\tmag\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t10\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t20\t30\t2\t4\t6\t8\t10\t3\t5\t7\t9\t11\t8\t\t
402\tAbyss\twar\tabyss\t\tmag\t\t\t\t\t\t0\t0\t0\t0\t0\t0\t0\t8\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t100\t200\t10\t10\t10\t10\t10\t10\t10\t10\t10\t10\t8\t\t\"(skill('Miasma Bolt'.blvl)+skill('Miasma Chains'.blvl))*(skill('Abyss'.par8))\"
";
        let mut rules = DamageRules::default();
        rules.add_skills(skills, skilldesc).unwrap();
        let ops = OpRules::default();
        let items = ItemRules::default();
        // Level 1 Abyss (HitShift 8): base [100, 200], 10 hard Miasma Bolt + 5 hard Miasma Chains at par8 = 8% (+120%) -> [220, 440].
        let range = descdam5_spell_range(
            &rules,
            402,
            SkillLevel::Exact(1),
            |id| Some(match id { 395 => 10, 399 => 5, _ => 0 }),
            &[],
            &[],
            &[],
            &items,
            &ops,
            Some(99),
            &BTreeSet::new(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(range, [220, 440]);
    }

    #[test]
    fn dual_wield_uses_primary_weapon_one_handed_and_keeps_secondary_attributes() {
        use crate::live_items::InstanceTail;
        use crate::resistance_items::Types;
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemFlags, ItemQuality, ItemTail, StatLists};
        use d2r_assets::item_catalog::{WireNames, WireRow};

        let isc = "Stat\t*ID\tValShift\tfMin\tMinAccr\tdamagerelated\top\top param\top base\top stat1\top stat2\top stat3\n\
                   strength\t0\t0\t1\t1\t0\t\t\t\t\t\t\n\
                   dexterity\t2\t0\t1\t1\t0\t\t\t\t\t\t\n\
                   item_maxdamage_percent\t17\t0\t\t\t1\t13\t\t\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                   item_mindamage_percent\t18\t0\t\t\t1\t13\t\t\tmindamage\tsecondary_mindamage\titem_throw_mindamage\n\
                   mindamage\t21\t0\t\t\t1\t\t\t\t\t\t\n\
                   maxdamage\t22\t0\t\t\t1\t\t\t\t\t\t\n\
                   secondary_mindamage\t23\t0\t\t\t1\t\t\t\t\t\t\n\
                   secondary_maxdamage\t24\t0\t\t\t1\t\t\t\t\t\t\n\
                   firemindam\t48\t0\t\t\t1\t\t\t\t\t\t\n\
                   firemaxdam\t49\t0\t\t\t1\t\t\t\t\t\t\n";
        let weapons = "code\tmindam\tmaxdam\t2handmindam\t2handmaxdam\tStrBonus\tDexBonus\t2handed\t1or2handed\n\
                       bsw\t10\t20\t30\t40\t100\t0\t1\t1\n";
        let rules = DamageRules::parse(isc, weapons).unwrap();
        let ops = OpRules::parse_for(isc, |_| true).unwrap();
        let items = ItemRules::parse(isc, |_| None);
        let sv = |stat: u16, value: i32| StatValue { stat, param: 0, value };
        let make_tail = |vals: Vec<(u16, i64)>| InstanceTail::Decoded {
            item_level: 30,
            sockets_filled: 0,
            tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
            stats: ItemStats {
                lists: vec![StatList {
                    kind: StatListKind::Base,
                    stats: vals.into_iter().map(|(id, value)| ItemStat { id, param: 0, value, val_shift: 0 }).collect(),
                    complete: true,
                }],
                stop: None,
                end_bit: Some(100),
                trailing_bits: Some(2),
            },
        };
        let make_held = |id: u32, slot: u8, secondary_weapon: bool, tail| Held {
            id,
            code: Some("bsw"),
            place: Place::Equipped(slot),
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Magic),
            row: WireRow::NotDecoded,
            names: WireNames::Magic { prefix: 0, suffix: 0 },
            tail,
            types: Some(Types { weapon: true, ..Types::default() }),
            secondary_weapon,
        };
        let base = [sv(0, 100), sv(2, 20), sv(12, 30)];
        let primary = make_tail(vec![(21, 5), (22, 5)]);
        let secondary = make_tail(vec![(0, 100), (21, 50), (22, 50), (48, 30), (49, 40)]);
        let gear = [make_held(1, 4, false, &primary), make_held(2, 5, true, &secondary)];
        // Dual-wielding two 1or2handed swords uses primary 1H base + primary flat scaled by combined Str; secondary damage is excluded.
        let got = damage_range(None, &rules, ATTACK, SkillLevel::Exact(1), None, Some(BARBARIAN), &base, &[], &gear, &items, &ops, Some(30), &BTreeSet::new(), &|_, _| Some(false));
        assert_eq!(got, Ok([45, 75]));
    }

    #[test]
    fn only_the_telekinesis_row_takes_the_telekinesis_path() {
        let rules = |class: &str, srvdofunc: &str| {
            let head = "*Id\tskilldesc\tcharclass\tsrvdofunc\tEDmgSymPerCalc\tSrcDam\tEType\tKick\tcalc1\tcalc2\tcalc3\tcalc4";
            let skills = format!("{head}\n43\ttk\t{class}\t{srvdofunc}\t\t\t\t\t\t\t\t\n");
            let mut rules = DamageRules::default();
            rules.add_skills(&skills, "skilldesc\tdescdam\tddam calc1\tddam calc2\ntk\t5\t\t\n").unwrap();
            rules
        };
        let retail = rules("sor", "21");
        assert!(retail.is_telekinesis(TELEKINESIS) && !retail.is_telekinesis(44));
        for (class, srvdofunc) in [("", "28"), ("", "21"), ("sor", "28")] {
            assert!(!rules(class, srvdofunc).is_telekinesis(TELEKINESIS), "{class} {srvdofunc}");
        }
        let error = |rules: &DamageRules| {
            damage_range(None, rules, TELEKINESIS, SkillLevel::Exact(1), None, Some(SORCERESS), &[], &[], &[], &ItemRules::default(),
                         &OpRules::default(), Some(1), &BTreeSet::new(), &|_, _| None).unwrap_err()
        };
        assert!(error(&retail).starts_with("Telekinesis"));
        assert!(!error(&rules("", "28")).starts_with("Telekinesis"));
    }
}
