//! The items layer of the resistance sources (vigor-shock): which decoded item stat lists merge into the local
//! player, from the item packets (`live_items`, `d2_items::item_stats`) and installed tables. An item counts
//! only where its activation and its lists are known; anything genuinely unknown makes the whole layer unknown
//! (`character_panel::resistance_sources` never shows a partial total).
//!
//! Merge rules
//! - **Equipped** items in body locations 1..=10 merge. Inactive switch slots 11 and 12 do not.
//!   Exclude broken (durability 0), unidentified and `NOEQUIP` items (requirements unmet).
//!   We assume the last packet still has the current `NOEQUIP` flag. Resends are unverified.
//! - **Charms** of type `char` must be in the inventory grid or a charm area of an extra page, identified, intact,
//!   usable and within the player's level. Of several copies of a `carry1` unique only one merges ([`idle_copies`]).
//!   Stash and cube items never merge.
//! - **Lists** include base and runeword stats. Set lists depend on the item's `add func` and a mask
//!   of equipped pieces from the same set, including switch slots and excluding broken and `NOEQUIP`
//!   items. Each bit is the piece's index within its set. For function 1, list i corresponds to the
//!   i-th other piece. Function 2 uses the first `popcount(mask) - 1` lists. Function 0 uses none.
//! - **Set bonuses** from sets.txt follow the counted pieces ([`set_bonuses`]): two partial slots per piece after the
//!   first, and the full bonuses with every piece. The server keeps them on player states `itemset1..6` and does not
//!   send their stats; `resistance_feed` leaves out any it does send. More than six sets with a bonus are unknown.
//! - **Sockets** merge through the parent. Jewels carry their own lists. Gems and runes use gems.txt
//!   mods selected by the parent's `gemapplytype` (0 weapon, 1 helm, 2 shield). For a resistance input,
//!   properties.txt function 1 uses `min` when `min == max`, shifted by `ValShift`. Function 3 uses the
//!   previous value. Functions without a stat column write fixed stats ([`implicit_targets`]).
//!   Set bonuses use the same functions ([`ItemRules::fixed_mods`]). Other contributions to a requested stat are unknown.
//! - **Per-level item ops** (op 4 on a stat no item base has) add `(level >> shift) * sum >> param` per worn item.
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
use d2r_ui::character_panel::resistance_sources::{ITEM_BASE_STATS, LEVEL, Layer, OpRules, StatValue};
use d2_items::item_stats::{ItemStats, StatListKind};
use d2_items::items::{ItemFlags, ItemQuality, StatLists, TailField};

use crate::live_items::{InstanceTail, OwnStats, Place};

const TABLES: [&str; 11] = [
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
    "data/global/excel/skills.txt",
];

/// The most sets the player's bonus states can hold.
const SET_STATES: usize = 6;

/// itemstatcost.txt ids the requirement check reads.
const ITEM_LEVELREQ: u16 = 92;
const ITEM_NONCLASSSKILL: u16 = 97;
const ITEM_SINGLESKILL: u16 = 107;
const ITEM_INDESTRUCTIBLE: u16 = 152;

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
    /// Secondary arm weapon when dual-wielding (`NO_CALC_BONUS`: `damagerelated` stats do not merge).
    pub secondary_weapon: bool,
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

/// One property with its cells; `param` is `None` when the cell names nothing known.
#[derive(Clone, Debug)]
struct Mod {
    code: String,
    param: Option<i32>,
    min: i32,
    max: i32,
}

/// One properties.txt slot.
#[derive(Clone, Debug)]
struct PropertySlot {
    func: u8,
    stat: String,
    val: i32,
}

/// One sets.txt row: the partial slots 2a, 2b .. 5b and the full bonuses up to the first empty one.
#[derive(Clone, Debug)]
struct SetBonus {
    partial: Vec<Option<Mod>>,
    full: Vec<Mod>,
}

#[derive(Clone, Copy, Debug)]
struct Unique {
    levelreq: i32,
    carry1: bool,
}

#[derive(Clone, Copy, Debug)]
struct SkillReq {
    level: i32,
    has_class: bool,
}

/// The installed tables this layer reads; each one is `Err(why)` when it could not be read.
pub struct ItemRules {
    bases: Result<HashMap<String, BaseRow>, String>,
    set_items: Result<Vec<Option<SetItem>>, String>,
    prefixes: Result<Vec<AffixReq>, String>,
    suffixes: Result<Vec<AffixReq>, String>,
    uniques: Result<Vec<Unique>, String>,
    /// By gem code: weapon, helm, shield mods.
    gems: Result<HashMap<String, [Vec<Mod>; 3]>, String>,
    properties: Result<HashMap<String, Vec<PropertySlot>>, String>,
    sets: Result<HashMap<String, SetBonus>, String>,
    skills: Result<HashMap<u32, SkillReq>, String>,
    ops: OpRules,
    /// itemstatcost.txt `Stat` name to `*ID` and `ValShift`.
    stats: HashMap<String, (u16, u8)>,
    stat_ids_lower: Arc<HashMap<String, u16>>,
    /// Every stat a gems.txt mod can write (explicit and implicit targets), for the Advanced Stats candidates.
    gem_stats: BTreeSet<u16>,
    /// itemstatcost.txt stats with `damagerelated = 1` (excluded on a dual-wield secondary weapon).
    damage_related: BTreeSet<u16>,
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
            sets: none(),
            skills: none(),
            ops: OpRules::default(),
            stats: HashMap::new(),
            stat_ids_lower: Arc::new(HashMap::new()),
            gem_stats: BTreeSet::new(),
            damage_related: BTreeSet::new(),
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
        let damage_related = damage_related_stats(itemstatcost);
        let stat_ids_lower = Arc::new(stats.iter().map(|(name, &(id, _))| (name.to_ascii_lowercase(), id)).collect());
        let ops = OpRules::parse_for(itemstatcost, |_| true).unwrap_or_default();
        let mut rules = ItemRules { stats, stat_ids_lower, ops, damage_related, ..Self::default() };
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
                    bases.insert(cell(r, code).to_ascii_lowercase(), row);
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
            let (lvl, carry1) = (t.col("lvl req")?, t.col("carry1").ok());
            t.records().map(|r| Ok(Unique { levelreq: num(r, lvl)?, carry1: carry1.map(|c| num(r, c)).transpose()?.unwrap_or(0) > 0 })).collect()
        });
        let mut skill_ids = HashMap::new();
        rules.skills = table(10).and_then(|t| {
            let (name, id, lvl, class) = (t.col("skill")?, t.col("*Id")?, t.col("reqlevel")?, t.col("charclass")?);
            let mut out = HashMap::new();
            for r in t.records().filter(|r| !cell(r, id).is_empty()) {
                let skill = num(r, id)?;
                skill_ids.insert(cell(r, name).to_owned(), skill);
                out.insert(skill as u32, SkillReq { level: num(r, lvl)?, has_class: !cell(r, class).is_empty() });
            }
            Ok(out)
        });
        let read_mod = |r: &[&str], [code, param, min, max]: [Option<usize>; 4]| -> Result<Option<Mod>, String> {
            let at = |c: Option<usize>| c.map_or("", |c| cell(r, c));
            if at(code).is_empty() {
                return Ok(None);
            }
            let number = |c: Option<usize>| c.map_or(Ok(0), |c| num(r, c));
            let param = number(param).ok().or_else(|| skill_ids.get(at(param)).copied());
            Ok(Some(Mod { code: at(code).to_owned(), param, min: number(min)?, max: number(max)? }))
        };
        rules.gems = table(7).and_then(|t| {
            let code = t.col("code")?;
            let mut out = HashMap::new();
            for r in t.records() {
                let mut mods: [Vec<Mod>; 3] = Default::default();
                for (k, kind) in ["weapon", "helm", "shield"].iter().enumerate() {
                    for m in 1..=3 {
                        let col = |cell: &str| t.col(&format!("{kind}Mod{m}{cell}"));
                        mods[k].extend(read_mod(r, [Some(col("Code")?), col("Param").ok(), Some(col("Min")?), Some(col("Max")?)])?);
                    }
                }
                out.insert(cell(r, code).to_ascii_lowercase(), mods);
            }
            Ok(out)
        });
        rules.properties = table(8).and_then(|t| {
            let code = t.col("code")?;
            let slots = (1..=7)
                .map(|i| Ok((t.col(&format!("func{i}"))?, t.col(&format!("stat{i}"))?, t.col(&format!("val{i}")).ok())))
                .collect::<Result<Vec<_>, String>>()?;
            let mut out = HashMap::new();
            for r in t.records() {
                let mut v = Vec::new();
                for &(f, s, val) in &slots {
                    let func = u8::try_from(num(r, f)?).map_err(|e| e.to_string())?;
                    if func != 0 {
                        v.push(PropertySlot { func, stat: cell(r, s).to_owned(), val: val.map(|c| num(r, c)).transpose()?.unwrap_or(0) });
                    }
                }
                out.insert(cell(r, code).to_owned(), v);
            }
            Ok(out)
        });
        rules.sets = table(9).and_then(|t| {
            let index = t.col("index")?;
            let columns = |kind: &str, tier: String| ["Code", "Param", "Min", "Max"].map(|cell| t.col(&format!("{kind}{cell}{tier}")).ok());
            let partial: Vec<_> = (2..=5).flat_map(|n| ["a", "b"].map(|slot| columns("P", format!("{n}{slot}")))).collect();
            let full: Vec<_> = (1..=8).map(|n| columns("F", n.to_string())).collect();
            if partial.iter().chain(&full).any(|c| c[0].is_none() || c[2].is_none() || c[3].is_none()) {
                return Err("sets.txt bonus columns missing".into());
            }
            let mut out = HashMap::new();
            for r in t.records() {
                let partial = partial.iter().map(|&c| read_mod(r, c)).collect::<Result<_, _>>()?;
                let full = full.iter().map(|&c| read_mod(r, c)).collect::<Result<Vec<_>, _>>()?.into_iter().map_while(|m| m).collect();
                if out.insert(cell(r, index).to_owned(), SetBonus { partial, full }).is_some() {
                    return Err(format!("sets.txt has two rows `{}`", cell(r, index)));
                }
            }
            Ok(out)
        });
        if let Ok(gems) = &rules.gems {
            rules.gem_stats = gems.values().flatten().flatten().flat_map(|m| rules.mod_stat_ids(m)).collect();
        }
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

    fn mod_stat_ids(&self, m: &Mod) -> Vec<u16> {
        let slots = self.properties.as_ref().ok().and_then(|props| props.get(&m.code));
        slots.into_iter().flatten().flat_map(|slot| match (slot.stat.as_str(), implicit_targets(slot.func)) {
            ("", ids) => ids.unwrap_or_default().to_vec(),
            (stat, _) => self.stat_id(stat).into_iter().collect(),
        }).collect()
    }

    /// Every stat the earned bonuses of the worn sets can add, for the totals candidates.
    pub fn set_stat_ids(&self, held: &[Held]) -> BTreeSet<u16> {
        let masks = set_masks(held, self).unwrap_or_default();
        let earned = masks.iter().filter_map(|(set, mask)| self.earned(set, mask.count_ones() as usize).ok());
        earned.flatten().flat_map(|m| self.mod_stat_ids(m)).collect()
    }

    /// The bonuses of `set` with `pieces` counted pieces.
    fn earned(&self, set: &str, pieces: usize) -> Result<Vec<&Mod>, String> {
        let size = self.set_items.as_ref()?.iter().flatten().filter(|item| item.set == set).count();
        if pieces < 2 && pieces < size {
            return Ok(Vec::new());
        }
        let bonus = self.sets.as_ref()?.get(set).ok_or_else(|| format!("no sets.txt row `{set}`"))?;
        let slots = (pieces.min(size.saturating_sub(1)) * 2).saturating_sub(2);
        let full: &[Mod] = if pieces >= size { &bonus.full } else { &[] };
        Ok(bonus.partial.iter().take(slots).flatten().chain(full).collect())
    }

    /// The lowest and highest level a charm can require: they differ only when the player's class decides.
    fn charm_level(&self, h: &Held, stats: &ItemStats) -> Result<(i32, i32), String> {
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
                let unique = self.uniques.as_ref()?.get(usize::from(r)).ok_or_else(|| format!("unique record {r} unknown"))?;
                unique.levelreq.max(0)
            }
            (Some(ItemQuality::Normal), _, _) => 0,
            (q, n, r) => return Err(format!("requirement of quality {q:?} ({n:?}, {r:?}) not evaluated")),
        };
        req = req.max(base.levelreq);
        let mut highest = req;
        let mut levelreq = 0i64;
        for list in stats.lists.iter().filter(|l| l.kind == StatListKind::Base) {
            for s in &list.stats {
                match s.id {
                    ITEM_SINGLESKILL | ITEM_NONCLASSSKILL => {
                        let Some(skill) = self.skills.as_ref()?.get(&s.param) else { continue };
                        let other_class = if s.id == ITEM_NONCLASSSKILL { 6 } else { 0 };
                        req = req.max(skill.level + if skill.has_class { 0 } else { other_class });
                        highest = highest.max(skill.level + other_class);
                    }
                    ITEM_LEVELREQ => levelreq += s.internal(),
                    _ => {}
                }
            }
        }
        Ok([req, highest.max(req)].map(|level| (i64::from(level) + levelreq).max(0) as i32).into())
    }

    /// The gems.txt mods of a gem or rune socketed into a parent with `apply` (module note), as resistance inputs.
    fn gem_mods(&self, code: &str, apply: u8, relevant: &dyn Fn(u16) -> bool) -> Result<Vec<StatValue>, String> {
        let mods = self.gems.as_ref()?.get(code).ok_or_else(|| format!("no gems.txt row `{code}`"))?;
        let mods = mods.get(usize::from(apply)).ok_or_else(|| format!("gem apply type {apply}"))?;
        mods.iter().map(|m| self.fixed_mods(m, relevant)).collect::<Result<Vec<_>, _>>().map(|mods| mods.concat())
    }

    /// The requested stats of one property whose value is fixed by its cells; a rolled one is unknown.
    fn fixed_mods(&self, m: &Mod, relevant: &dyn Fn(u16) -> bool) -> Result<Vec<StatValue>, String> {
        let extended = crate::character_damage::runeword_damage();
        let slots = self.properties.as_ref()?.get(&m.code).ok_or_else(|| format!("no properties.txt row `{}`", m.code))?;
        let fixed = (m.min == m.max).then_some(m.min);
        let mut out = Vec::new();
        let mut previous: Option<i32> = None;
        for PropertySlot { func, stat, val } in slots {
            let repeated = previous.filter(|v| *v != 0).or(fixed);
            let param = m.param.map(|p| p as u32);
            let (param, value) = match func {
                1 | 2 => (Some(0), fixed),
                3 | 4 | 8 => (Some(0), repeated),
                9 | 24 => (param, repeated),
                11 => (m.param.filter(|_| m.max > 0).map(|skill| ((skill << 6) + (m.max & 0x3F)) as u32), Some(if m.min <= 0 { 5 } else { m.min })),
                15 if extended => (Some(0), Some(m.min)),
                16 if extended => (Some(0), Some(m.max)),
                17 if extended => (Some(0), m.param.filter(|p| *p != 0).or(fixed)),
                21 => (Some(*val as u32), fixed),
                22 => (param, fixed),
                _ => (Some(0), None),
            };
            previous = value;
            if stat.is_empty() {
                let emit: Option<&[u16]> = match func {
                    5 => Some(&[21, 23, 159]),
                    6 => Some(&[22, 24, 160]),
                    7 => Some(&[17, 18]),
                    _ => None,
                };
                if let (true, Some(value), Some(ids)) = (extended, fixed, emit) {
                    out.extend(ids.iter().filter(|&&id| relevant(id)).map(|&stat| StatValue { stat, param: 0, value }));
                    continue;
                }
                match implicit_targets(*func) {
                    Some(ids) if !ids.iter().any(|&i| relevant(i)) => continue,
                    Some([ITEM_INDESTRUCTIBLE]) => {
                        out.push(StatValue { stat: ITEM_INDESTRUCTIBLE, param: 0, value: 1 });
                        continue;
                    }
                    _ => return Err(format!("property `{}` function {func} without a stat column (not evaluated)", m.code)),
                }
            }
            let &(id, shift) = self.stats.get(stat).ok_or_else(|| format!("stat `{stat}` unknown"))?;
            if id == 58 && extended && relevant(326) {
                out.push(StatValue { stat: 326, param: 0, value: 1 });
            }
            let ids: &[u16] = match (func, id) {
                (15, 21) => &[21, 23, 159],
                (16, 22) => &[22, 24, 160],
                _ => &[id],
            };
            for &id in ids.iter().filter(|&&id| relevant(id)) {
                let (Some(param), Some(value)) = (param, value) else {
                    return Err(format!("property `{}` function {func} on stat {id} (not evaluated)", m.code));
                };
                out.push(StatValue { stat: id, param, value: value << shift });
            }
        }
        Ok(out)
    }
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

fn damage_related_stats(itemstatcost: &str) -> BTreeSet<u16> {
    let t = Tsv::parse(itemstatcost);
    let Ok(dmg) = t.col("damagerelated") else { return BTreeSet::new() };
    let id_col = t.col("*ID").or_else(|_| t.col("ID")).ok();
    t.records()
        .enumerate()
        .filter_map(|(idx, r)| {
            if num(r, dmg).ok()? == 0 {
                return None;
            }
            match id_col.map(|c| cell(r, c)) {
                Some(v) if !v.is_empty() => v.parse().ok(),
                _ => u16::try_from(idx).ok(),
            }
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
        Place::Bag { .. } | Place::Extra { .. } => true,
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
    let (lowest, highest) = rules.charm_level(h, stats).map_err(|e| format!("charm {}: {e}", h.id))?;
    let level = level.ok_or_else(|| format!("charm {}: character level unknown", h.id))?;
    if (lowest..highest).contains(&level) {
        return Err(format!("charm {}: its level depends on the player class (not read)", h.id));
    }
    Ok(level >= highest)
}

/// The carried copies of a `carry1` unique that do not merge: every one but the first by extra page, row, column and
/// unit id, whether or not that first copy is usable.
fn idle_copies(held: &[Held], rules: &ItemRules) -> BTreeSet<u32> {
    let mut first: BTreeMap<u16, (bool, u8, u8, u8, u32)> = BTreeMap::new();
    let mut idle = BTreeSet::new();
    for h in held {
        let (WireRow::Row(row), Some(ItemQuality::Unique)) = (h.row, h.quality) else { continue };
        let place = match h.place {
            Place::Extra { page, x, y } => (false, page, y, x, h.id),
            Place::Bag { x, y } => (true, 0, y, x, h.id),
            _ => continue,
        };
        if !rules.uniques.as_ref().is_ok_and(|uniques| uniques.get(usize::from(row)).is_some_and(|unique| unique.carry1)) {
            continue;
        }
        if let Some(other) = first.get(&row).copied() {
            idle.insert(if place < other { other.4 } else { h.id });
            first.insert(row, place.min(other));
        } else {
            first.insert(row, place);
        }
    }
    idle
}

/// The bonuses of every worn set ([`ItemRules::earned`]) in the requested stats. They count while a piece merges.
pub fn set_bonuses(held: &[Held], rules: &ItemRules, relevant: &dyn Fn(u16) -> bool) -> Result<Vec<StatValue>, String> {
    let masks = set_masks(held, rules)?;
    let mut merging = BTreeSet::new();
    for h in held.iter().filter(|h| matches!(h.place, Place::Equipped(1..=10)) && h.quality == Some(ItemQuality::Set)) {
        if let (WireRow::Row(row), true) = (h.row, active(h, rules, None)?) {
            merging.extend(rules.set_items.as_ref()?.get(usize::from(row)).cloned().flatten().map(|item| item.set));
        }
    }
    let mut out = Vec::new();
    for (set, mask) in masks.iter().filter(|(set, _)| merging.contains(*set)) {
        if masks.len() > SET_STATES && mask.count_ones() > 1 {
            return Err("more sets worn than the player has bonus states".into());
        }
        for m in rules.earned(set, mask.count_ones() as usize)? {
            out.extend(rules.fixed_mods(m, relevant).map_err(|why| format!("set `{set}`: {why}"))?);
        }
    }
    Ok(out)
}

/// Every own item that merges (module note) with the requested stats of its applying lists and socket fillers;
/// `Err(why)` when any of them is unknown. An item whose activation is unknown is skipped only when it carries no
/// requested stat and `carries` (a fact outside its lists, such as its base defense) is false. [`set_bonuses`] are
/// not part of any item.
pub fn item_groups<'h, 'a>(
    held: &'h [Held<'a>],
    rules: &ItemRules,
    level: Option<i32>,
    relevant: &dyn Fn(u16) -> bool,
    carries: &dyn Fn(&Held) -> bool,
) -> Result<Vec<(&'h Held<'a>, Vec<StatValue>)>, String> {
    let masks = set_masks(held, rules)?;
    let idle = idle_copies(held, rules);
    let mut out = Vec::new();
    let merges = |h: &&Held| matches!(h.place, Place::Equipped(_) | Place::Bag { .. } | Place::Extra { .. }) && !idle.contains(&h.id);
    for h in held.iter().filter(merges) {
        match (active(h, rules, level), contribution(h, held, rules, &masks, relevant)) {
            (Ok(false), _) => {}
            (Ok(true), Ok(mut v)) => {
                if h.secondary_weapon {
                    v.retain(|s| !rules.damage_related.contains(&s.stat));
                }
                out.push((h, v));
            }
            (Err(_), Ok(v)) if v.is_empty() && !carries(h) => {}
            (Err(why), _) | (_, Err(why)) => return Err(why),
        }
    }
    Ok(out)
}

/// The items layer from every own item that can merge, every socket filler (`held`) and the worn sets. `relevant`
/// names the requested stats (module note).
pub fn item_layer(held: &[Held], rules: &ItemRules, level: Option<i32>, relevant: &dyn Fn(u16) -> bool) -> Layer {
    item_layer_with_unit(&[], &[], held, rules, level, relevant)
}

/// [`item_layer`] with the unit's base and state stats so non-level `op 4` rows can evaluate their `op base`.
pub fn item_layer_with_unit(
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    rules: &ItemRules,
    level: Option<i32>,
    relevant: &dyn Fn(u16) -> bool,
) -> Layer {
    item_layer_depth(base, states, held, rules, level, relevant, 0)
}

fn item_layer_depth(
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    rules: &ItemRules,
    level: Option<i32>,
    relevant: &dyn Fn(u16) -> bool,
    depth: u8,
) -> Layer {
    use d2r_ui::character_panel::resistance_sources::Sources;

    let per_item = |id: u16| {
        rules.ops.stats.get(&id).filter(|op| op.op == 4 && op.targets.iter().all(|t| !ITEM_BASE_STATS.contains(t))).and_then(|op| {
            op.base.map(|(base_stat, shift)| (op, base_stat, shift))
        })
    };
    let layer = || -> Result<Vec<StatValue>, String> {
        let mut out = set_bonuses(held, rules, relevant)?;
        out.retain(|s| per_item(s.stat).is_none());
        let mut base_cache: BTreeMap<u16, i32> = BTreeMap::new();
        for (h, stats) in item_groups(held, rules, level, relevant, &|_| false)? {
            let mut sums: BTreeMap<u16, i64> = BTreeMap::new();
            for s in stats {
                if per_item(s.stat).is_some() {
                    *sums.entry(s.stat).or_default() += i64::from(s.value);
                } else {
                    out.push(s);
                }
            }
            for (id, sum) in sums {
                let Some((op, base_stat, shift)) = per_item(id) else { continue };
                let op_base = if base_stat == LEVEL {
                    level.ok_or_else(|| format!("item {}: stat {id} needs the character level", h.id))?
                } else if let Some(&cached) = base_cache.get(&base_stat) {
                    cached
                } else {
                    if depth >= 4 {
                        return Err(format!("item {}: stat {id} op base {base_stat} cycle", h.id));
                    }
                    let inputs = rules.ops.inputs(base_stat);
                    let items = item_layer_depth(base, states, held, rules, level, &|s| inputs.contains(&s), depth + 1);
                    let sources = Sources {
                        base: Layer::Known(base.to_vec()),
                        items,
                        states: Layer::Known(states.to_vec()),
                        level,
                    };
                    let val = sources
                        .reduce_stats(Some(&rules.ops), &[base_stat])
                        .get(&base_stat)
                        .copied()
                        .flatten()
                        .ok_or_else(|| format!("item {}: stat {id} op base {base_stat} unknown", h.id))?;
                    base_cache.insert(base_stat, val);
                    val
                };
                let scaled = i64::from(op_base >> shift);
                let value = i32::try_from((scaled.max(0) * sum) >> op.param).map_err(|_| format!("item {}: stat {id} out of range", h.id))?;
                out.extend(op.targets.iter().filter(|t| relevant(**t)).map(|&stat| StatValue { stat, param: 0, value }));
            }
        }
        Ok(out)
    };
    layer().map_or_else(Layer::unknown, Layer::Known)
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
        rules_with(ISC, &[])
    }

    fn rules_with(isc: &str, more: &[(&str, &str)]) -> ItemRules {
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
        let more: HashMap<&str, &str> = more.iter().copied().collect();
        ItemRules::parse(isc, |p| more.get(p).or(tables.get(p)).map(|s| s.to_string()))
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
            secondary_weapon: false,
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
        // A2 worn too (record 1, after the Expansion separator): without sets.txt the layer is unknown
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

    /// A worn set, a charm that grants a skill, a percentage on an attribute and a gem in a weapon whose code has a
    /// capital letter: each one must add to the totals and leave the others known.
    #[test]
    fn worn_items_sets_charms_and_gems_reach_the_totals() {
        let isc = "Stat\t*ID\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                   strength\t0\t0\t\t\t\t\t\t\nlevel\t12\t0\t\t\t\t\t\t\nfireresist\t39\t0\t\t\t\t\t\t\n\
                   lightresist\t41\t0\t\t\t\t\t\t\ncoldresist\t43\t0\t\t\t\t\t\t\npoisonresist\t45\t0\t\t\t\t\t\t\n\
                   passive_fire_mastery\t329\t0\t\t\t\t\t\t\nfire_perlevel\t435\t0\t4\t5\tlevel\tpassive_fire_mastery\t\t\n\
                   item_strength_percent\t390\t0\t11\t\t\tstrength\t\t\n";
        let cells = |kind: &str, tier: &str| ["Code", "Param", "Min", "Max"].map(|cell| format!("{kind}{cell}{tier}")).join("\t");
        let tiers = ["2a", "2b", "3a", "3b", "4a", "4b", "5a", "5b"].map(|tier| cells("P", tier));
        let full = ["1", "2", "3", "4", "5", "6", "7", "8"].map(|slot| cells("F", slot));
        let sets = format!("index\t{}\t{}\nSetA\t{}str\t\t30\t30\n", tiers.join("\t"), full.join("\t"), "\t".repeat(32));
        let gem_cells = ["weapon", "helm", "shield"].map(|kind| [1, 2, 3].map(|n| ["Code", "Min", "Max"].map(|cell| format!("{kind}Mod{n}{cell}")).join("\t")).join("\t"));
        let gems = format!("code\t{}\ngsr\tres-fire\t7\t7\n", gem_cells.join("\t"));
        let r = rules_with(isc, &[
            ("data/global/excel/sets.txt", &sets),
            ("data/global/excel/gems.txt", &gems),
            ("data/global/excel/weapons.txt", "name\tcode\tlevelreq\treqstr\treqdex\tgemapplytype\nSword\t4@A\t0\t10\t0\t0\n"),
            ("data/global/excel/skills.txt", "skill\t*Id\treqlevel\tcharclass\nQuest\t60\t-10\t\n"),
        ]);
        let ops = OpRules::parse_for(isc, |_| true).unwrap();
        let totals = |gear: &[Held]| {
            let base = [StatValue { stat: 0, param: 0, value: 100 }];
            crate::character_stats::totals(&base, &[], gear, &r, &ops, Some(80), &BTreeSet::new(), None)
        };
        let plain = decoded(vec![(StatListKind::Base, vec![])], 0);
        let set = |id: u32, record: u16, slot: u8| Held { quality: Some(ItemQuality::Set), row: WireRow::Row(record), ..held(id, "cap", Place::Equipped(slot), ID, &plain) };
        assert_eq!(totals(&[set(1, 0, 1)]), [(0, 100)]);
        assert_eq!(totals(&[set(1, 0, 1), set(2, 1, 3)]), [(0, 130)]);
        let ring_tail = decoded(vec![(StatListKind::Base, vec![stat(390, 10), stat(435, 3)])], 0);
        let ring = |id: u32, slot: u8| held(id, "rin", Place::Equipped(slot), ID, &ring_tail);
        assert_eq!(totals(&[set(1, 0, 1), set(2, 1, 3), ring(3, 7)]), [(0, 143), (329, 7)]);
        assert_eq!(totals(&[ring(3, 7), ring(4, 6)]), [(0, 120), (329, 14)], "each item rounds its own per-level value");
        let charm_tail = decoded(vec![(StatListKind::Base, vec![stat(45, 11), ItemStat { id: 97, param: 60, value: 1, val_shift: 0 }])], 0);
        let charm = Held { types: Some(Types { charm: true, ..Types::default() }), ..held(5, "cm1", Place::Bag { x: 0, y: 0 }, ID, &charm_tail) };
        assert!(totals(&[charm]).contains(&(45, 11)));
        let (socketed, compact) = (decoded(vec![(StatListKind::Base, vec![])], 1), InstanceTail::Compact);
        let gem = Held { types: Some(Types { gem: true, ..Types::default() }), ..held(7, "gsr", Place::Socket { parent: 6 }, ID, &compact) };
        assert_eq!(totals(&[held(6, "4@a", Place::Equipped(4), ID, &socketed), gem]), [(0, 100), (39, 7)]);
    }

    /// sets.txt rows of the fixture: SetA has two pieces, SetC three.
    fn with_sets(rules: &mut ItemRules, full: &str) {
        let slot = |func, stat: &str, val| PropertySlot { func, stat: stat.into(), val };
        rules.stats.extend([("armorclass".to_owned(), (31, 0)), ("item_fasterattackrate".to_owned(), (93, 0)), ("item_nonclassskill".to_owned(), (97, 0))]);
        rules.properties.as_mut().unwrap().extend([
            ("ac".to_owned(), vec![slot(1, "armorclass", 0)]),
            ("swing2".to_owned(), vec![slot(8, "item_fasterattackrate", 0)]),
            ("oskill".to_owned(), vec![slot(22, "item_nonclassskill", 0)]),
            ("untraced".to_owned(), vec![slot(77, "armorclass", 0)]),
        ]);
        let bonus = |code: &str, param, value| Mod { code: code.into(), param: Some(param), min: value, max: value };
        let sets = HashMap::from([
            ("SetA".to_owned(), SetBonus { partial: vec![None; 8], full: vec![bonus("swing2", 0, 20), bonus("oskill", 54, 3), bonus(full, 0, 15)] }),
            ("SetC".to_owned(), SetBonus { partial: vec![Some(bonus("ac", 0, 40)), None, Some(bonus("res-fire", 0, 9))], full: vec![bonus("res-all", 0, 25)] }),
        ]);
        rules.sets = Ok(sets);
        let items = rules.set_items.as_mut().unwrap();
        items.extend((0..3).map(|index| Some(SetItem { set: "SetC".into(), index: Some(index), add_func: 0 })));
    }

    #[test]
    fn worn_sets_add_their_partial_and_full_bonuses() {
        let mut rules = rules();
        with_sets(&mut rules, "res-all");
        let plain = decoded(vec![(StatListKind::Base, vec![])], 0);
        let piece = |id: u32, record: u16, slot: u8| Held { quality: Some(ItemQuality::Set), row: WireRow::Row(record), ..held(id, "cap", Place::Equipped(slot), ID, &plain) };
        let all = |held: &[Held]| known(item_layer(held, &rules, Some(10), &|_| true));
        assert_eq!(all(&[piece(1, 0, 1)]), NONE);
        assert_eq!(all(&[piece(1, 0, 1), piece(2, 1, 3)]), [(93, 20), (97, 3), (39, 15), (41, 15), (43, 15), (45, 15)]);
        assert_eq!(all(&[piece(1, 3, 1), piece(2, 4, 3)]), [(31, 40)], "two of three pieces: the first partial tier");
        assert_eq!(all(&[piece(1, 3, 1), piece(2, 4, 3), piece(3, 5, 8)]), [(31, 40), (39, 25), (41, 25), (43, 25), (45, 25)]);
        // a piece whose requirements are not met counts neither itself nor for the set
        let unusable = Held { flags: Some(ItemFlags(ID | ItemFlags::NO_EQUIP)), ..piece(3, 5, 8) };
        assert_eq!(all(&[piece(1, 3, 1), piece(2, 4, 3), unusable]), [(31, 40)]);
        // pieces only on the weapon switch give nothing
        assert_eq!(all(&[piece(1, 3, 11), piece(2, 4, 12)]), NONE);
    }

    /// Every complete installed set gives known strength, dexterity, defense and resistance bonuses.
    #[test]
    #[ignore = "requires installed D2R game files (D2R_GAME_FILES)"]
    fn installed_sets_have_known_bonuses() {
        let files = d2r_assets::gamefiles::require();
        let read = |path: &str| d2r_assets::item_catalog::CatalogFiles::read(files, path).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        let rules = ItemRules::parse(&read("data/global/excel/itemstatcost.txt").unwrap(), read);
        let wanted = |id: u16| relevant(id) || matches!(id, 0 | 2 | 31);
        for set in rules.sets.as_ref().unwrap().keys() {
            for pieces in 2..=6 {
                for m in rules.earned(set, pieces).unwrap() {
                    rules.fixed_mods(m, &wanted).unwrap_or_else(|why| panic!("{set}: {why}"));
                }
            }
        }
        let resist = |set: &str| {
            let mods = rules.earned(set, 6).unwrap();
            mods.iter().flat_map(|m| rules.fixed_mods(m, &|id| id == 39).unwrap()).map(|s| s.value).sum::<i32>()
        };
        assert_eq!(resist("Tal Rasha's Wrappings"), 50);
    }

    #[test]
    fn an_unknown_set_bonus_blanks_only_its_own_stat() {
        let mut rules = rules();
        with_sets(&mut rules, "untraced");
        let shield_tail = decoded(vec![(StatListKind::Set(0), vec![stat(39, 15)])], 0);
        let weapon_tail = decoded(vec![(StatListKind::Base, vec![])], 0);
        let shield = Held { quality: Some(ItemQuality::Set), row: WireRow::Row(1), ..held(1, "buc", Place::Equipped(5), ID, &shield_tail) };
        let weapon = Held { quality: Some(ItemQuality::Set), row: WireRow::Row(0), ..held(2, "swd", Place::Equipped(4), ID, &weapon_tail) };
        assert_eq!(known(item_layer(&[shield.clone()], &rules, Some(10), &relevant)), NONE);
        assert_eq!(known(item_layer(&[shield.clone(), weapon.clone()], &rules, Some(10), &relevant)), [(39, 15)]);
        assert!(matches!(item_layer(&[shield.clone(), weapon.clone()], &rules, Some(10), &|id| id == 31), Layer::Unknown(_)));
        rules.sets = Err("not read".into());
        assert!(matches!(item_layer(&[shield, weapon], &rules, Some(10), &relevant), Layer::Unknown(_)));
    }

    #[test]
    fn charms_with_skills_and_carried_copies() {
        let mut r = rules();
        r.uniques = Ok(vec![Unique { levelreq: 20, carry1: true }]);
        r.skills = Ok(HashMap::from([(54, SkillReq { level: 18, has_class: true }), (60, SkillReq { level: -10, has_class: false })]));
        let charm = |id: u32, place: Place, tail| Held {
            quality: Some(ItemQuality::Unique),
            row: WireRow::Row(0),
            types: Some(Types { charm: true, ..Types::default() }),
            ..held(id, "cm1", place, ID, tail)
        };
        let granting = |skill: u32| decoded(vec![(StatListKind::Base, vec![stat(39, 20), ItemStat { id: 97, param: skill, value: 1, val_shift: 0 }])], 0);
        let bag = |x, y| Place::Bag { x, y };
        let (quest, teleport) = (granting(60), granting(54));
        assert_eq!(known(item_layer(&[charm(1, bag(0, 0), &quest)], &r, Some(20), &relevant)), [(39, 20)]);
        assert_eq!(known(item_layer(&[charm(1, bag(0, 0), &quest)], &r, Some(19), &relevant)), NONE);
        // Teleport asks 18 of its class and 24 of the others: only between them the class matters
        assert_eq!(known(item_layer(&[charm(1, bag(0, 0), &teleport)], &r, Some(24), &relevant)), [(39, 20)]);
        assert!(matches!(item_layer(&[charm(1, bag(0, 0), &teleport)], &r, Some(22), &relevant), Layer::Unknown(_)));
        // one copy of a carry1 unique counts: a charm area first, then the top row, the left column and the unit id
        let extra = Place::Extra { page: 6, x: 9, y: 9 };
        let copies = [charm(1, bag(3, 1), &quest), charm(2, bag(5, 0), &quest), charm(3, extra, &quest), charm(4, bag(4, 0), &quest)];
        assert_eq!(idle_copies(&copies, &r), BTreeSet::from([1, 2, 4]));
        assert_eq!(idle_copies(&[copies[0].clone(), copies[1].clone(), copies[3].clone()], &r), BTreeSet::from([1, 2]));
        assert_eq!(known(item_layer(&copies, &r, Some(20), &relevant)), [(39, 20)]);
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

    #[test]
    fn non_level_op4_truncates_per_item_and_secondary_weapon_drops_damage_related() {
        let isc = "Stat\t*ID\tValShift\tdamagerelated\top\top param\top base\top stat1\top stat2\top stat3\n\
                   strength\t0\t0\t0\t\t\t\t\t\t\n\
                   tohit\t19\t0\t1\t\t\t\t\t\t\n\
                   armor_override_percent\t182\t0\t0\t\t\t\t\t\t\n\
                   item_skill_runemaster\t512\t0\t0\t\t\t\t\t\t\n\
                   item_rune_runemaster\t514\t0\t0\t4\t5\titem_skill_runemaster\tarmor_override_percent\t\t\n";
        let r = ItemRules::parse(isc, |_| None);
        let a = decoded(vec![(StatListKind::Base, vec![stat(512, 1), stat(514, 16)])], 0);
        let b = decoded(vec![(StatListKind::Base, vec![stat(514, 16)])], 0);
        let gear = [held(1, "cap", Place::Equipped(1), ID, &a), held(2, "arm", Place::Equipped(3), ID, &b)];
        // Per-item truncation: (2 * 16) >> 5 = 1 each, while (1 * 16) >> 5 = 0 each (never pooled to (1 * 32) >> 5 = 1).
        let state = [StatValue { stat: 512, param: 0, value: 1 }];
        assert_eq!(known(item_layer_with_unit(&[], &state, &gear, &r, Some(99), &|id| id == 182 || id == 514)), [(182, 1), (182, 1)]);
        assert_eq!(known(item_layer_with_unit(&[], &[], &gear, &r, Some(99), &|id| id == 182 || id == 514)), [(182, 0), (182, 0)]);

        let sec_tail = decoded(vec![(StatListKind::Base, vec![stat(0, 15), stat(19, 80)])], 0);
        let mut sec = held(3, "swd", Place::Equipped(5), ID, &sec_tail);
        sec.secondary_weapon = true;
        assert_eq!(known(item_layer(&[sec], &r, Some(99), &|id| id == 0 || id == 19)), [(0, 15)]);
    }
}
