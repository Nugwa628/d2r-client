//! The items layer of the resistance sources (vigor-shock): which decoded item stat lists merge into the local
//! player, from the item packets (`live_items`, `d2_items::item_stats`) and installed tables. An item counts
//! only where its activation and its lists are known; anything genuinely unknown makes the whole layer unknown
//! (`character_panel::resistance_sources` never shows a partial total).
//!
//! Merge rules
//! - **Equipped** items in body locations 1..=10 merge. Inactive switch slots 11 and 12 do not.
//!   Exclude broken (durability 0), unidentified and `NOEQUIP` items (requirements unmet).
//!   We assume the last packet still has the current `NOEQUIP` flag. Resends are unverified.
//! - **Charms** of type `char` must be in the inventory grid, identified, intact, usable and within
//!   the player's level. Stash and cube items never merge.
//! - **Lists** include base and runeword stats. Set lists depend on the item's `add func` and a mask
//!   of equipped pieces from the same set, including switch slots and excluding broken and `NOEQUIP`
//!   items. Each bit is the piece's index within its set. For function 1, list i corresponds to the
//!   i-th other piece. Function 2 uses the first `popcount(mask) - 1` lists. Function 0 uses none.
//! - **Set bonuses** from sets.txt apply to player states `itemset1..6`. Resends after a count change
//!   are unverified and `itemset6` is `nosend`. Two or more pieces leave the layer unknown unless
//!   all overall set properties are disjoint from the requested stats. Six counted sets remain unknown.
//! - **Sockets** merge through the parent. Jewels carry their own lists. Gems and runes use gems.txt
//!   mods selected by the parent's `gemapplytype` (0 weapon, 1 helm, 2 shield). For a resistance input,
//!   properties.txt function 1 uses `min` when `min == max`, shifted by `ValShift`. Function 3 uses the
//!   previous value. Functions without a stat column write fixed stats ([`implicit_targets`]).
//!   Other contributions to a requested stat are unknown.
//! - **Armor base speed** (items, ZIP 47 drift): an armor.txt row's `speed` (0 / 5 / 10, body armor and shields
//!   alike) is the item's own stat 67 `velocitypercent` = -speed. The server sets it from the base row and never sends
//!   it (the 1.14d bitstream carries only the modifier lists), so the layer adds it for a merging item
//!   ([`ItemRules::base_speed`]). Sources: Maxroll "Run / Walk Mechanics" (body armor and shield speed penalty
//!   0 / -5 / -10, summed into the speed modifier) and the legacy code reconstruction in d2-server
//!   `item/generate.rs` (`VELOCITYPERCENT = -speed` on every armor). Unidentified or broken armor follows the
//!   merge rule above (HYPOTHESIS for its base speed, like its base defense).
//! - **Which lists may be read** at all is the shared rule of `live_items` ([`InstanceTail::own_stats`],
//!   sormastery61): complete lists followed by byte padding only.
//!
//! `relevant` names the requested stats: the resistance inputs for the sheet, or one Advanced Stats stat and the op
//! stats targeting it (`character_stats`), so an unknown that touches only other stats does not blank it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use d2r_assets::item_catalog::{WireNames, WireRow};
use d2r_ui::character_panel::resistance_sources::{Layer, StatValue};
use d2_items::item_stats::{ItemStats, StatListKind};
use d2_items::items::{ItemFlags, ItemQuality, StatLists, TailField};

use crate::live_items::{InstanceTail, OwnStats, Place};

const TABLES: [&str; 10] = [
    "data/global/excel/weapons.txt",
    "data/global/excel/armor.txt",
    "data/global/excel/misc.txt",
    "data/global/excel/setitems.txt",
    "data/global/excel/magicprefix.txt",
    "data/global/excel/magicsuffix.txt",
    "data/global/excel/uniqueitems.txt",
    "data/global/excel/gems.txt",
    "data/global/excel/properties.txt",
    "data/global/excel/sets.txt",
];

/// itemstatcost.txt ids the requirement check reads.
const ITEM_LEVELREQ: u16 = 92;
const ITEM_NONCLASSSKILL: u16 = 97;
const ITEM_SINGLESKILL: u16 = 107;

/// Item-type facts of one base row (`ItemEntry::is_type`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Types {
    pub charm: bool,
    pub gem: bool,
    pub rune: bool,
    /// itemtypes.txt `weap` (`character_attack`: arm weapons change which stats merge).
    pub weapon: bool,
}

/// One item the client holds, as this layer reads it.
#[derive(Clone, Debug)]
pub struct Held<'a> {
    pub id: u32,
    pub code: Option<&'a str>,
    pub place: Place,
    pub flags: Option<ItemFlags>,
    pub quality: Option<ItemQuality>,
    pub row: WireRow,
    pub names: WireNames,
    pub tail: &'a InstanceTail,
    /// `None`: no catalog row for the code.
    pub types: Option<Types>,
}

#[derive(Clone, Debug, Default)]
struct BaseRow {
    levelreq: i32,
    reqstr: i32,
    reqdex: i32,
    gem_apply: Option<u8>,
    /// armor.txt `speed` (the walk / run penalty); 0 for weapons and misc rows (weapons' `speed` is attack speed).
    armor_speed: i32,
}

#[derive(Clone, Debug)]
struct SetItem {
    set: String,
    /// Index inside its set; `None` past six items (the loader leaves it unassigned).
    index: Option<u8>,
    add_func: u8,
}

#[derive(Clone, Debug)]
struct AffixReq {
    levelreq: i32,
    /// `class` is set and `classlevelreq` differs: the requirement depends on the player's class.
    class_specific: bool,
}

#[derive(Clone, Debug)]
struct GemMod {
    code: String,
    param: i32,
    min: i32,
    max: i32,
}

/// The installed tables this layer reads; each one is `Err(why)` when it could not be read.
pub struct ItemRules {
    bases: Result<HashMap<String, BaseRow>, String>,
    set_items: Result<Vec<Option<SetItem>>, String>,
    prefixes: Result<Vec<AffixReq>, String>,
    suffixes: Result<Vec<AffixReq>, String>,
    uniques: Result<Vec<i32>, String>,
    /// By gem code: weapon, helm, shield mods.
    gems: Result<HashMap<String, [Vec<GemMod>; 3]>, String>,
    /// By property code: `(func, stat name)` slots.
    properties: Result<HashMap<String, Vec<(u8, String)>>, String>,
    /// Sets whose entire player-level bonus stat surface is known, including inactive tiers.
    set_bonus_stats: HashMap<String, BTreeSet<u16>>,
    /// itemstatcost.txt `Stat` name to `*ID` and `ValShift`.
    stats: HashMap<String, (u16, u8)>,
    stat_ids_lower: Arc<HashMap<String, u16>>,
    /// Every stat a gems.txt mod can write (explicit and implicit targets), for the Advanced Stats candidates.
    gem_stats: BTreeSet<u16>,
}

impl Default for ItemRules {
    fn default() -> Self {
        fn none<T>() -> Result<T, String> {
            Err("not read".to_owned())
        }
        ItemRules {
            bases: none(),
            set_items: none(),
            prefixes: none(),
            suffixes: none(),
            uniques: none(),
            gems: none(),
            properties: none(),
            set_bonus_stats: HashMap::new(),
            stats: HashMap::new(),
            stat_ids_lower: Arc::new(HashMap::new()),
            gem_stats: BTreeSet::new(),
        }
    }
}

/// A parsed tab-separated table: header names and data rows.
struct Tsv<'a> {
    header: Vec<&'a str>,
    rows: Vec<Vec<&'a str>>,
}

impl<'a> Tsv<'a> {
    fn parse(text: &'a str) -> Self {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let split = |l: &'a str| l.split('\t').map(str::trim).collect::<Vec<_>>();
        let header = lines.next().map(split).unwrap_or_default();
        Tsv { header, rows: lines.filter(|l| !l.trim().is_empty()).map(split).collect() }
    }
    fn col(&self, name: &str) -> Result<usize, String> {
        self.header.iter().position(|h| h.eq_ignore_ascii_case(name)).ok_or_else(|| format!("no `{name}` column"))
    }
    /// Data rows that are records (an `Expansion` separator row in column 0 is not).
    fn records(&self) -> impl Iterator<Item = &Vec<&'a str>> {
        self.rows.iter().filter(|r| r.first() != Some(&"Expansion"))
    }
}

fn cell<'a>(row: &[&'a str], col: usize) -> &'a str {
    row.get(col).copied().unwrap_or("")
}

/// An empty number cell is 0 (the game's table loader).
fn num(row: &[&str], col: usize) -> Result<i32, String> {
    match cell(row, col) {
        "" => Ok(0),
        v => v.parse().map_err(|_| format!("`{v}` is not a number")),
    }
}

impl ItemRules {
    /// From the installed tables; `read(path)` gives a table's text. `itemstatcost` is the text the feed read.
    pub fn parse(itemstatcost: &str, read: impl Fn(&str) -> Option<String>) -> Self {
        let stats = stat_names(itemstatcost);
        let stat_ids_lower = Arc::new(stats.iter().map(|(name, &(id, _))| (name.to_ascii_lowercase(), id)).collect());
        let mut rules = ItemRules { stats, stat_ids_lower, ..Self::default() };
        let texts: Vec<Option<String>> = TABLES.iter().map(|p| read(p)).collect();
        let table = |i: usize| texts[i].as_deref().map(Tsv::parse).ok_or_else(|| format!("{} not read", TABLES[i]));
        rules.bases = (|| -> Result<HashMap<String, BaseRow>, String> {
            let mut bases = HashMap::new();
            for i in 0..3 {
                let t = table(i)?;
                let (code, lvl, s, d) = (t.col("code")?, t.col("levelreq")?, t.col("reqstr")?, t.col("reqdex")?);
                let gem = t.col("gemapplytype").ok();
                let speed = if i == 1 { t.col("speed").ok() } else { None };
                for r in t.records() {
                    let row = BaseRow {
                        levelreq: num(r, lvl)?,
                        reqstr: num(r, s)?,
                        reqdex: num(r, d)?,
                        gem_apply: gem.and_then(|g| u8::try_from(num(r, g).ok()?).ok()),
                        armor_speed: speed.map(|c| num(r, c)).transpose()?.unwrap_or(0),
                    };
                    bases.insert(cell(r, code).to_owned(), row);
                }
            }
            Ok(bases)
        })();
        rules.set_items = table(3).and_then(|t| {
            let (set, func) = (t.col("set")?, t.col("add func")?);
            let mut counts: HashMap<String, u8> = HashMap::new();
            let mut out = Vec::new();
            for r in t.records() {
                let name = cell(r, set).to_owned();
                let n = counts.entry(name.clone()).or_default();
                let index = (*n < 6).then_some(*n);
                *n = n.saturating_add(1);
                out.push(Some(SetItem { set: name, index, add_func: u8::try_from(num(r, func)?).map_err(|e| e.to_string())? }));
            }
            Ok(out)
        });
        let affixes = |i: usize| -> Result<Vec<AffixReq>, String> {
            let t = table(i)?;
            let (lvl, class, clvl) = (t.col("levelreq")?, t.col("class")?, t.col("classlevelreq")?);
            t.records()
                .map(|r| -> Result<AffixReq, String> {
                    let (levelreq, by_class) = (num(r, lvl)?, num(r, clvl)?);
                    Ok(AffixReq { levelreq, class_specific: !cell(r, class).is_empty() && by_class != levelreq })
                })
                .collect()
        };
        rules.prefixes = affixes(4);
        rules.suffixes = affixes(5);
        rules.uniques = table(6).and_then(|t| {
            let lvl = t.col("lvl req")?;
            t.records().map(|r| num(r, lvl)).collect()
        });
        rules.gems = table(7).and_then(|t| {
            let code = t.col("code")?;
            let mut out = HashMap::new();
            for r in t.records() {
                let mut mods: [Vec<GemMod>; 3] = Default::default();
                for (k, kind) in ["weapon", "helm", "shield"].iter().enumerate() {
                    for m in 1..=3 {
                        let c = t.col(&format!("{kind}Mod{m}Code"))?;
                        let param_c = t.col(&format!("{kind}Mod{m}Param")).ok();
                        let (lo, hi) = (t.col(&format!("{kind}Mod{m}Min"))?, t.col(&format!("{kind}Mod{m}Max"))?);
                        if !cell(r, c).is_empty() {
                            let param = param_c.map(|pc| num(r, pc)).transpose()?.unwrap_or(0);
                            mods[k].push(GemMod { code: cell(r, c).to_owned(), param, min: num(r, lo)?, max: num(r, hi)? });
                        }
                    }
                }
                out.insert(cell(r, code).to_owned(), mods);
            }
            Ok(out)
        });
        rules.properties = table(8).and_then(|t| {
            let code = t.col("code")?;
            let slots: Vec<(usize, usize)> =
                (1..=7).map(|i| -> Result<(usize, usize), String> { Ok((t.col(&format!("func{i}"))?, t.col(&format!("stat{i}"))?)) }).collect::<Result<_, String>>()?;
            let mut out = HashMap::new();
            for r in t.records() {
                let mut v = Vec::new();
                for &(f, s) in &slots {
                    let func = u8::try_from(num(r, f)?).map_err(|e| e.to_string())?;
                    if func != 0 {
                        v.push((func, cell(r, s).to_owned()));
                    }
                }
                out.insert(cell(r, code).to_owned(), v);
            }
            Ok(out)
        });
        if let (Ok(sets), Ok(properties)) = (table(9), &rules.properties) {
            rules.set_bonus_stats = set_bonus_stats(&sets, properties, &rules.stats).unwrap_or_default();
        }
        let mut gem_stats = BTreeSet::new();
        if let (Ok(gems), Ok(props)) = (&rules.gems, &rules.properties) {
            for slot in gems.values().flatten().flatten().filter_map(|m| props.get(&m.code)).flatten() {
                match (slot.1.as_str(), implicit_targets(slot.0)) {
                    ("", Some(ids)) => gem_stats.extend(ids.iter().copied()),
                    ("", None) => {}
                    (stat, _) => gem_stats.extend(rules.stats.get(stat).map(|t| t.0)),
                }
            }
        }
        rules.gem_stats = gem_stats;
        rules
    }

    /// itemstatcost.txt `*ID` of stat `name`.
    pub fn stat_id(&self, name: &str) -> Option<u16> {
        self.stats.get(name).map(|t| t.0)
    }

    pub fn stat_ids_lower(&self) -> Arc<HashMap<String, u16>> {
        Arc::clone(&self.stat_ids_lower)
    }

    /// The item's own stat 67 `velocitypercent` from its armor.txt `speed`
    /// when the stat is requested; None for a light armor, a weapon, an unknown row or unread tables.
    pub fn base_speed(&self, h: &Held, relevant: &dyn Fn(u16) -> bool) -> Option<StatValue> {
        let stat = self.stat_id("velocitypercent").filter(|&id| relevant(id))?;
        let speed = self.bases.as_ref().ok()?.get(h.code?)?.armor_speed;
        (speed != 0).then_some(StatValue { stat, param: 0, value: -speed })
    }

    /// The stats a held item carries outside its lists (its armor base speed), for the totals candidates.
    pub fn base_stat_ids(&self, held: &[Held]) -> BTreeSet<u16> {
        held.iter().filter_map(|h| self.base_speed(h, &|_| true)).map(|s| s.stat).collect()
    }

    /// Every stat a socketed gem or rune can add (gems.txt mods through properties.txt).
    pub fn gem_stat_ids(&self) -> &BTreeSet<u16> {
        &self.gem_stats
    }

    /// Required level for a charm when all terms are known, otherwise `Err(why)`.
    fn charm_level(&self, h: &Held, stats: &ItemStats) -> Result<i32, String> {
        let code = h.code.ok_or("no code")?;
        let base = self.bases.as_ref()?.get(code).ok_or_else(|| format!("no items row `{code}`"))?;
        if base.reqstr != 0 || base.reqdex != 0 {
            return Err("strength or dexterity requirement (not evaluated)".into());
        }
        let affix = |list: &Result<Vec<AffixReq>, String>, wire: u16| -> Result<i32, String> {
            let a = list.as_ref()?.get(usize::from(wire) - 1).ok_or_else(|| format!("affix {wire} past the table"))?;
            if a.class_specific {
                return Err(format!("affix {wire} has a class level requirement (player class not read)"));
            }
            Ok(a.levelreq)
        };
        let mut req = match (h.quality, h.names, h.row) {
            (Some(ItemQuality::Magic), WireNames::Magic { prefix, suffix }, _) => {
                let p = if prefix > 0 { affix(&self.prefixes, prefix)? } else { 0 };
                let s = if suffix > 0 { affix(&self.suffixes, suffix)? } else { 0 };
                p.max(s).max(0)
            }
            (Some(ItemQuality::Unique), _, WireRow::Row(r)) => {
                let lvl = *self.uniques.as_ref()?.get(usize::from(r)).ok_or_else(|| format!("unique record {r} unknown"))?;
                lvl.max(0)
            }
            (Some(ItemQuality::Normal), _, _) => 0,
            (q, n, r) => return Err(format!("requirement of quality {q:?} ({n:?}, {r:?}) not evaluated")),
        };
        req = req.max(base.levelreq);
        let mut levelreq = 0i64;
        for list in stats.lists.iter().filter(|l| l.kind == StatListKind::Base) {
            for s in &list.stats {
                match s.id {
                    ITEM_SINGLESKILL | ITEM_NONCLASSSKILL => return Err(format!("skill stat {} requirement (not evaluated)", s.id)),
                    ITEM_LEVELREQ => levelreq += s.internal(),
                    _ => {}
                }
            }
        }
        Ok((i64::from(req) + levelreq).max(0) as i32)
    }

    /// The gems.txt mods of a gem or rune socketed into a parent with `apply` (module note), as resistance inputs.
    fn gem_mods(&self, code: &str, apply: u8, relevant: &dyn Fn(u16) -> bool) -> Result<Vec<StatValue>, String> {
        let mods = self.gems.as_ref()?.get(code).ok_or_else(|| format!("no gems.txt row `{code}`"))?;
        let mods = mods.get(usize::from(apply)).ok_or_else(|| format!("gem apply type {apply}"))?;
        let props = self.properties.as_ref()?;
        let mut out = Vec::new();
        let extended_gems = crate::character_damage::runeword_damage();
        for m in mods {
            let slots = props.get(&m.code).ok_or_else(|| format!("no properties.txt row `{}`", m.code))?;
            let mut previous: Option<i32> = None;
            for (func, stat) in slots {
                let target = (!stat.is_empty()).then(|| self.stats.get(stat).copied().ok_or_else(|| format!("stat `{stat}` unknown")));
                let fixed = (m.min == m.max).then_some(m.min);
                let value = match func {
                    1 => fixed,
                    3 => previous.filter(|v| *v != 0).or(fixed),
                    15 if extended_gems => Some(m.min),
                    16 if extended_gems => Some(m.max),
                    17 if extended_gems => (m.param != 0).then_some(m.param).or(fixed),
                    _ => None,
                };
                previous = value;
                let Some(target) = target else {
                    if extended_gems {
                        if let Some(v) = fixed {
                            let emit: Option<&[u16]> = match func {
                                5 => Some(&[21, 23, 159]),
                                6 => Some(&[22, 24, 160]),
                                7 => Some(&[17, 18]),
                                _ => None,
                            };
                            if let Some(ids) = emit {
                                for &id in ids {
                                    if relevant(id) {
                                        out.push(StatValue { stat: id, param: 0, value: v });
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    match implicit_targets(*func) {
                        Some(ids) if !ids.iter().any(|&i| relevant(i)) => continue,
                        _ => return Err(format!("property `{}` function {func} without a stat column (not evaluated)", m.code)),
                    }
                };
                let (id, shift) = target?;
                if id == 58 && extended_gems && relevant(326) {
                    out.push(StatValue { stat: 326, param: 0, value: 1 });
                }
                if !relevant(id) {
                    continue;
                }
                let v = value.ok_or_else(|| format!("property `{}` function {func} on stat {id} (not evaluated)", m.code))?;
                out.push(StatValue { stat: id, param: 0, value: v << shift });
            }
        }
        Ok(out)
    }
}

/// Track every partial and complete player-level bonus target. Inactive tiers are included so this
/// proof does not depend on when the server adds or removes the corresponding player stat lists.
fn set_bonus_stats(
    table: &Tsv<'_>,
    properties: &HashMap<String, Vec<(u8, String)>>,
    stats: &HashMap<String, (u16, u8)>,
) -> Result<HashMap<String, BTreeSet<u16>>, String> {
    let name = table.col("index")?;
    let columns = (2..=5)
        .flat_map(|count| ['a', 'b'].map(move |slot| format!("PCode{count}{slot}")))
        .chain((1..=8).map(|slot| format!("FCode{slot}")))
        .map(|column| table.col(&column))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = BTreeSet::new();
    let mut known = HashMap::new();
    for row in table.records() {
        let set = cell(row, name);
        if set.is_empty() || !seen.insert(set) {
            return Err(format!("sets.txt has a missing or duplicate index `{set}`"));
        }
        let targets = || -> Option<BTreeSet<u16>> {
            let mut targets = BTreeSet::new();
            for &column in &columns {
                let code = *row.get(column)?;
                if code.is_empty() {
                    continue;
                }
                let slots = properties.get(code)?;
                if slots.is_empty() {
                    return None;
                }
                for (func, stat) in slots {
                    // Properties.txt functions 1, 3 and 8 write the supplied stat id.
                    if !matches!(func, 1 | 3 | 8) {
                        return None;
                    }
                    targets.insert(stats.get(stat)?.0);
                }
            }
            Some(targets)
        };
        if let Some(targets) = targets() {
            known.insert(set.to_owned(), targets);
        }
    }
    Ok(known)
}

/// Possible targets of properties.txt functions without a stat column. Functions 5, 6, 7, 20 and 23
/// cover minimum and maximum weapon damage, enhanced damage, indestructibility and ethereal status.
/// Include every item-type variant. `None` means any stat is possible. Installed gems.txt uses 5, 6, 7 and 20.
fn implicit_targets(func: u8) -> Option<&'static [u16]> {
    match func {
        5 => Some(&[21, 23, 159]),
        6 => Some(&[22, 24, 160]),
        7 => Some(&[17, 18, 21, 22, 23, 24, 159, 160]),
        20 => Some(&[152]),
        23 => Some(&[]),
        _ => None,
    }
}

/// Every stat id in the trusted own lists of `held` (any list kind), for the Advanced Stats candidates.
pub fn listed_stats(held: &[Held]) -> BTreeSet<u16> {
    held.iter()
        .filter_map(|h| match h.tail.own_stats() {
            OwnStats::Lists(stats) => Some(stats.lists.iter().flat_map(|l| l.stats.iter().map(|s| s.id)).collect::<Vec<u16>>()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn stat_names(itemstatcost: &str) -> HashMap<String, (u16, u8)> {
    let t = Tsv::parse(itemstatcost);
    let Ok(name) = t.col("Stat") else { return HashMap::new() };
    let id_col = t.col("*ID").or_else(|_| t.col("ID")).ok();
    let shift = t.col("ValShift").ok();
    t.records()
        .enumerate()
        .filter_map(|(idx, r)| {
            let stat = cell(r, name);
            if stat.is_empty() {
                return None;
            }
            let id = match id_col.map(|c| cell(r, c)) {
                Some(v) if !v.is_empty() => v.parse().ok()?,
                _ => u16::try_from(idx).ok()?,
            };
            let s = shift.map_or(Some(0), |c| num(r, c).ok().and_then(|v| u8::try_from(v).ok()))?;
            Some((stat.to_owned(), (id, s)))
        })
        .collect()
}

/// Counted equipped set items by set name (module note): the mask bits, or why they are unknown.
fn set_masks(held: &[Held], rules: &ItemRules) -> Result<BTreeMap<String, u8>, String> {
    let mut masks = BTreeMap::new();
    for h in held.iter().filter(|h| matches!(h.place, Place::Equipped(1..=12)) && h.quality == Some(ItemQuality::Set)) {
        let flags = h.flags.ok_or_else(|| format!("set item {}: flags unknown", h.id))?;
        if flags.has(ItemFlags::BROKEN) || flags.has(ItemFlags::NO_EQUIP) || !flags.has(ItemFlags::IDENTIFIED) {
            continue;
        }
        let WireRow::Row(r) = h.row else { return Err(format!("set item {}: setitems record {:?}", h.id, h.row)) };
        let set = rules.set_items.as_ref()?.get(usize::from(r)).cloned().flatten().ok_or_else(|| format!("setitems record {r} unknown"))?;
        let index = set.index.ok_or_else(|| format!("setitems record {r}: no index inside its set"))?;
        *masks.entry(set.set).or_insert(0u8) |= 1 << index;
    }
    Ok(masks)
}

/// Whether set list `list` applies to this merging item.
fn set_list_active(h: &Held, list: u8, rules: &ItemRules, masks: &BTreeMap<String, u8>) -> Result<bool, String> {
    let WireRow::Row(r) = h.row else { return Err(format!("item {}: setitems record {:?}", h.id, h.row)) };
    let set = rules.set_items.as_ref()?.get(usize::from(r)).cloned().flatten().ok_or_else(|| format!("setitems record {r} unknown"))?;
    let own = set.index.ok_or_else(|| format!("setitems record {r}: no index inside its set"))?;
    let mask = masks.get(&set.set).copied().unwrap_or(0);
    Ok(match set.add_func {
        1 => {
            let other = if list < own { list } else { list + 1 };
            mask & (1 << other) != 0
        }
        2 => u32::from(list) + 1 < mask.count_ones(),
        _ => false,
    })
}

/// Why a tail's lists are unknown, for the layer's reason.
fn tail_state(tail: &InstanceTail) -> String {
    match tail {
        InstanceTail::Decoded { tail, stats, .. } => match tail.stat_lists {
            StatLists::Present if !stats.complete() => format!("stopped at {:?}", stats.stop),
            StatLists::Present => format!("{} bits after the last list (suspect decode)", stats.trailing_bits.unwrap_or(0)),
            other => format!("{other:?}"),
        },
        InstanceTail::NotDecoded => "tail not decoded".into(),
        InstanceTail::Unresolved(why) => why.clone(),
        InstanceTail::Compact => "compact".into(),
    }
}

/// The resistance inputs of one item's own lists; `Err` when they are not known. Which lists may be read at all is
/// sormastery61's shared rule ([`InstanceTail::own_stats`]); which of them apply is this layer's.
fn own_lists(h: &Held, rules: &ItemRules, masks: &BTreeMap<String, u8>, relevant: &dyn Fn(u16) -> bool) -> Result<Vec<StatValue>, String> {
    let stats = match h.tail.own_stats() {
        OwnStats::Nothing => return Ok(Vec::new()),
        OwnStats::Lists(stats) => stats,
        OwnStats::NotSent => return Err(format!("item {}: stat lists not sent (unidentified)", h.id)),
        OwnStats::Unknown => return Err(format!("item {}: stat lists unknown ({})", h.id, tail_state(h.tail))),
    };
    let mut out = Vec::new();
    for list in &stats.lists {
        let picked: Vec<StatValue> = list
            .stats
            .iter()
            .filter(|s| relevant(s.id))
            .map(|s| {
                let value = i32::try_from(s.internal()).map_err(|_| format!("item {}: stat {} out of range", h.id, s.id))?;
                Ok(StatValue { stat: s.id, param: s.param, value })
            })
            .collect::<Result<_, String>>()?;
        if picked.is_empty() {
            continue;
        }
        let applies = match list.kind {
            StatListKind::Base | StatListKind::Runeword => true,
            StatListKind::Set(i) => set_list_active(h, i, rules, masks)?,
        };
        if applies {
            out.extend(picked);
        }
    }
    Ok(out)
}

/// The resistance inputs of an item and its socket fillers.
fn contribution(
    h: &Held,
    held: &[Held],
    rules: &ItemRules,
    masks: &BTreeMap<String, u8>,
    relevant: &dyn Fn(u16) -> bool,
) -> Result<Vec<StatValue>, String> {
    let mut out = own_lists(h, rules, masks, relevant)?;
    out.extend(rules.base_speed(h, relevant));
    let filled = match h.tail {
        InstanceTail::Decoded { sockets_filled, .. } => *sockets_filled,
        _ => 0,
    };
    if filled == 0 {
        return Ok(out);
    }
    let children: Vec<&Held> = held.iter().filter(|c| c.place == Place::Socket { parent: h.id }).collect();
    if children.len() < usize::from(filled) {
        return Err(format!("item {}: {} of {filled} socket fillers received", h.id, children.len()));
    }
    for c in children {
        let types = c.types.ok_or_else(|| format!("filler {}: base row unknown", c.id))?;
        if types.gem || types.rune {
            let parent = h.code.and_then(|code| rules.bases.as_ref().ok()?.get(code)).ok_or_else(|| format!("item {}: items row unknown", h.id))?;
            let apply = parent.gem_apply.ok_or_else(|| format!("item {}: gemapplytype unknown", h.id))?;
            out.extend(rules.gem_mods(c.code.ok_or("filler without code")?, apply, relevant)?);
        }
        out.extend(own_lists(c, rules, masks, relevant)?);
    }
    Ok(out)
}

/// Whether the item merges into the player (module note).
fn active(h: &Held, rules: &ItemRules, level: Option<i32>) -> Result<bool, String> {
    let bag = match h.place {
        Place::Equipped(1..=10) => false,
        Place::Bag { .. } => true,
        _ => return Ok(false),
    };
    let flags = h.flags.ok_or_else(|| format!("item {}: flags unknown", h.id))?;
    if flags.has(ItemFlags::BROKEN) || flags.has(ItemFlags::NO_EQUIP) || !flags.has(ItemFlags::IDENTIFIED) {
        return Ok(false);
    }
    if !bag {
        return Ok(true);
    }
    match h.types {
        Some(t) if !t.charm => return Ok(false),
        None if matches!(h.tail, InstanceTail::Compact) => return Ok(false),
        None => return Err(format!("item {}: base row unknown (charm?)", h.id)),
        Some(_) => {}
    }
    let empty = ItemStats::default();
    let stats = match h.tail {
        InstanceTail::Decoded { stats, .. } => stats,
        _ => &empty,
    };
    let req = rules.charm_level(h, stats).map_err(|e| format!("charm {}: {e}", h.id))?;
    let level = level.ok_or_else(|| format!("charm {}: character level unknown", h.id))?;
    Ok(level >= req)
}

/// Every own item that merges (module note) with the requested stats of its applying lists and socket fillers;
/// `Err(why)` when any of them is unknown. An item whose activation is unknown is skipped only when it carries no
/// requested stat and `carries` (a fact outside its lists, such as its base defense) is false.
pub fn item_groups<'h, 'a>(
    held: &'h [Held<'a>],
    rules: &ItemRules,
    level: Option<i32>,
    relevant: &dyn Fn(u16) -> bool,
    carries: &dyn Fn(&Held) -> bool,
) -> Result<Vec<(&'h Held<'a>, Vec<StatValue>)>, String> {
    // An unknown mask also leaves the sets.txt bonus check open.
    let masks = set_masks(held, rules)?;
    if let Some((set, mask)) = masks.iter().find(|(set, mask)| {
        mask.count_ones() >= 2
            && !rules.set_bonus_stats.get(*set).is_some_and(|stats| stats.iter().copied().all(|id| !relevant(id)))
    }) {
        return Err(format!(
            "set `{set}`: {} items worn; sets.txt bonuses arrive through itemset states (resend UNRESOLVED)",
            mask.count_ones()
        ));
    }
    if masks.len() >= 6 {
        return Err("six sets worn: state itemset6 is nosend".into());
    }
    let mut out = Vec::new();
    for h in held.iter().filter(|h| matches!(h.place, Place::Equipped(_) | Place::Bag { .. })) {
        match (active(h, rules, level), contribution(h, held, rules, &masks, relevant)) {
            (Ok(false), _) => {}
            (Ok(true), Ok(v)) => out.push((h, v)),
            (Err(_), Ok(v)) if v.is_empty() && !carries(h) => {}
            (Err(why), _) | (_, Err(why)) => return Err(why),
        }
    }
    Ok(out)
}

/// The items layer from every own item that can merge and every socket filler (`held`). `relevant` names the
/// requested stats (module note).
pub fn item_layer(held: &[Held], rules: &ItemRules, level: Option<i32>, relevant: &dyn Fn(u16) -> bool) -> Layer {
    match item_groups(held, rules, level, relevant, &|_| false) {
        Ok(groups) => Layer::Known(groups.into_iter().flat_map(|(_, v)| v).collect()),
        Err(why) => Layer::unknown(why),
    }
}

/// The item's base defense (`ItemTail::armor_class`, stat `armorclass`), zero when absent on the wire.
pub fn base_armor_class(h: &Held) -> Result<i32, String> {
    match h.tail {
        InstanceTail::Compact => Ok(0),
        InstanceTail::Decoded { tail, .. } => match tail.armor_class {
            TailField::Value(v) => i32::try_from(v).map_err(|_| format!("item {}: armor class {v}", h.id)),
            TailField::Absent => Ok(0),
            TailField::NotDecoded => Err(format!("item {}: armor class not decoded", h.id)),
        },
        InstanceTail::NotDecoded => Err(format!("item {}: tail not decoded", h.id)),
        InstanceTail::Unresolved(why) => Err(format!("item {}: {why}", h.id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_items::item_stats::{ItemStat, StatList};
    use d2_items::items::ItemTail;

    const ISC: &str = "Stat\t*ID\tValShift\nfireresist\t39\t0\nmaxfireresist\t40\t0\nlightresist\t41\t0\nmaxlightresist\t42\t0\n\
                       coldresist\t43\t0\nmaxcoldresist\t44\t0\npoisonresist\t45\t0\nstrength\t0\t0\nitem_levelreq\t92\t0\n";

    /// Authored rows in the installed column layout (values chosen for the cases, not copied).
    fn rules() -> ItemRules {
        let tables: HashMap<&str, &str> = HashMap::from([
            ("data/global/excel/weapons.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nSword\tswd\t0\t10\t0\t0\n"),
            ("data/global/excel/armor.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nCap\tcap\t0\t0\t0\t1\nBuckler\tbuc\t0\t12\t0\t2\n"),
            (
                "data/global/excel/misc.txt",
                "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nSmall Charm\tcm1\t0\t0\t0\t0\nRuby\tgsr\t0\t0\t0\t0\nRune\tr01\t0\t0\t0\t0\nJewel\tjew\t0\t0\t0\t0\n",
            ),
            ("data/global/excel/setitems.txt", "index\tset\tadd func\nA1\tSetA\t1\nExpansion\t\t\nA2\tSetA\t2\nB1\tSetB\t0\n"),
            ("data/global/excel/magicprefix.txt", "Name\tlevelreq\tclass\tclasslevelreq\nShimmer\t30\t\t\nExpansion\t\t\t\nKeen\t5\tama\t3\n"),
            ("data/global/excel/magicsuffix.txt", "Name\tlevelreq\tclass\tclasslevelreq\nof Life\t8\t\t\n"),
            ("data/global/excel/uniqueitems.txt", "index\tlvl req\nTorch\t75\n"),
            (
                "data/global/excel/gems.txt",
                "name\tcode\tweaponMod1Code\tweaponMod1Param\tweaponMod1Min\tweaponMod1Max\tweaponMod2Code\tweaponMod2Param\tweaponMod2Min\tweaponMod2Max\tweaponMod3Code\tweaponMod3Param\tweaponMod3Min\tweaponMod3Max\thelmMod1Code\thelmMod1Param\thelmMod1Min\thelmMod1Max\thelmMod2Code\thelmMod2Param\thelmMod2Min\thelmMod2Max\thelmMod3Code\thelmMod3Param\thelmMod3Min\thelmMod3Max\tshieldMod1Code\tshieldMod1Param\tshieldMod1Min\tshieldMod1Max\tshieldMod2Code\tshieldMod2Param\tshieldMod2Min\tshieldMod2Max\tshieldMod3Code\tshieldMod3Param\tshieldMod3Min\tshieldMod3Max\n\
                 Ruby\tgsr\tdmg-fire\t\t3\t4\t\t\t\t\t\t\t\t\tstr\t\t2\t2\t\t\t\t\t\t\t\t\tres-fire\t\t12\t12\t\t\t\t\t\t\t\t\n\
                 Rune\tr01\tres-all\t\t5\t9\t\t\t\t\t\t\t\t\tres-all\t\t7\t7\t\t\t\t\t\t\t\t\tres-fire\t\t3\t3\t\t\t\t\t\t\t\t\n",
            ),
            (
                "data/global/excel/properties.txt",
                "code\tfunc1\tstat1\tfunc2\tstat2\tfunc3\tstat3\tfunc4\tstat4\tfunc5\tstat5\tfunc6\tstat6\tfunc7\tstat7\n\
                 res-fire\t1\tfireresist\t\t\t\t\t\t\t\t\t\t\t\t\n\
                 res-all\t1\tfireresist\t3\tlightresist\t3\tcoldresist\t3\tpoisonresist\t\t\t\t\t\t\n\
                 str\t1\tstrength\t\t\t\t\t\t\t\t\t\t\t\t\n\
                 dmg-fire\t15\t\t16\t\t\t\t\t\t\t\t\t\t\t\n",
            ),
        ]);
        ItemRules::parse(ISC, |p| tables.get(p).map(|s| s.to_string()))
    }

    const NONE: [(u16, i32); 0] = [];

    fn relevant(id: u16) -> bool {
        (39..=46).contains(&id)
    }

    fn stat(id: u16, value: i64) -> ItemStat {
        ItemStat { id, param: 0, value, val_shift: 0 }
    }

    /// A decoded tail with complete lists.
    fn decoded(lists: Vec<(StatListKind, Vec<ItemStat>)>, sockets_filled: u8) -> InstanceTail {
        let stats = ItemStats {
            lists: lists.into_iter().map(|(kind, stats)| StatList { kind, stats, complete: true }).collect(),
            stop: None,
            end_bit: Some(100),
            trailing_bits: Some(3),
        };
        let tail = ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() };
        InstanceTail::Decoded { item_level: 30, sockets_filled, tail, stats }
    }

    const ID: u32 = ItemFlags::IDENTIFIED;

    fn held<'a>(id: u32, code: &'a str, place: Place, flags: u32, tail: &'a InstanceTail) -> Held<'a> {
        Held {
            id,
            code: Some(code),
            place,
            flags: Some(ItemFlags(flags)),
            quality: Some(ItemQuality::Magic),
            row: WireRow::NotDecoded,
            names: WireNames::Magic { prefix: 0, suffix: 0 },
            tail,
            types: Some(Types::default()),
        }
    }

    fn known(layer: Layer) -> Vec<(u16, i32)> {
        match layer {
            Layer::Known(v) => v.iter().map(|s| (s.stat, s.value)).collect(),
            Layer::Unknown(why) => panic!("unknown: {why}"),
        }
    }

    #[test]
    fn gear_swap_requirements_and_durability() {
        let r = rules();
        let fire = decoded(vec![(StatListKind::Base, vec![stat(39, 20), stat(0, 5)])], 0);
        let cold = decoded(vec![(StatListKind::Base, vec![stat(43, 15)]), (StatListKind::Runeword, vec![stat(44, 2)])], 0);
        // active helm (fire 20, strength ignored) and a runeword in the right hand; the switch set (11) never merges
        let gear = [held(1, "cap", Place::Equipped(1), ID, &fire), held(2, "swd", Place::Equipped(4), ID, &cold), held(3, "swd", Place::Equipped(11), ID, &fire)];
        assert_eq!(known(item_layer(&gear, &r, Some(10), &relevant)), [(39, 20), (43, 15), (44, 2)]);
        // after the swap the right hand is in 11 and the other weapon in 4
        let swapped = [held(1, "cap", Place::Equipped(1), ID, &fire), held(2, "swd", Place::Equipped(11), ID, &cold), held(3, "swd", Place::Equipped(4), ID, &fire)];
        assert_eq!(known(item_layer(&swapped, &r, Some(10), &relevant)), [(39, 20), (39, 20)]);
        // unmet requirements (NOEQUIP), broken, unidentified: nothing
        for flags in [ID | ItemFlags::NO_EQUIP, ID | ItemFlags::BROKEN, 0] {
            assert_eq!(known(item_layer(&[held(1, "cap", Place::Equipped(1), flags, &fire)], &r, Some(10), &relevant)), NONE);
        }
        // an incomplete decode or unknown flags on a merging item: unknown, never partial
        let cut = InstanceTail::NotDecoded;
        assert!(matches!(item_layer(&[held(1, "cap", Place::Equipped(1), ID, &cut)], &r, Some(10), &relevant), Layer::Unknown(_)));
        let mut no_flags = held(1, "cap", Place::Equipped(1), ID, &fire);
        no_flags.flags = None;
        assert!(matches!(item_layer(&[no_flags], &r, Some(10), &relevant), Layer::Unknown(_)));
        // the same undecoded item in the stash or on the switch: irrelevant
        assert_eq!(known(item_layer(&[held(1, "cap", Place::Stash { x: 0, y: 0 }, ID, &cut), held(4, "swd", Place::Equipped(12), ID, &cut)], &r, Some(10), &relevant)), NONE);
    }

    /// A heavy body armor and a heavy shield each carry stat 67 = -10 from armor.txt `speed`;
    /// a light helm, the weapon switch and a broken piece do not. The totals feed the predicted run speed.
    #[test]
    fn armor_base_speed_slows_the_predicted_run_items() {
        use crate::play::movement::locomotion::{ClassVelocity, Locomotion, Motion, SpeedStats};
        let isc = format!("{ISC}velocitypercent\t67\t0\n");
        let tables: HashMap<&str, &str> = HashMap::from([
            ("data/global/excel/weapons.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\tspeed\nSword\tswd\t0\t10\t0\t0\t-10\n"),
            (
                "data/global/excel/armor.txt",
                "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\tspeed\nCap\tcap\t0\t0\t0\t1\t0\nPlate\tplt\t0\t65\t0\t1\t10\n\
                 Tower\ttow\t0\t75\t0\t2\t10\nScale\tscl\t0\t44\t0\t1\t5\n",
            ),
            ("data/global/excel/misc.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\n"),
        ]);
        let r = ItemRules::parse(&isc, |p| tables.get(p).map(|s| s.to_string()));
        let normal = decoded(vec![(StatListKind::Base, vec![])], 0);
        let speed = |id: u16| id == 67;
        let gear = [
            held(1, "cap", Place::Equipped(1), ID, &normal),
            held(2, "plt", Place::Equipped(3), ID, &normal),
            held(3, "tow", Place::Equipped(5), ID, &normal),
            held(4, "swd", Place::Equipped(4), ID, &normal),
            held(5, "scl", Place::Equipped(12), ID, &normal),
        ];
        assert_eq!(known(item_layer(&gear, &r, Some(10), &speed)), [(67, -10), (67, -10)]);
        // not requested: nothing; broken: no merge
        assert_eq!(known(item_layer(&gear, &r, Some(10), &relevant)), NONE);
        assert_eq!(known(item_layer(&[held(2, "plt", Place::Equipped(3), ID | ItemFlags::BROKEN, &normal)], &r, Some(10), &speed)), NONE);
        // the totals carry 67 although no list names it, and the predicted run slows from 150 % to 130 %
        let ops = d2r_ui::character_panel::resistance_sources::OpRules::default();
        let totals = crate::character_stats::totals(&[], &[], &gear, &r, &ops, Some(10), &BTreeSet::new(), None);
        assert_eq!(totals, [(67, -20)]);
        let sorc = ClassVelocity { walk: 6, run: 9 };
        let run = Motion::of(Locomotion::Run, sorc, SpeedStats::of(&totals, &BTreeMap::new())).unwrap();
        assert_eq!((run.velocity_percent, run.path_velocity), (130, 1996));
        let walk = Motion::of(Locomotion::Walk, sorc, SpeedStats::of(&totals, &BTreeMap::new())).unwrap();
        assert_eq!((walk.velocity_percent, walk.path_velocity), (80, 1228));
        // the medium armor alone: 145 % running
        let scale = [held(6, "scl", Place::Equipped(3), ID, &normal)];
        let totals = crate::character_stats::totals(&[], &[], &scale, &r, &ops, Some(10), &BTreeSet::new(), None);
        assert_eq!(Motion::of(Locomotion::Run, sorc, SpeedStats::of(&totals, &BTreeMap::new())).unwrap().velocity_percent, 145);
    }

    #[test]
    fn charms_need_the_grid_and_their_level() {
        let r = rules();
        let charm = Types { charm: true, ..Types::default() };
        let tail = decoded(vec![(StatListKind::Base, vec![stat(45, 11), stat(41, 5)])], 0);
        // magic prefix 1 (level 30) and suffix 1 (level 8): level 30
        let mut c = held(7, "cm1", Place::Bag { x: 0, y: 0 }, ID, &tail);
        (c.types, c.names) = (Some(charm), WireNames::Magic { prefix: 1, suffix: 1 });
        assert_eq!(known(item_layer(&[c.clone()], &r, Some(30), &relevant)), [(45, 11), (41, 5)]);
        assert_eq!(known(item_layer(&[c.clone()], &r, Some(29), &relevant)), NONE);
        // a non-charm with stats in the grid, and the charm in the stash: nothing
        let mut not_charm = c.clone();
        not_charm.types = Some(Types::default());
        let mut stashed = c.clone();
        stashed.place = Place::Stash { x: 0, y: 0 };
        assert_eq!(known(item_layer(&[not_charm, stashed], &r, Some(30), &relevant)), NONE);
        // a class level requirement (prefix 2) or an unknown level: unknown
        let mut class = c.clone();
        class.names = WireNames::Magic { prefix: 2, suffix: 0 };
        assert!(matches!(item_layer(&[class], &r, Some(99), &relevant), Layer::Unknown(_)));
        assert!(matches!(item_layer(&[c.clone()], &r, None, &relevant), Layer::Unknown(_)));
        // a unique charm (lvl req 75) with item_levelreq -5 in its lists
        let less = decoded(vec![(StatListKind::Base, vec![stat(39, 20), stat(92, -5)])], 0);
        let mut u = held(8, "cm1", Place::Bag { x: 1, y: 0 }, ID, &less);
        (u.types, u.quality, u.row) = (Some(charm), Some(ItemQuality::Unique), WireRow::Row(0));
        assert_eq!(known(item_layer(&[u.clone()], &r, Some(70), &relevant)), [(39, 20)]);
        assert_eq!(known(item_layer(&[u], &r, Some(69), &relevant)), NONE);
    }

    #[test]
    fn set_lists_and_set_bonuses() {
        let r = rules();
        let tail = decoded(vec![(StatListKind::Base, vec![stat(39, 10)]), (StatListKind::Set(0), vec![stat(41, 30)])], 0);
        let mut a1 = held(1, "cap", Place::Equipped(1), ID, &tail);
        (a1.quality, a1.row) = (Some(ItemQuality::Set), WireRow::Row(0));
        // alone: add func 1 list 0 belongs to the other item (A2), which is not worn
        assert_eq!(known(item_layer(&[a1.clone()], &r, Some(10), &relevant)), [(39, 10)]);
        // A2 worn too (record 1, after the Expansion separator): sets.txt bonuses make the layer unknown
        let mut a2 = a1.clone();
        (a2.id, a2.place, a2.row) = (2, Place::Equipped(3), WireRow::Row(1));
        assert!(matches!(item_layer(&[a1.clone(), a2.clone()], &r, Some(10), &relevant), Layer::Unknown(_)));
        // A2 on the switch, broken: not counted
        (a2.place, a2.flags) = (Place::Equipped(11), Some(ItemFlags(ID | ItemFlags::BROKEN)));
        assert_eq!(known(item_layer(&[a1.clone(), a2], &r, Some(10), &relevant)), [(39, 10)]);
        // an identified set item whose record did not decode: the mask and the bonus check are open
        let mut open = a1.clone();
        (open.id, open.place, open.row) = (9, Place::Equipped(12), WireRow::NotDecoded);
        assert!(matches!(item_layer(&[a1.clone(), open], &r, Some(10), &relevant), Layer::Unknown(_)));
        // the list rule itself: func 1 by the other item's bit, func 2 by the count
        let masks = BTreeMap::from([("SetA".to_owned(), 0b11u8)]);
        assert_eq!(set_list_active(&a1, 0, &r, &masks), Ok(true));
        assert_eq!(set_list_active(&a1, 1, &r, &masks), Ok(false));
        let mut f2 = a1.clone();
        f2.row = WireRow::Row(1);
        assert_eq!((set_list_active(&f2, 0, &r, &masks), set_list_active(&f2, 1, &r, &masks)), (Ok(true), Ok(false)));
    }

    #[test]
    fn sets_with_disjoint_overall_bonuses_keep_decoded_item_resistance() {
        let mut rules = rules();
        rules.stats.insert("armorclass".into(), (31, 0));
        rules.stats.insert("item_fasterattackrate".into(), (93, 0));
        let properties = rules.properties.as_mut().unwrap();
        properties.insert("ac".into(), vec![(1, "armorclass".into())]);
        properties.insert("swing2".into(), vec![(8, "item_fasterattackrate".into())]);
        properties.insert("untraced".into(), vec![(77, "armorclass".into())]);

        let header = "index\tPCode2a\tPCode2b\tPCode3a\tPCode3b\tPCode4a\tPCode4b\tPCode5a\tPCode5b\tFCode1\tFCode2\tFCode3\tFCode4\tFCode5\tFCode6\tFCode7\tFCode8";
        let source = |last: &str| {
            let row = ["SetA", "ac", "", "", "", "", "", "", "", "swing2", "", "", "", "", "", "", last];
            format!("{header}\n{}\n", row.join("\t"))
        };
        let targets = |last| set_bonus_stats(&Tsv::parse(&source(last)), rules.properties.as_ref().unwrap(), &rules.stats).unwrap();
        let disjoint = targets("");
        let has_resist = targets("res-all");
        let untraced = targets("untraced");
        assert_eq!(disjoint["SetA"], BTreeSet::from([31, 93]));

        let shield_tail = decoded(vec![(StatListKind::Set(0), vec![stat(39, 15)])], 0);
        let weapon_tail = decoded(vec![(StatListKind::Base, vec![])], 0);
        let shield = Held { quality: Some(ItemQuality::Set), row: WireRow::Row(1), ..held(1, "buc", Place::Equipped(5), ID, &shield_tail) };
        let weapon = Held { quality: Some(ItemQuality::Set), row: WireRow::Row(0), ..held(2, "swd", Place::Equipped(4), ID, &weapon_tail) };

        rules.set_bonus_stats = disjoint;
        assert_eq!(known(item_layer(&[shield.clone()], &rules, Some(10), &relevant)), NONE);
        assert_eq!(known(item_layer(&[shield.clone(), weapon.clone()], &rules, Some(10), &relevant)), [(39, 15)]);
        assert!(matches!(item_layer(&[shield.clone(), weapon.clone()], &rules, Some(10), &|id| id == 31), Layer::Unknown(_)));

        for unresolved in [has_resist, untraced, HashMap::new()] {
            rules.set_bonus_stats = unresolved;
            assert!(matches!(item_layer(&[shield.clone(), weapon.clone()], &rules, Some(10), &relevant), Layer::Unknown(_)));
        }
    }

    fn filler<'a>(id: u32, code: &'a str, tail: &'a InstanceTail, types: Types) -> Held<'a> {
        let mut f = held(id, code, Place::Socket { parent: 1 }, ID, tail);
        f.types = Some(types);
        f
    }

    #[test]
    fn socket_fillers_by_apply_type() {
        let r = rules();
        let socketed = decoded(vec![(StatListKind::Base, vec![])], 2);
        let compact = InstanceTail::Compact;
        let jewel = decoded(vec![(StatListKind::Base, vec![stat(43, 9)])], 0);
        let gem = Types { gem: true, ..Types::default() };
        let rune = Types { rune: true, ..Types::default() };
        // a buckler (shield apply): ruby res-fire 12, a jewel's own cold 9
        let shield = [held(1, "buc", Place::Equipped(5), ID, &socketed), filler(5, "gsr", &compact, gem), filler(6, "jew", &jewel, Types::default())];
        assert_eq!(known(item_layer(&shield, &r, Some(10), &relevant)), [(39, 12), (43, 9)]);
        // a cap (helm apply): the rune's res-all 7 through functions 1 and 3; the ruby's helm strength is not an input
        let helm = [held(1, "cap", Place::Equipped(1), ID, &socketed), filler(5, "gsr", &compact, gem), filler(6, "r01", &compact, rune)];
        assert_eq!(known(item_layer(&helm, &r, Some(10), &relevant)), [(39, 7), (41, 7), (43, 7), (45, 7)]);
        // a sword (weapon apply): the rune's res-all rolls 5..9, not on the wire: unknown
        let sword = [held(1, "swd", Place::Equipped(4), ID, &socketed), filler(5, "gsr", &compact, gem), filler(6, "r01", &compact, rune)];
        assert!(matches!(item_layer(&sword, &r, Some(10), &relevant), Layer::Unknown(_)));
        // a filler not received yet: unknown; the same item on the switch: nothing
        assert!(matches!(item_layer(&shield[..2], &r, Some(10), &relevant), Layer::Unknown(_)));
        let mut off = shield.clone();
        off[0].place = Place::Equipped(12);
        assert_eq!(known(item_layer(&off, &r, Some(10), &relevant)), NONE);
    }
}
