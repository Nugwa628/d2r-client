//! Character sheet attack rating of the two mouse skills (vigor-shock): the original attack rating over the same
//! verified sources as the defense (`character_defense`) and the resistances (`resistance_feed`: join gate, base
//! attributes, states, the items layer). `Err` (a blank value) wherever an input is unknown or a rule is not ported;
//! never a partial value. The row gates (`descatt`, the title) stay `character_panel::attack`'s (ui).
//!
//! Classic attack rating assumptions, with D2R parity unconfirmed
//!
//! - Base rating is `tohit + 5 * (dexterity - 7) + ToHitFactor` using player totals and charstats.txt.
//! - Add the percentage from weapon mastery, the skill and `item_tohit_percent` using
//!   `character_defense::apply_ratio`. Target-specific bonuses against demons, undead or monster types
//!   do not appear on the sheet.
//! - A skill at level 0 adds nothing. Higher levels use skills.txt `ToHit + (level - 1) * LevToHit`
//!   unless `ToHitCalc` supplies a formula.
//! - Use the skill's weapon. An excluded weapon (for kicks or the other hand when dual wielding)
//!   contributes no `damagerelated` stats, including tohit 19 and item_tohit_percent 119.
//! - Installed tables (host 3.3.93847, read by column name): itemstatcost.txt dexterity 2 (fMin 1, MinAccr 1), tohit
//!   19, item_tohit_percent 119, item_tohit_perlevel 224 / item_tohitpercent_perlevel 225 (op 2, level), 278 / 279
//!   (op 6, by time), passive_mastery_melee_th 342, passive_mastery_throw_th 345; charstats.txt `ToHitFactor` (rows
//!   after the `Expansion` separator follow it, as in `item_stat_lines`); skills.txt `ToHit`, `LevToHit`,
//!   `ToHitCalc`, `Kick`.
//!
//! One merging arm weapon can use confirmed applicable mastery state stats on supported actions (`weapon_mastery`).
//! Deferred (unknown, UNRESOLVED): two arm weapons (per-hand rows and merging), a kick with an arm weapon,
//! unconfirmed mastery inputs, a `ToHitCalc`
//! formula (Bash and others), a skill level that is not exact where `LevToHit` matters, op 6 / 7 sources, an input
//! that is a hidden passive (`character_stats`), a negative result (its display), and whether the `descatt`
//! handlers 1..=5 differ in what they add.

use std::collections::{BTreeMap, BTreeSet};

use d2r_ui::character_panel::resistance_sources::{Layer, OpRules, Sources, StatValue};

use crate::character_defense::apply_ratio;
use crate::live_items::Place;
use crate::resistance_items::{item_groups, item_layer, Held, ItemRules};

use crate::weapon_mastery::{Inputs as MasteryInputs, THROW};

use SkillLevel::{AtLeastOne, Exact};

pub const CHARSTATS: &str = "data/global/excel/charstats.txt";

pub const DEXTERITY: u16 = 2;
pub const TOHIT: u16 = 19;
pub const ITEM_TOHIT_PERCENT: u16 = 119;
pub const MASTERY_MELEE_TH: u16 = 342;
pub const MASTERY_THROW_TH: u16 = 345;

/// Body locations of the two arms (right, left); the weapon switch (11, 12) never merges.
const ARMS: [u8; 2] = [4, 5];

/// The skills.txt columns of one skill that the rating reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkillToHit {
    pub to_hit: i32,
    pub lev_to_hit: i32,
    /// `ToHitCalc` is set: a skill formula (not ported).
    pub calc: bool,
    /// `Kick`: the arm weapons do not merge for the attack.
    pub kick: bool,
}

/// What the client knows of a skill's current level (`d2_gs::skill_packets::Effective`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkillLevel {
    /// Hard rank + a current bonus.
    Exact(i32),
    /// The hard rank is above 0 but the bonus is not current.
    AtLeastOne,
    Unknown,
}

/// The table facts of the rating, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttackRules {
    /// charstats.txt `ToHitFactor` by class (playerclass.txt order, `Expansion` row skipped).
    pub to_hit_factor: Vec<i32>,
    pub skills: BTreeMap<u16, SkillToHit>,
}

pub(crate) fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

impl AttackRules {
    /// Columns by name: charstats.txt `ToHitFactor`; skills.txt `*Id`, `ToHit`, `LevToHit`, `ToHitCalc`, `Kick`.
    /// An empty number cell reads as 0, as the game's table loader does.
    pub fn parse(charstats_txt: &str, skills_txt: &str) -> Result<Self, String> {
        let (h, r) = rows(charstats_txt);
        let factor = h.iter().position(|c| *c == "ToHitFactor").ok_or("charstats.txt has no `ToHitFactor` column")?;
        let to_hit_factor = r
            .iter()
            .filter(|row| row.first().copied() != Some("Expansion"))
            .map(|row| row.get(factor).copied().unwrap_or("").parse::<i32>().unwrap_or(0))
            .collect();
        let (h, r) = rows(skills_txt);
        let col = |n: &str| h.iter().position(|c| *c == n).ok_or_else(|| format!("skills.txt has no `{n}` column"));
        let (id, to_hit, lev, calc, kick) = (col("*Id")?, col("ToHit")?, col("LevToHit")?, col("ToHitCalc")?, col("Kick")?);
        let mut skills = BTreeMap::new();
        for row in &r {
            let cell = |c: usize| row.get(c).copied().unwrap_or("");
            let num = |c: usize| cell(c).parse::<i32>().unwrap_or(0);
            if let Ok(skill) = cell(id).parse::<u16>() {
                skills.entry(skill).or_insert(SkillToHit { to_hit: num(to_hit), lev_to_hit: num(lev), calc: !cell(calc).is_empty(), kick: num(kick) != 0 });
            }
        }
        Ok(Self { to_hit_factor, skills })
    }
}

/// Base attack rating from unit totals and the class factor.
pub fn units_get_attack_rate(tohit: i32, dexterity: i32, to_hit_factor: i32) -> i32 {
    tohit + 5 * (dexterity - 7) + to_hit_factor
}

/// Resolve the skill bonus only when the known level information determines it.
pub fn skill_to_hit_factor(s: &SkillToHit, level: SkillLevel) -> Result<i32, String> {
    if s.calc {
        return Err("skills.txt ToHitCalc is a skill formula (not ported)".into());
    }
    match level {
        Exact(l) if l > 0 => Ok(s.to_hit + (l - 1) * s.lev_to_hit),
        Exact(_) => Ok(0),
        _ if s.to_hit == 0 && s.lev_to_hit == 0 => Ok(0),
        AtLeastOne if s.lev_to_hit == 0 => Ok(s.to_hit),
        _ => Err("skill level not exact (bonus not current)".into()),
    }
}

/// The player's total of `stat` from base, states and the items layer read for `stat` and its op sources.
pub(crate) fn total(base: &[StatValue], states: &[StatValue], held: &[Held], items: &ItemRules, ops: &OpRules, level: Option<i32>, stat: u16) -> Result<i32, String> {
    let inputs = ops.inputs(stat);
    let items = crate::resistance_items::item_layer_with_unit(base, states, held, items, level, &|id| inputs.contains(&id));
    if let Layer::Unknown(why) = &items {
        return Err(format!("stat {stat}: items: {why}"));
    }
    let sources = Sources { base: Layer::Known(base.to_vec()), items, states: Layer::Known(states.to_vec()), level };
    sources.reduce_stats(Some(ops), &[stat]).get(&stat).copied().flatten().ok_or_else(|| format!("stat {stat}: total not known"))
}

fn is_arm(h: &Held) -> bool {
    matches!(h.place, Place::Equipped(slot) if ARMS.contains(&slot))
}

/// Mastery lives on the confirmed state lists, separate from ordinary layer-zero totals.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mastery_bonus(
    mastery: Option<&MasteryInputs<'_>>, skill: u16, weapon: &Held, stats: [u16; 2],
    base: &[StatValue], states: &[StatValue], held: &[Held], items: &ItemRules, ops: &OpRules,
    level: Option<i32>,
) -> Result<i32, String> {
    let count = stats.map(|stat| states.iter().filter(|value| value.stat == stat).count());
    if mastery.is_some_and(|inputs| inputs.missing_claw_state(skill, weapon)) {
        return Err("Claw Mastery: no current typed state for the equipped claw".into());
    }
    let has_mastery = count != [0, 0] || mastery.is_some_and(MasteryInputs::has_passive_state);
    let known = |states| {
        for stat in stats {
            if total(base, states, held, items, ops, level, stat)? != 0 {
                return Err(format!("stat {stat}: unsupported mastery source"));
            }
        }
        Ok(())
    };
    if !has_mastery {
        known(states)?;
        return Ok(0);
    }
    let other: Vec<_> = states.iter().copied().filter(|value| !stats.contains(&value.stat)).collect();
    known(&other)?;
    // The existing per-hand item merge supports only one weapon. An inactive second weapon
    // must not be passed off as a supported hand arrangement.
    if held.iter().filter(|item| is_arm(item)).any(|item| {
        item.id != weapon.id && item.types.is_none_or(|types| types.weapon)
    }) {
        return Err("weapon mastery: unsupported arm weapon arrangement".into());
    }
    mastery.and_then(|m| m.bonus(skill, weapon, stats, count))
        .ok_or_else(|| "weapon mastery: unconfirmed item type, action, or state stat".into())
}

/// The sheet attack rating of `skill` (module note). `class`: playerclass.txt id; `dex_min`: dexterity's
/// (`MinAccr`, `ValShift`) when `fMin` is set (`character_defense::DefenseRules::dex_min`).
#[allow(clippy::too_many_arguments)]
pub fn attack_rating(
    mastery: Option<&MasteryInputs<'_>>,
    rules: &AttackRules,
    skill: u16,
    skill_level: SkillLevel,
    class: Option<u8>,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    items: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
    dex_min: Option<(i32, u8)>,
) -> Result<u32, String> {
    let s = rules.skills.get(&skill).ok_or_else(|| format!("skill {skill} not in skills.txt"))?;
    let factor = class.and_then(|c| rules.to_hit_factor.get(usize::from(c)).copied()).ok_or("class ToHitFactor not known")?;
    // The arm items that merge: a weapon among them changes which stats count.
    let groups = item_groups(held, items, level, &|_| false, &|h: &Held| is_arm(h))?;
    let mut weapon = None;
    for (h, _) in groups.iter().filter(|(h, _)| is_arm(h)) {
        match h.types {
            Some(t) if t.weapon => {
                if h.secondary_weapon {
                    continue;
                }
                if weapon.replace(*h).is_some() {
                    return Err("two arm weapons: primary hand not selected".into());
                }
            }
            Some(_) => {}
            None => return Err(format!("item {}: item type unknown (weapon?)", h.id)),
        }
    }
    if weapon.is_some() && s.kick {
        return Err("a kick with an arm weapon: its damagerelated stats do not merge (not ported)".into());
    }
    if skill == THROW && weapon.is_none() && mastery.is_some_and(MasteryInputs::has_passive_state) {
        return Err("Throw: no confirmed active weapon".into());
    }
    let mut inputs = vec![DEXTERITY, TOHIT, ITEM_TOHIT_PERCENT];
    if weapon.is_some() {
        inputs.extend([MASTERY_MELEE_TH, MASTERY_THROW_TH]);
    }
    let op_sources: Vec<u16> = ops.stats.iter().filter(|(_, o)| o.targets.iter().any(|t| inputs.contains(t))).map(|(&id, _)| id).collect();
    if let Some(stat) = inputs.iter().chain(&op_sources).find(|s| hidden.contains(*s)) {
        return Err(format!("stat {stat} is a hidden passive (nosend state; weapon masteries)"));
    }
    let mastery_pct = match weapon {
        Some(weapon) => mastery_bonus(
            mastery, skill, weapon, [MASTERY_MELEE_TH, MASTERY_THROW_TH], base, states, held, items, ops, level,
        )?,
        None => 0,
    };
    let mut dexterity = total(base, states, held, items, ops, level, DEXTERITY)?;
    if let Some((min, shift)) = dex_min {
        if dexterity != 0 && dexterity < min {
            dexterity = min << shift;
        }
    }
    let ar = units_get_attack_rate(total(base, states, held, items, ops, level, TOHIT)?, dexterity, factor);
    let pct = mastery_pct + skill_to_hit_factor(s, skill_level)? + total(base, states, held, items, ops, level, ITEM_TOHIT_PERCENT)?;
    let rating = ar + apply_ratio(ar, pct, 100);
    u32::try_from(rating).map_err(|_| format!("negative attack rating {rating}: its display is UNRESOLVED"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_items::InstanceTail;
    use crate::resistance_items::Types;
    use d2r_assets::item_catalog::{WireNames, WireRow};
    use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
    use d2_items::items::{ItemFlags, ItemQuality, ItemTail, StatLists};

    /// Installed rows (itemstatcost.txt, host 3.3.93847), trimmed to the columns read.
    const ISC: &str = "Stat\t*ID\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                       dexterity\t2\t0\t\t\t\t\t\t\n\
                       level\t12\t0\t\t\t\t\t\t\n\
                       tohit\t19\t0\t\t\t\t\t\t\n\
                       item_tohit_percent\t119\t0\t\t\t\t\t\t\n\
                       item_tohit_perlevel\t224\t0\t2\t1\tlevel\ttohit\t\t\n\
                       item_tohitpercent_perlevel\t225\t0\t2\t1\tlevel\titem_tohit_percent\t\t\n\
                       item_tohit_bytime\t278\t0\t6\t\t\ttohit\t\t\n\
                       passive_mastery_melee_th\t342\t0\t\t\t\t\t\t\n\
                       passive_mastery_throw_th\t345\t0\t\t\t\t\t\t\n";
    /// Installed charstats.txt `ToHitFactor` (Amazon .. Assassin, Warlock) with the separator row.
    const CHARSTATS_TXT: &str = "class\tToHitFactor\nAmazon\t5\nSorceress\t-15\nNecromancer\t-10\nPaladin\t20\nBarbarian\t20\nExpansion\t\nDruid\t5\nAssassin\t15\nWarlock\t5\n";
    /// Installed skills.txt rows, trimmed to the columns read.
    const SKILLS_TXT: &str = "skill\t*Id\tToHit\tLevToHit\tToHitCalc\tKick\n\
                              Attack\t0\t\t\t\t\n\
                              Kick\t1\t\t\t\t1\n\
                              Jab\t10\t10\t9\t\t\n\
                              Zeal\t106\t10\t10\t\t\n\
                              Bash\t126\t\t\t15+lvl*5+skill('Concentrate'.blvl)*par7\t\n\
                              Sacrifice\t96\t20\t7\t\t\n";

    fn s(stat: u16, value: i32) -> StatValue {
        StatValue { stat, param: 0, value }
    }

    fn item(lists: Vec<(u16, i64)>) -> InstanceTail {
        let stats = ItemStats {
            lists: vec![StatList { kind: StatListKind::Base, stats: lists.into_iter().map(|(id, value)| ItemStat { id, param: 0, value, val_shift: 0 }).collect(), complete: true }],
            stop: None,
            end_bit: Some(100),
            trailing_bits: Some(2),
        };
        let tail = ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() };
        InstanceTail::Decoded { item_level: 30, sockets_filled: 0, tail, stats }
    }

    fn held<'a>(id: u32, slot: u8, weapon: bool, flags: u32, tail: &'a InstanceTail) -> Held<'a> {
        Held {
            id,
            code: Some("xyz"),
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
    fn formula_pieces_match_the_original() {
        // dexterity 25, tohit 0, Paladin 20: 0 + 5 * 18 + 20 = 110
        assert_eq!(units_get_attack_rate(0, 25, 20), 110);
        assert_eq!(units_get_attack_rate(0, 15, -15), 25, "Sorceress");
        let zeal = SkillToHit { to_hit: 10, lev_to_hit: 10, ..Default::default() };
        assert_eq!(skill_to_hit_factor(&zeal, Exact(5)), Ok(50));
        assert_eq!(skill_to_hit_factor(&zeal, Exact(0)), Ok(0), "level 0: no factor");
        assert!(skill_to_hit_factor(&zeal, AtLeastOne).is_err());
        assert_eq!(skill_to_hit_factor(&SkillToHit { to_hit: 20, ..Default::default() }, AtLeastOne), Ok(20), "LevToHit 0");
        assert_eq!(skill_to_hit_factor(&SkillToHit::default(), SkillLevel::Unknown), Ok(0), "Attack: no factor at any level");
        assert!(skill_to_hit_factor(&SkillToHit { calc: true, ..Default::default() }, Exact(3)).is_err());
    }

    #[test]
    fn rules_from_installed_columns() {
        let r = AttackRules::parse(CHARSTATS_TXT, SKILLS_TXT).unwrap();
        assert_eq!(r.to_hit_factor, [5, -15, -10, 20, 20, 5, 15, 5], "Expansion row skipped");
        assert_eq!(r.skills[&106], SkillToHit { to_hit: 10, lev_to_hit: 10, calc: false, kick: false });
        assert!(r.skills[&126].calc && r.skills[&1].kick);
        assert!(AttackRules::parse("class\n", SKILLS_TXT).unwrap_err().contains("ToHitFactor"));
    }

    #[test]
    fn attack_rating_from_items_states_and_the_skill() {
        let rules = AttackRules::parse(CHARSTATS_TXT, SKILLS_TXT).unwrap();
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        // Paladin (3), level 20, dexterity 25, base tohit 0
        let base = [s(12, 20), s(2, 25)];
        let sword = item(vec![(19, 30), (119, 20)]);
        let shield = item(vec![(19, 10)]);
        let ring = item(vec![(224, 2)]);
        let gear = [held(1, 4, true, ID, &sword), held(2, 5, false, ID, &shield), held(3, 7, false, ID, &ring)];
        let ar = |skill: u16, lvl: SkillLevel, states: &[StatValue], gear: &[Held]| {
            attack_rating(None, &rules, skill, lvl, Some(3), &base, states, gear, &items, &ops, Some(20), &none, Some((1, 0)))
        };
        // tohit 30 + 10 + (20 * 2 >> 1 = 20) = 60; ar = 60 + 90 + 20 = 170; Zeal level 5: 50 % + 20 % = 70 %:
        // 170 + 170 * 70 / 100 = 289
        assert_eq!(ar(106, Exact(5), &[], &gear[..]), Ok(289));
        // a state (Fanaticism-like) with item_tohit_percent 40: 170 + 170 * 110 / 100 = 357
        assert_eq!(ar(106, Exact(5), &[s(119, 40)][..], &gear[..]), Ok(357));
        // Attack (no ToHit) at any level: 170 + 34 = 204
        assert_eq!(ar(0, SkillLevel::Unknown, &[], &gear[..]), Ok(204));
        // a broken sword does not merge: tohit 30, pct 0 -> 30 + 90 + 20 = 140
        let broken = [held(1, 4, true, ID | ItemFlags::BROKEN, &sword), held(2, 5, false, ID, &shield), held(3, 7, false, ID, &ring)];
        assert_eq!(ar(0, SkillLevel::Unknown, &[], &broken[..]), Ok(140));
        // a kick without a weapon is known; with one it is not
        assert_eq!(ar(1, Exact(1), &[], &broken[..]), Ok(140));
        assert!(ar(1, Exact(1), &[], &gear[..]).is_err());
        // unknown: two weapons, a formula (Bash), an inexact level with LevToHit, an op 6 source, a hidden or
        // present mastery with a weapon, an unknown arm item type, an unknown class, a negative result
        let two = [held(1, 4, true, ID, &sword), held(2, 5, true, ID, &shield)];
        assert!(ar(106, Exact(5), &[], &two[..]).is_err());
        assert!(ar(126, Exact(5), &[], &gear[..]).is_err());
        assert!(ar(106, AtLeastOne, &[], &gear[..]).is_err());
        assert!(ar(106, Exact(5), &[s(278, 8)][..], &gear[..]).is_err());
        assert!(ar(106, Exact(5), &[s(342, 30)][..], &gear[..]).is_err());
        let hidden = BTreeSet::from([MASTERY_MELEE_TH]);
        assert!(attack_rating(None, &rules, 106, Exact(5), Some(3), &base, &[], &gear, &items, &ops, Some(20), &hidden, Some((1, 0))).is_err());
        // without a weapon the mastery input does not apply
        assert_eq!(attack_rating(None, &rules, 0, Exact(1), Some(3), &base, &[], &broken, &items, &ops, Some(20), &hidden, Some((1, 0))), Ok(140));
        let mut untyped = held(1, 4, true, ID, &sword);
        untyped.types = None;
        assert!(ar(0, Exact(1), &[], &[untyped][..]).is_err());
        assert!(attack_rating(None, &rules, 0, Exact(1), None, &base, &[], &gear, &items, &ops, Some(20), &none, Some((1, 0))).is_err());
        // Sorceress (1), dexterity 1, no gear: 5 * -6 - 15 = -45
        assert!(attack_rating(None, &rules, 0, Exact(1), Some(1), &[s(12, 1), s(2, 1)], &[], &[], &items, &ops, Some(1), &none, Some((1, 0))).is_err());
    }

    #[test]
    fn armed_rating_reads_the_server_mastery_layer() {
        use crate::weapon_mastery::tests::{authored_rules, barbarian_states, chain, AXE, BLUN, DAGGER, POLE, SPEA, SWOR, SWORD, THRO};
        use crate::weapon_mastery::ClawContext;
        let rules = AttackRules::parse(CHARSTATS_TXT, SKILLS_TXT).unwrap();
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        let base = [s(12, 99), s(2, 25)];
        let mastery_rules = authored_rules();
        let unit = barbarian_states([SWOR, AXE, BLUN, POLE, THRO, SPEA]);
        let states: Vec<StatValue> = unit.stats().unwrap().iter().map(|v| StatValue { stat: v.stat, param: v.param, value: v.value }).collect();
        let is_type = |id: u32, code: &str| chain(id).map(|c| c.contains(&code));
        let primary_type = |id: u32| chain(id).map(|c| c[0]);
        let mastery = MasteryInputs { claw: ClawContext::Outside, rules: Some(&mastery_rules), states: Some(&unit), primary_type: &primary_type, is_type: &is_type, current_weapon: true };
        let blade = item(vec![(19, 30), (119, 20)]);
        // Barbarian (4): tohit 30 + 5 * 18 + 20 = 140
        let ar = |gear: &[Held]| attack_rating(Some(&mastery), &rules, 0, Exact(1), Some(4), &base, &states, gear, &items, &ops, Some(99), &none, Some((1, 0)));
        // the sword layer: 180 % + 20 % -> 140 + 280 = 420
        assert_eq!(ar(&[held(SWORD, 4, true, ID, &blade)]), Ok(420));
        // a dagger has no mastery on that layer: 20 % -> 168
        assert_eq!(ar(&[held(DAGGER, 4, true, ID, &blade)]), Ok(168));
        // unarmed: 0 + 90 + 20 = 110, no mastery
        assert_eq!(ar(&[]), Ok(110));
        // the weapon switch slots never merge
        assert_eq!(ar(&[held(SWORD, 11, true, ID, &blade)]), Ok(110));
        // installed layers on the wire are not confirmed: blank
        let installed = barbarian_states([12, AXE, BLUN, POLE, THRO, SPEA]);
        let mastery = MasteryInputs { states: Some(&installed), ..mastery };
        assert!(attack_rating(Some(&mastery), &rules, 0, Exact(1), Some(4), &base, &states, &[held(SWORD, 4, true, ID, &blade)], &items, &ops, Some(99), &none, Some((1, 0))).is_err());
    }

    #[test]
    fn dual_wield_excludes_secondary_damage_related_stats_and_keeps_attributes() {
        let isc = "Stat\t*ID\tValShift\tdamagerelated\top\top param\top base\top stat1\top stat2\top stat3\n\
                   dexterity\t2\t0\t0\t\t\t\t\t\t\n\
                   level\t12\t0\t0\t\t\t\t\t\t\n\
                   tohit\t19\t0\t1\t\t\t\t\t\t\n\
                   item_tohit_percent\t119\t0\t1\t\t\t\t\t\t\n";
        let rules = AttackRules::parse(CHARSTATS_TXT, SKILLS_TXT).unwrap();
        let ops = OpRules::parse_for(isc, |_| true).unwrap();
        let items = ItemRules::parse(isc, |_| None);
        let base = [s(12, 20), s(2, 25)];
        let primary = item(vec![(19, 40)]);
        let secondary = item(vec![(19, 200), (119, 50), (2, 10)]);
        let mut offhand = held(2, 5, true, ID, &secondary);
        offhand.secondary_weapon = true;
        let gear = [held(1, 4, true, ID, &primary), offhand];
        // Barbarian (4): dex = 25 + 10 = 35 -> 5 * 28 = 140; tohit = 40 (offhand 200 & 50% ignored); +20 factor = 200.
        assert_eq!(attack_rating(None, &rules, 0, Exact(1), Some(4), &base, &[], &gear, &items, &ops, Some(20), &BTreeSet::new(), Some((1, 0))), Ok(200));
    }
}
