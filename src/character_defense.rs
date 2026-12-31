//! Character sheet defense uses the same confirmed inputs as `resistance_feed` (join status, base attributes,
//! states and items). Leave the box blank when inputs are unknown or a rule is unsupported.
//!
//! Classic defense assumptions, with D2R parity unconfirmed
//!
//! - Start with `flat = DEX / 4 + ARMORCLASS`. Add `flat * pct / 100`, dividing by -100 when `flat <= 0`
//!   and truncating toward zero. The percentage includes `item_armor_percent` and `skill_armor_percent`.
//!   Holy Shield's `calc1` with a shield equipped is unresolved. Apply `armor_override_percent` to the subtotal.
//! - Armor starts with [`base_armor_class`] from `ItemTail::armor_class` after removing `Save Add`.
//!   Each packet stat list contributes its own flat `armorclass`. Then apply the itemstatcost.txt operations.
//!   - Op 13 (`item_armor_percent`) adds `apply_ratio(base, sum, 100)` on items only.
//!   - op 4 (`item_armor_perlevel`, `op base` level): `(level >> shift) * sum >> op param` while the item list hangs
//!     on a player whose level is above 0; op 5 (`item_armorpercent_perlevel`) adds that value as a percentage;
//!   - any other op row with a nonzero source (op 6 / 7 by time) is not ported: the defense stays unknown.
//! - **Propagation**. The `item_armor_percent` of an item with a base defense stays local to that item; without one it
//!   joins the player's own, with base, state and set values. A table with op 1 applies the player's percentage to the
//!   merged `armorclass` and consumes it; with op 13 it joins the skill percentage.
//! - **Merging**: only items that merge count (`resistance_items`): equipped outside the weapon switch, not broken,
//!   not `NOEQUIP`, identified; charms in the grid with their level; socket fillers through their parent.
//! - A nonzero dexterity total below `MinAccr` reads as `MinAccr << ValShift` when `fMin`
//!   is set (installed dexterity: fMin 1, MinAccr 1).
//! - Deferred (unknown): Holy Shield active (its `calc1` is a skill formula), an op row other than 1 / 13 / 4 / 5 on any
//!   source, an input stat that is a hidden passive (`character_stats`), a stat with a nonzero param.

use std::collections::BTreeSet;

use d2r_ui::character_panel::resistance_sources::{OpRules, StatValue, LEVEL};

use crate::character_attack::total;
use crate::resistance_items::{base_armor_class, item_groups, set_bonuses, Held, ItemRules};

pub const DEXTERITY: u16 = 2;
pub const ARMORCLASS: u16 = 31;
pub const ITEM_ARMOR_PERCENT: u16 = 16;
pub const SKILL_ARMOR_PERCENT: u16 = 171;
pub const ARMOR_OVERRIDE_PERCENT: u16 = 182;

/// The table facts of the formula, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefenseRules {
    /// Whether `states.txt` was parsed with its `state` and `*ID` columns.
    pub states_loaded: bool,
    /// states.txt `*ID` of `holyshield`; `None` when the table defines no such state.
    pub holy_shield: Option<u16>,
    /// Dexterity's (`MinAccr`, `ValShift`) when `fMin` is set.
    pub dex_min: Option<(i32, u8)>,
}

fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

fn cell<'a>(row: &[&'a str], col: Option<usize>) -> &'a str {
    col.and_then(|c| row.get(c).copied()).unwrap_or("")
}

impl DefenseRules {
    /// Columns by name: itemstatcost.txt `*ID`, `fMin`, `MinAccr`, `ValShift`; states.txt `state`, `*ID`.
    pub fn parse(itemstatcost: &str, states_txt: &str) -> Self {
        let (h, r) = rows(itemstatcost);
        let c = |n: &str| h.iter().position(|x| x.eq_ignore_ascii_case(n));
        let (id, fmin, accr, shift) = (c("*ID"), c("fMin"), c("MinAccr"), c("ValShift"));
        let dex_min = r.iter().find(|row| cell(row, id).parse::<u16>().ok() == Some(DEXTERITY)).and_then(|row| {
            (cell(row, fmin) == "1").then(|| (cell(row, accr).parse::<i32>().unwrap_or(0), cell(row, shift).parse::<u8>().unwrap_or(0)))
        });
        let (h, r) = rows(states_txt);
        let c = |n: &str| h.iter().position(|x| x.eq_ignore_ascii_case(n));
        let (state, sid) = (c("state"), c("*ID"));
        let states_loaded = state.is_some() && sid.is_some();
        let holy_shield = r.iter().find(|row| cell(row, state) == "holyshield").and_then(|row| cell(row, sid).parse::<u16>().ok());
        DefenseRules { states_loaded, holy_shield, dex_min }
    }
}

/// Integer `value * mult / div` with size-dependent rounding, as in `d2r_bestiary::stats::apply_ratio`.
pub fn apply_ratio(value: i32, mult: i32, div: i32) -> i32 {
    if div == 0 {
        return 0;
    }
    if value <= 0x10_0000 {
        if mult <= 0x1_0000 {
            return ((mult as u32).wrapping_mul(value as u32) as i32).wrapping_div(div);
        }
        if div <= (mult >> 4) {
            return (value as u32).wrapping_mul(mult.wrapping_div(div) as u32) as i32;
        }
    } else if div <= (value >> 4) {
        return (mult as u32).wrapping_mul(value.wrapping_div(div) as u32) as i32;
    }
    (mult as i64 * value as i64 / div as i64) as i32
}

/// Defense from player totals, including the final override percentage.
pub fn units_get_defense(dexterity: i32, armorclass: i32, armor_percent: i32, override_percent: i32) -> i32 {
    let flat = dexterity / 4 + armorclass;
    let bonus = if flat <= 0 { flat * armor_percent / -100 } else { flat * armor_percent / 100 };
    let total = bonus + flat;
    if override_percent == 0 { total } else { total + apply_ratio(total, override_percent, 100) }
}

fn sum(stats: &[StatValue], stat: u16) -> Result<i32, String> {
    let mut total = 0i32;
    for s in stats.iter().filter(|s| s.stat == stat) {
        if s.param != 0 {
            return Err(format!("stat {stat} with param {}", s.param));
        }
        total = total.checked_add(s.value).ok_or_else(|| format!("stat {stat} overflows"))?;
    }
    Ok(total)
}

/// One merging item's `armorclass` total (module note: base, flat lists, op 13, op 4).
fn item_armorclass(h: &Held, stats: &[StatValue], ops: &OpRules, level: Option<i32>) -> Result<i32, String> {
    let base = base_armor_class(h)?;
    let mut ac = base.checked_add(sum(stats, ARMORCLASS)?).ok_or("armor class overflows")?;
    for (&id, op) in ops.stats.iter().filter(|(_, o)| o.targets.contains(&ARMORCLASS)) {
        let v = sum(stats, id)?;
        if v == 0 {
            continue;
        }
        match (op.op, op.base) {
            (13, _) => ac += apply_ratio(base, v, 100),
            (1, _) if id == ITEM_ARMOR_PERCENT => ac += apply_ratio(base, v, 100),
            (4, Some((LEVEL, shift))) => {
                let level = level.ok_or_else(|| format!("item {}: stat {id} needs the character level", h.id))?;
                let l = level >> shift;
                if l > 0 {
                    ac += (l * v) >> op.param;
                }
            }
            (5, Some((LEVEL, shift))) => {
                let level = level.ok_or_else(|| format!("item {}: stat {id} needs the character level", h.id))?;
                ac += apply_ratio(base, ((level >> shift).max(0) * v) >> op.param, 100);
            }
            _ => return Err(format!("item {}: stat {id} (op {}) on armor class is not ported", h.id, op.op)),
        }
    }
    Ok(ac)
}

/// The character sheet defense (module note). `holy_shield_on`: whether the player has the `holyshield` state.
#[allow(clippy::too_many_arguments)]
pub fn defense(
    rules: &DefenseRules,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    items: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
    holy_shield_on: impl Fn(u16) -> bool,
) -> Result<i32, String> {
    if !rules.states_loaded {
        return Err("states.txt not read".into());
    }
    if rules.holy_shield.is_some_and(holy_shield_on) {
        return Err("Holy Shield is on: its calc1 is a skill formula (not ported)".into());
    }
    let ac_ops: Vec<u16> = ops.stats.iter().filter(|(_, o)| o.targets.contains(&ARMORCLASS)).map(|(&id, _)| id).collect();
    let inputs = [DEXTERITY, ARMORCLASS, ITEM_ARMOR_PERCENT, SKILL_ARMOR_PERCENT, ARMOR_OVERRIDE_PERCENT];
    let mut all_inputs: BTreeSet<u16> = inputs.into_iter().chain(ac_ops.iter().copied()).collect();
    for stat in inputs {
        all_inputs.extend(ops.inputs(stat));
    }
    if let Some(s) = all_inputs.iter().find(|s| hidden.contains(*s)) {
        return Err(format!("stat {s} is a hidden passive (nosend state)"));
    }
    for &id in &ac_ops {
        let op = ops.stats[&id].op;
        if !(op == 13 || (id == ITEM_ARMOR_PERCENT && op == 1)) && (sum(base, id)? != 0 || sum(states, id)? != 0) {
            return Err(format!("stat {id} (op {op}) on the player is not ported"));
        }
    }
    let relevant = |id: u16| id == ARMORCLASS || ac_ops.contains(&id);
    let groups = item_groups(held, items, level, &relevant, &|h: &Held| base_armor_class(h) != Ok(0))?;
    let sets = set_bonuses(held, items, &|id| relevant(id) || id == ITEM_ARMOR_PERCENT)?;
    let mut armorclass = 0i32;
    let mut item_pct = 0i32;
    for own in [base, states, &sets] {
        armorclass = armorclass.checked_add(sum(own, ARMORCLASS)?).ok_or("armor class overflows")?;
        item_pct = item_pct.checked_add(sum(own, ITEM_ARMOR_PERCENT)?).ok_or("armor percent overflows")?;
    }
    for (h, stats) in &groups {
        let own = item_armorclass(h, stats, ops, level)?;
        armorclass = armorclass.checked_add(own).ok_or("armor class overflows")?;
        if base_armor_class(h)? == 0 {
            item_pct = item_pct.checked_add(sum(stats, ITEM_ARMOR_PERCENT)?).ok_or("armor percent overflows")?;
        }
    }
    if armorclass != 0 && ops.stats.get(&ITEM_ARMOR_PERCENT).is_some_and(|op| op.op == 1) {
        armorclass += apply_ratio(armorclass, item_pct, 100);
        item_pct = 0;
    }
    let total = |stat| total(base, states, held, items, ops, level, stat);
    let mut dexterity = total(DEXTERITY)?;
    if let Some((min, shift)) = rules.dex_min {
        if dexterity != 0 && dexterity < min {
            dexterity = min << shift;
        }
    }
    let skill_pct = total(SKILL_ARMOR_PERCENT)?;
    let over = total(ARMOR_OVERRIDE_PERCENT)?;
    Ok(units_get_defense(dexterity, armorclass, item_pct + skill_pct, over))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_items::{InstanceTail, Place};
    use crate::resistance_items::Types;
    use d2r_assets::item_catalog::{WireNames, WireRow};
    use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
    use d2_items::items::{ItemFlags, ItemQuality, ItemTail, StatLists, TailField};

    /// Installed op rows targeting armorclass (itemstatcost.txt, host 3.3.93847), names and columns as installed.
    const ISC: &str = "Stat\t*ID\tValShift\tfMin\tMinAccr\top\top param\top base\top stat1\top stat2\top stat3\n\
                       dexterity\t2\t0\t1\t1\t\t\t\t\t\t\n\
                       level\t12\t0\t\t\t\t\t\t\t\t\n\
                       item_armor_percent\t16\t0\t\t\t13\t\t\tarmorclass\t\t\n\
                       armorclass\t31\t0\t\t\t\t\t\t\t\t\n\
                       skill_armor_percent\t171\t0\t\t\t\t\t\t\t\t\n\
                       armor_override_percent\t182\t0\t\t\t\t\t\t\t\t\n\
                       item_armor_perlevel\t214\t0\t\t\t4\t3\tlevel\tarmorclass\t\t\n\
                       item_armorpercent_perlevel\t215\t0\t\t\t5\t3\tlevel\tarmorclass\t\t\n";
    const STATES: &str = "state\t*ID\nnone\t0\nholyshield\t101\n";

    fn s(stat: u16, value: i32) -> StatValue {
        StatValue { stat, param: 0, value }
    }

    fn armor(ac: i64, lists: Vec<(StatListKind, Vec<(u16, i64)>)>) -> InstanceTail {
        let stats = ItemStats {
            lists: lists
                .into_iter()
                .map(|(kind, v)| StatList { kind, stats: v.into_iter().map(|(id, value)| ItemStat { id, param: 0, value, val_shift: 0 }).collect(), complete: true })
                .collect(),
            stop: None,
            end_bit: Some(100),
            trailing_bits: Some(2),
        };
        let tail = ItemTail { armor_class: TailField::Value(ac), stat_lists: StatLists::Present, ..ItemTail::default() };
        InstanceTail::Decoded { item_level: 30, sockets_filled: 0, tail, stats }
    }

    fn held<'a>(id: u32, place: Place, flags: u32, tail: &'a InstanceTail) -> Held<'a> {
        Held {
            id,
            code: Some("xyz"),
            place,
            flags: Some(ItemFlags(flags)),
            quality: Some(ItemQuality::Magic),
            row: WireRow::NotDecoded,
            names: WireNames::Magic { prefix: 0, suffix: 0 },
            tail,
            types: Some(Types::default()),
            secondary_weapon: false,
        }
    }

    const ID: u32 = ItemFlags::IDENTIFIED;
    const NO: &[StatValue] = &[];

    #[test]
    fn units_get_defense_matches_the_original_branches() {
        // flat 40 / 4 + 100 = 110; 50 % = 55; override +20 % of 165 = 33
        assert_eq!(units_get_defense(40, 100, 50, 0), 165);
        assert_eq!(units_get_defense(40, 100, 50, 20), 198);
        // flat <= 0: the percent raises toward zero (magnitude): -10 * 50 / -100 = 5
        assert_eq!(units_get_defense(0, -10, 50, 0), -5);
        // truncation toward zero: 7 * 33 / 100 = 2
        assert_eq!(units_get_defense(0, 7, 33, 0), 9);
        assert_eq!(apply_ratio(165, 20, 100), 33);
        assert_eq!(apply_ratio(-7, 50, 100), -3);
    }

    #[test]
    fn rules_from_installed_columns() {
        let r = DefenseRules::parse(ISC, STATES);
        assert_eq!(r, DefenseRules { states_loaded: true, holy_shield: Some(101), dex_min: Some((1, 0)) });
        let no_hs = DefenseRules::parse(ISC, "state\t*ID\nnone\t0\n");
        assert_eq!((no_hs.states_loaded, no_hs.holy_shield), (true, None));
        assert!(!DefenseRules::default().states_loaded);
    }

    #[test]
    fn defense_computes_when_states_table_omits_holyshield_and_armor_ed_uses_op_one() {
        let isc_op1 = ISC.replace("\t13\t", "\t1\t");
        let rules = DefenseRules::parse(&isc_op1, "state\t*ID\nnone\t0\n");
        let ops = OpRules::parse_for(&isc_op1, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        let base = [s(12, 1), s(2, 25)];
        assert_eq!(defense(&rules, &base, NO, &[], &items, &ops, Some(1), &none, |_| false), Ok(6));
        let body = armor(100, vec![(StatListKind::Base, vec![(16, 50)])]);
        let gear = [held(1, Place::Equipped(3), ID, &body)];
        // the armor: 100 + 50 %; the state's 20 % raises the merged 150 to 180, then dexterity adds 6
        assert_eq!(defense(&rules, &base, &[s(16, 20)], &gear, &items, &ops, Some(1), &none, |_| false), Ok(186));
        assert!(defense(&DefenseRules::default(), &base, NO, &[], &items, &ops, Some(1), &none, |_| false).is_err());
    }

    #[test]
    fn defense_from_items_states_and_dexterity() {
        let rules = DefenseRules::parse(ISC, STATES);
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let items = ItemRules::default();
        let none = BTreeSet::new();
        let off = |_: u16| false;
        // level 20, dexterity 25 (+5 from a ring list), body armor base 100 with +50 % ED, +15 flat and
        // item_armor_perlevel 8 (20 * 8 >> 3 = 20): 100 + 15 + 50 + 20 = 185
        let base = [s(12, 20), s(2, 25)];
        let body = armor(100, vec![(StatListKind::Base, vec![(16, 50), (31, 15), (214, 8)])]);
        let ring = armor(0, vec![(StatListKind::Base, vec![(2, 5)])]);
        let gear = [held(1, Place::Equipped(3), ID, &body), held(2, Place::Equipped(7), ID, &ring)];
        let d = |states: &[StatValue], gear: &[Held]| defense(&rules, &base, states, gear, &items, &ops, Some(20), &none, off);
        // flat = 30 / 4 + 185 = 192; the item's ED never reaches the player's percent
        assert_eq!(d(NO, &gear[..]), Ok(192));
        // a state with skill_armor_percent 30 (Frozen Armor) and item_armor_percent 10 (Iron Skin): 192 * 40 / 100 = 76
        assert_eq!(d(&[s(171, 30), s(16, 10)][..], &gear[..]), Ok(268));
        // broken, NOEQUIP, unidentified, on the weapon switch or in the stash: the armor adds nothing (flat 7)
        for (place, flags) in [
            (Place::Equipped(3), ID | ItemFlags::BROKEN),
            (Place::Equipped(3), ID | ItemFlags::NO_EQUIP),
            (Place::Equipped(3), 0),
            (Place::Equipped(11), ID),
            (Place::Stash { x: 0, y: 0 }, ID),
        ] {
            let off_body = [held(1, place, flags, &body), held(2, Place::Equipped(7), ID, &ring)];
            assert_eq!(d(NO, &off_body[..]), Ok(7), "{place:?} {flags:#x}");
        }
        // a weapon without a base defense passes its percentage to the player: flat 30 / 4 + 185 + 100 = 292, doubled
        let staff = armor(0, vec![(StatListKind::Base, vec![(16, 100), (31, 100)])]);
        let armed = [gear[0].clone(), gear[1].clone(), held(3, Place::Equipped(4), ID, &staff)];
        assert_eq!(d(NO, &armed[..]), Ok(584));
        // item_armorpercent_perlevel 8: 20 * 8 >> 3 = 20 % of the base
        let pct_level = armor(100, vec![(StatListKind::Base, vec![(215, 8)])]);
        assert_eq!(d(NO, &[held(1, Place::Equipped(3), ID, &pct_level)][..]), Ok(126));
        // unknown: an undecoded armor, flags unknown on an armor with base defense, Holy Shield on, a hidden input, an unknown level for the per-level row
        let cut = InstanceTail::NotDecoded;
        assert!(d(NO, &[held(1, Place::Equipped(3), ID, &cut)][..]).is_err());
        let mut no_flags = held(1, Place::Equipped(3), ID, &body);
        no_flags.flags = None;
        assert!(d(NO, &[no_flags][..]).is_err());
        assert!(defense(&rules, &base, &[], &gear, &items, &ops, Some(20), &none, |st| st == 101).is_err());
        assert!(defense(&rules, &base, &[], &gear, &items, &ops, Some(20), &BTreeSet::from([16]), off).is_err());
        assert!(defense(&rules, &base, &[], &gear, &items, &ops, None, &none, off).is_err());
        // With no gear, 25 dexterity gives 6 defense. Negative dexterity reads as MinAccr 1 and gives 0.
        assert_eq!(d(NO, &[][..]), Ok(6));
        assert_eq!(d(&[s(2, -30)][..], &[][..]), Ok(0));
    }

    #[test]
    fn defense_evaluates_non_level_op4_armor_override_from_item_and_state() {
        let isc = format!(
            "{ISC}item_skill_runemaster\t512\t0\t\t\t\t\t\t\t\t\n\
             item_rune_runemaster\t514\t0\t\t\t4\t5\titem_skill_runemaster\tarmor_override_percent\t\t\n"
        );
        let rules = DefenseRules::parse(&isc, STATES);
        let ops = OpRules::parse_for(&isc, |_| true).unwrap();
        let items = ItemRules::parse(&isc, |_| None);
        let none = BTreeSet::new();
        let off = |_: u16| false;
        let base = [s(12, 120), s(2, 0)];
        // One item with base AC 750, op-base 512 = 4, and op-4 source 514 = 32: (4 * 32) >> 5 = 4% override -> 780.
        let rw = armor(750, vec![(StatListKind::Base, vec![(512, 4), (514, 32)])]);
        let gear = [held(1, Place::Equipped(3), ID, &rw)];
        assert_eq!(defense(&rules, &base, NO, &gear, &items, &ops, Some(120), &none, off), Ok(780));
        // Passive state granting 512 = 8 combines with the item's 4 -> (12 * 32) >> 5 = 12% override -> 840.
        assert_eq!(defense(&rules, &base, &[s(512, 8)], &gear, &items, &ops, Some(120), &none, off), Ok(840));
        // Hidden op-base leaves defense unknown.
        assert!(defense(&rules, &base, NO, &gear, &items, &ops, Some(120), &BTreeSet::from([512]), off).is_err());
    }
}
