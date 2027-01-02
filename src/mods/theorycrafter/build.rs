//! Builds and changes saved items from a JSON specification.
//!
//! Property to stat conversion follows the property function numbers of `properties.txt`. The result is the same
//! item model the save codec reads and writes, so an item made here is an ordinary saved item for the game server.

use d2_items::item_codec::*;
use d2_save::character::SavedItem;
use serde_json::{Value, json};

use super::affixes;
use super::data::{Affix, Base, Data, Named, PropRoll, PropertyGroup, Runeword};
use crate::mods::clanker::names::norm;

/// Splitmix64, seeded from the operating system or from a fixed value.
pub struct Rng(u64);

impl Rng {
    pub fn from_os() -> Self {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u8(0);
        Self(h.finish())
    }

    pub fn seeded(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

/// Which value a variable property takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Roll {
    #[default]
    Max,
    Min,
    Average,
    Random,
    /// One value, as far as the property allows it.
    At(i64),
}

impl Roll {
    pub const ALL: [(Self, &'static str); 4] =
        [(Self::Max, "max"), (Self::Min, "min"), (Self::Average, "average"), (Self::Random, "random")];

    pub fn parse(name: &str) -> Result<Self, String> {
        let wanted = norm(name);
        Self::ALL
            .into_iter()
            .find(|(_, n)| *n == wanted)
            .map(|(r, _)| r)
            .ok_or_else(|| format!("unknown roll '{name}', use max, min, average or random"))
    }

    pub(super) fn pick(self, min: i64, max: i64, rng: &mut Rng) -> i64 {
        match self {
            Self::Max => max,
            Self::Min => min,
            Self::At(v) => v.clamp(min, max.max(min)),
            Self::Average => min + (max - min) / 2,
            Self::Random => min + rng.below((max - min + 1).max(1) as u64) as i64,
        }
    }
}

pub struct Builder<'a> {
    pub data: &'a Data,
    pub rng: Rng,
    /// The class a random-class property takes.
    pub class: Option<u8>,
    pub roll: Roll,
    pub warnings: Vec<String>,
}

pub fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub fn int(v: &Value, key: &str) -> Option<i64> {
    match v.get(key)? {
        Value::String(s) => s.trim().parse().ok(),
        n => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
    }
}

pub fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn number(s: &str) -> Option<i64> {
    s.trim().parse().ok()
}

/// Stats of one list while properties add to it, with the property effects that are not stats.
#[derive(Default)]
struct Acc {
    stats: Vec<Stat>,
    defense_bumps: u32,
    sockets: Option<i64>,
    ethereal: bool,
    durability_percent: i64,
}

impl Acc {
    fn add(&mut self, id: u32, param: u32, value: i64, set: bool) {
        if value == 0 {
            return;
        }
        match self.stats.iter_mut().find(|s| s.id == id && s.param == param) {
            Some(s) if set => s.value = value,
            Some(s) => s.value += value,
            None => self.stats.push(Stat { id, param, value }),
        }
    }
}

fn stat_id(data: &Data, name: &str) -> Result<u32, String> {
    data.stat_id(name).ok_or_else(|| format!("unknown stat '{name}', search the stats first"))
}

fn skill_param(data: &Data, text: &str) -> Result<i64, String> {
    if text.trim().is_empty() {
        return Ok(0);
    }
    number(text)
        .or_else(|| data.skill_id(text).map(i64::from))
        .ok_or_else(|| format!("unknown skill '{text}'"))
}

/// The skill level of chance-to-cast and charge properties whose row gives none.
fn auto_skill_level(data: &Data, skill: i64, max: i64, ilvl: i64) -> i64 {
    let info = data.skills.get(&(skill as u32));
    let required = info.map_or(1, |i| i.req_level);
    if max > 0 {
        max
    } else if max < 0 {
        ((ilvl - required) / ((99 - required).max(1) / -max).max(1)).max(1)
    } else {
        let cap = info.map(|i| i.max_level).filter(|m| *m > 0).unwrap_or(20);
        ((ilvl - required) / 4 + 1).clamp(1, cap)
    }
}

/// Orders a stat list as the game stores it, adds the followers of grouped stats and checks every value fits.
pub fn finish_list(data: &Data, mut stats: Vec<Stat>) -> Result<Vec<Stat>, String> {
    let followers: Vec<u32> = stats.iter().filter(|s| s.value != 0).flat_map(|s| grouped(s.id)).copied().collect();
    stats.retain(|s| s.value != 0 || followers.contains(&s.id));
    for id in followers {
        if !stats.iter().any(|s| s.id == id) {
            stats.push(Stat { id, param: 0, value: 0 });
        }
    }
    stats.sort_by_key(|s| (s.id, s.param));
    for s in &stats {
        let info = data.stats.get(&s.id).ok_or_else(|| format!("unknown stat {}", s.id))?;
        if info.save_bits == 0 {
            return Err(format!("the save format has no room for stat {} ({}) on items", info.name, s.id));
        }
        let raw = s.value + info.save_add;
        if raw < 0 || (info.save_bits < 32 && raw >= 1 << info.save_bits) {
            let top = (1i64 << info.save_bits.min(32)) - 1 - info.save_add;
            return Err(format!("{} can be {} to {top} on an item, not {}", info.name, -info.save_add, s.value));
        }
        if grouped(s.id).is_empty() && info.save_param_bits < 32 && u64::from(s.param) >= 1u64 << info.save_param_bits {
            return Err(format!("{} does not take the parameter {}", info.name, s.param));
        }
    }
    Ok(stats)
}

fn damage(data: &Data, base: &Base, acc: &mut Acc, value: i64, max: bool, set: bool) -> Result<(), String> {
    let weapon = data.item_is(&base.code, "weap");
    let throwable = base.types.iter().any(|t| data.types.get(t).is_some_and(|t| t.throwable));
    let i = usize::from(max);
    let (one, two, thrown) = (base.damage[i], base.damage_two_hand[i], base.damage_throw[i]);
    let names = if max {
        ["maxdamage", "secondary_maxdamage", "item_throw_maxdamage"]
    } else {
        ["mindamage", "secondary_mindamage", "item_throw_mindamage"]
    };
    // A reduction leaves at least one point of base damage.
    let limited = |base: i64| if base != 0 && base + value <= 0 { 1 - base } else { value };
    if !weapon || one != 0 || two == 0 {
        acc.add(stat_id(data, names[0])?, 0, limited(one), set);
    }
    if !weapon || two != 0 || one == 0 {
        acc.add(stat_id(data, names[1])?, 0, limited(two), set);
    }
    if !weapon || throwable {
        acc.add(stat_id(data, names[2])?, 0, limited(thrown), set);
    }
    Ok(())
}

fn named<'a>(found: Option<&'a Named>, kind: &str, name: &str) -> Result<&'a Named, String> {
    found.ok_or_else(|| format!("no {kind} item named '{name}'"))
}

/// Skill level and skill of an event or charge, packed as the stat parameter.
pub fn leveled_skill(level: i64, skill: i64) -> u32 {
    ((level & 63) | (skill << 6)) as u32
}

impl<'a> Builder<'a> {
    pub fn new(data: &'a Data, class: Option<u8>, roll: Roll) -> Self {
        Self { data, rng: Rng::from_os(), class, roll, warnings: Vec::new() }
    }

    fn apply(&mut self, base: &Base, ilvl: i64, p: &PropRoll, acc: &mut Acc) -> Result<(), String> {
        let data = self.data;
        if let Some(group) = data.property_groups.get(&p.code.to_ascii_lowercase()) {
            return self.apply_group(base, ilvl, p, group, acc);
        }
        let property = data.properties.get(&p.code.to_ascii_lowercase()).ok_or_else(|| format!("unknown property '{}'", p.code))?;
        let mut min = number(&p.min).unwrap_or(0);
        let mut max = number(&p.max).unwrap_or(min);
        if max < min && property.funcs.first().is_none_or(|f| f.func != 11 && f.func != 19) {
            std::mem::swap(&mut min, &mut max);
        }
        let roll = self.roll.pick(min, max, &mut self.rng);
        let mut first = 0;
        for (i, f) in property.funcs.iter().enumerate() {
            let stat = || match f.stat.as_str() {
                "" => Err(format!("property '{}' function {} names no stat", p.code, f.func)),
                name => stat_id(data, name),
            };
            let set = f.set;
            let value = match f.func {
                1 | 2 | 8 | 13 => {
                    let id = stat()?;
                    if f.func == 2 || [Some(id)].iter().any(|i| *i == data.stat_id("armorclass") || *i == data.stat_id("item_armor_percent")) {
                        acc.defense_bumps += 1;
                    }
                    if f.func == 13 {
                        acc.durability_percent += roll;
                    }
                    acc.add(id, 0, roll, set);
                    roll
                }
                3 => {
                    let v = if first != 0 { first } else { roll };
                    acc.add(stat()?, 0, v, set);
                    v
                }
                5 | 6 => {
                    damage(data, base, acc, roll, f.func == 6, set)?;
                    roll
                }
                7 => {
                    acc.add(stat_id(data, "item_mindamage_percent")?, 0, roll, set);
                    acc.add(stat_id(data, "item_maxdamage_percent")?, 0, roll, set);
                    roll
                }
                10 => {
                    let tab = skill_param(data, &p.par)?;
                    acc.add(stat()?, (tab % 3 + 8 * (tab / 3)) as u32, roll, set);
                    roll
                }
                11 => {
                    let skill = skill_param(data, &p.par)?;
                    let chance = if min <= 0 { 5 } else { min };
                    acc.add(stat()?, leveled_skill(auto_skill_level(data, skill, max, ilvl), skill), chance, set);
                    chance
                }
                12 => {
                    let level = skill_param(data, &p.par)?;
                    acc.add(stat()?, roll as u32, level, set);
                    level
                }
                14 => {
                    acc.sockets = Some(roll.max(1));
                    roll
                }
                15 | 16 => {
                    let (v, plain) = if f.func == 15 { (min, "mindamage") } else { (max, "maxdamage") };
                    let id = stat()?;
                    if Some(id) == data.stat_id(plain) {
                        damage(data, base, acc, v, f.func == 16, set)?;
                    } else {
                        acc.add(id, 0, v, set);
                    }
                    v
                }
                17 => {
                    let v = number(&p.par).filter(|v| *v != 0).unwrap_or(roll);
                    acc.add(stat()?, 0, v, set);
                    v
                }
                18 => {
                    // By time of day: the period and the biased limits share the stat's value.
                    let period = number(&p.par).unwrap_or(0);
                    if !(0..=3).contains(&period) || !(-256..768).contains(&min) || !(-256..768).contains(&max) {
                        return Err(format!("property '{}' takes a period 0 to 3 and limits -256 to 767", p.code));
                    }
                    let v = period + 4 * ((min + 256) + ((max + 256) << 10));
                    acc.add(stat()?, 0, v, set);
                    v
                }
                19 => {
                    let skill = skill_param(data, &p.par)?;
                    let charges = if min > 0 { min.min(255) } else { 5 };
                    acc.add(stat()?, leveled_skill(auto_skill_level(data, skill, max, ilvl), skill), charges | (charges << 8), true);
                    charges
                }
                20 => {
                    acc.add(stat_id(data, "item_indesctructible")?, 0, 1, false);
                    1
                }
                21 => {
                    acc.add(stat()?, f.val as u32, roll, set);
                    roll
                }
                22 | 24 => {
                    acc.add(stat()?, skill_param(data, &p.par)? as u32, roll, set);
                    roll
                }
                23 => {
                    acc.ethereal = true;
                    1
                }
                36 => {
                    let class = self.class.map(i64::from).filter(|c| (min..=max).contains(c)).unwrap_or(roll);
                    acc.add(stat()?, class as u32, f.val, set);
                    f.val
                }
                other => return Err(format!("property '{}' uses function {other}, which this editor cannot build", p.code)),
            };
            if i == 0 {
                first = value;
            }
        }
        Ok(())
    }

    fn apply_group(&mut self, base: &Base, ilvl: i64, p: &PropRoll, group: &PropertyGroup, acc: &mut Acc) -> Result<(), String> {
        let mut choices = group.choices.clone();
        let draws = match group.mode {
            0 => choices.len() as i64,
            1 | 2 => {
                let min = number(&p.min).unwrap_or(0);
                self.roll.pick(min, number(&p.max).unwrap_or(min).max(min), &mut self.rng)
            }
            mode => return Err(format!("property group '{}' uses pick mode {mode}, which this editor cannot build", p.code)),
        };
        for n in 0..draws {
            let index = if group.mode == 0 {
                n as usize
            } else {
                let total: i64 = choices.iter().map(|c| c.weight).sum();
                if total == 0 {
                    break;
                }
                let mut at = self.rng.below(total as u64) as i64;
                choices.iter().position(|c| { at -= c.weight; at < 0 }).unwrap_or(0)
            };
            let choice = &choices[index];
            // The parameter is a choice, for example of a skill tab, and has no best roll.
            let par = match (number(&choice.param[0]), number(&choice.param[1])) {
                (Some(min), Some(max)) if max > min => Roll::Random.pick(min, max, &mut self.rng).to_string(),
                _ => choice.param[0].clone(),
            };
            let roll = PropRoll { code: choice.code.clone(), par, min: choice.value[0].to_string(), max: choice.value[1].to_string() };
            self.apply(base, ilvl, &roll, acc)?;
            if group.mode == 2 {
                choices[index].weight = 0;
            }
        }
        Ok(())
    }

    /// Lowers values of the game's own rows to what the save's fields hold. The newest table has such a row.
    fn fit(&mut self, acc: &mut Acc) {
        for s in &mut acc.stats {
            let Some(info) = self.data.stats.get(&s.id).filter(|i| i.save_bits > 0) else { continue };
            let (low, high) = info.item_range();
            if !(low..=high).contains(&s.value) {
                let value = s.value.clamp(low, high);
                self.warnings.push(format!("{} is {value}: a save cannot hold the {} of the game's table", info.name, s.value));
                s.value = value;
            }
        }
    }

    fn props_list(&mut self, base: &Base, ilvl: i64, props: &[PropRoll]) -> Result<Vec<Stat>, String> {
        let mut acc = Acc::default();
        for p in props {
            self.apply(base, ilvl, p, &mut acc)?;
        }
        self.fit(&mut acc);
        finish_list(self.data, acc.stats)
    }

    /// The stats one property gives on `base`.
    pub fn property_stats(&mut self, base: &Base, p: &PropRoll) -> Result<Vec<Stat>, String> {
        self.props_list(base, 99, std::slice::from_ref(p))
    }

    /// `{"stat": name or id, "value": n}` with the parameter as `param`, `skill`, `class`, `tab`, `level` or `charges`.
    fn explicit(&self, v: &Value) -> Result<Stat, String> {
        let data = self.data;
        let name = match v.get("stat") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return Err(format!("a stat entry needs 'stat': {v}")),
        };
        let id = stat_id(data, &name)?;
        let info = &data.stats[&id];
        let named = |key: &str| match v.get(key) {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let skill = named("skill").map(|s| data.skill_id(&s).ok_or_else(|| format!("unknown skill '{s}'"))).transpose()?;
        let class = named("class")
            .map(|c| data.class(&c).map(|c| u32::from(c.id)).ok_or_else(|| format!("unknown class '{c}'")))
            .transpose()?;
        let mut value = int(v, "value").unwrap_or(0);
        let param = if let Some(p) = int(v, "param") {
            p as u32
        } else if info.name == "item_addskill_tab" {
            let of_skill = skill.and_then(|s| data.skills.get(&s));
            let class = class.or_else(|| of_skill?.class.map(u32::from)).ok_or("item_addskill_tab needs 'class' and 'tab' (0 to 2), or a 'skill' of the tab")?;
            let tab = int(v, "tab").or_else(|| of_skill.map(|s| s.page - 1)).ok_or("item_addskill_tab needs 'tab' (0 to 2)")?;
            class * 8 + tab.clamp(0, 2) as u32
        } else if info.name == "item_addclassskills" {
            class.ok_or("item_addclassskills needs 'class'")?
        } else if matches!(info.encode, 2 | 3) {
            let skill = skill.ok_or_else(|| format!("{} needs 'skill'", info.name))?;
            if info.encode == 3 {
                let charges = int(v, "charges").unwrap_or(value.max(1)).clamp(0, 255);
                value = charges | (int(v, "max_charges").unwrap_or(charges).clamp(0, 255) << 8);
            }
            leveled_skill(int(v, "level").unwrap_or(1).clamp(1, 63), i64::from(skill))
        } else {
            skill.unwrap_or(0)
        };
        Ok(Stat { id, param, value })
    }

    /// What one property gives at a roll, before the limits of the save's fields, with the sockets it opens.
    pub(super) fn raw(&mut self, base: &Base, ilvl: i64, p: &PropRoll, roll: Roll) -> Result<(Vec<Stat>, Option<i64>), String> {
        let outer = std::mem::replace(&mut self.roll, roll);
        let mut acc = Acc::default();
        let done = self.apply(base, ilvl, p, &mut acc);
        self.roll = outer;
        done.map(|()| (acc.stats, acc.sockets))
    }

    pub(super) fn affix(&self, affixes: &[Affix], code: &str, ilvl: i64, v: Option<&Value>) -> Result<Option<u32>, String> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => {
                let id = n.as_u64().filter(|id| *id <= affixes.len() as u64).ok_or_else(|| format!("affix {n} is not in the tables"))? as u32;
                Ok((id != 0).then_some(id))
            }
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::String(s)) => {
                let wanted = norm(s);
                let same: Vec<_> = affixes.iter().filter(|a| norm(&a.name) == wanted).collect();
                // Rows share names across item types and tiers: prefer the strongest row that can roll here.
                same.iter()
                    .filter(|a| a.level <= ilvl && self.data.fits(code, &a.include, &a.exclude))
                    .max_by_key(|a| a.level)
                    .or_else(|| same.iter().max_by_key(|a| a.level))
                    .map(|a| Some(a.id))
                    .ok_or_else(|| format!("no affix named '{s}'"))
            }
            Some(other) => Err(format!("bad affix {other}")),
        }
    }

    fn rare_name(&self, v: Option<&Value>, prefix: bool) -> Result<u32, String> {
        let data = self.data;
        let split = data.rare_suffixes + 1;
        let range = if prefix { split..data.rare_names.len() } else { 1..split };
        match v {
            Some(Value::Number(n)) => Ok(n.as_u64().unwrap_or(0) as u32),
            Some(Value::String(s)) => {
                let wanted = norm(s);
                let found = range.clone().find(|i| norm(&data.rare_names[*i]) == wanted);
                found.map(|i| i as u32).ok_or_else(|| format!("no rare name '{s}'"))
            }
            _ => Ok(range.start as u32),
        }
    }

    /// Adds the affix of a specification to an item that is being made. Returns its id.
    fn add_affix(&mut self, base: &Base, ilvl: i64, slot: usize, v: Option<&Value>, acc: &mut Acc) -> Result<Option<u32>, String> {
        let Some(chosen) = self.chosen(slot, &base.code, ilvl, v)? else { return Ok(None) };
        let data = self.data;
        let affix = affixes::affix(data, slot, chosen.id).ok_or_else(|| format!("affix {} is not in the tables", chosen.id))?;
        let rolls = self.rolls(base, ilvl, affix, &chosen.values)?;
        for (p, roll) in affix.mods.iter().zip(rolls) {
            let outer = std::mem::replace(&mut self.roll, roll);
            let done = self.apply(base, ilvl, p, acc);
            self.roll = outer;
            done?;
        }
        Ok(Some(chosen.id))
    }

    fn children(&mut self, specs: &[Value]) -> Result<Vec<SavedItem>, String> {
        specs.iter().enumerate().map(|(i, c)| Ok(seat(self.create(c)?, i as u32))).collect()
    }

    fn runeword(&mut self, base: &Base, name: &str, ilvl: i64, children: &mut Vec<SavedItem>) -> Result<(u32, Vec<Stat>), String> {
        let data = self.data;
        let rw: &Runeword = data.runeword(name).ok_or_else(|| format!("no runeword named '{name}'"))?;
        let have: Vec<String> = children.iter().map(|c| c.item.code_str()).collect();
        if have.is_empty() {
            *children = self.children(&rw.runes.iter().map(|r| json!({ "code": r })).collect::<Vec<_>>())?;
        } else if have != rw.runes {
            return Err(format!("{} needs the runes {}, the item has {}", rw.name, rw.runes.join(" "), have.join(" ")));
        }
        if !data.fits(&base.code, &rw.include, &rw.exclude) {
            self.warnings.push(format!("{} cannot be made in {} by normal play", rw.name, base.name));
        }
        let id = rw.string_id.ok_or_else(|| format!("{} has no string id", rw.name))?;
        Ok((id, self.props_list(base, ilvl, &rw.props)?))
    }

    /// Makes a new item. Placement is set by the caller.
    pub fn create(&mut self, spec: &Value) -> Result<SavedItem, String> {
        let data = self.data;
        let as_code;
        let v = match spec {
            Value::String(code) => {
                as_code = json!({ "code": code });
                &as_code
            }
            v => v,
        };
        let outer = self.roll;
        if let Some(roll) = text(v, "roll") {
            self.roll = Roll::parse(roll)?;
        }
        let made = self.create_rolled(v, data);
        self.roll = outer;
        made
    }

    fn create_rolled(&mut self, v: &Value, data: &'a Data) -> Result<SavedItem, String> {
        for only in ["affixes", "affix_ids", "remove_stats", "clear_stats"] {
            if v.get(only).is_some_and(|x| !x.is_null()) {
                return Err(format!("'{only}' changes an item that stays as it is otherwise, not a new one"));
            }
        }
        let quality = match text(v, "quality") {
            Some(q) => norm(q),
            None => ["unique", "set", "magic", "rare", "crafted"].into_iter().find(|k| v.get(k).is_some()).unwrap_or("normal").into(),
        };
        let row = match quality.as_str() {
            "unique" => {
                let name = text(v, "unique").or(text(v, "code")).ok_or("a unique item needs 'unique' with its name")?;
                Some(named(data.unique(name), "unique", name)?)
            }
            "set" => {
                let name = text(v, "set").ok_or("a set item needs 'set' with its name")?;
                Some(named(data.set_item(name), "set", name)?)
            }
            _ => None,
        };
        let wanted = match (text(v, "code"), row) {
            (Some(code), _) => code,
            (None, Some(row)) => &row.code,
            (None, None) => return Err("an item needs 'code' (a base code or name), 'unique' or 'set'".into()),
        };
        let base = data.base(wanted).ok_or_else(|| format!("no item base '{wanted}'"))?;
        let code = base.code.as_str();
        if let Some(row) = row
            && row.code != code
            && !data.item_is(code, &row.code)
            && !data.bases.get(&row.code).is_some_and(|b| b.tiers.iter().any(|t| t == code))
        {
            self.warnings.push(format!("{} is normally a {}", row.name, data.bases.get(&row.code).map_or(row.code.as_str(), |b| &b.name)));
        }
        let mut code_bytes = *b"    ";
        code_bytes[..code.len().min(4)].copy_from_slice(&code.as_bytes()[..code.len().min(4)]);
        let mut item = Item {
            flags: F_JUSTSAVED | if flag(v, "identified").unwrap_or(true) { F_IDENTIFIED } else { 0 },
            format: 101,
            mode: MODE_STORED,
            ground: None,
            body_loc: 0,
            x: 0,
            y: 0,
            page: 1,
            ear: None,
            code: code_bytes,
            gold: None,
            quest_diff: None,
            name: personal_name(v)?,
            realm: None,
            ext: None,
            socketed: Vec::new(),
        };
        if base.compact {
            let extended = ["props", "stats", "socketed", "sockets", "runeword", "ethereal"];
            if quality != "normal" || extended.iter().any(|k| v.get(k).is_some_and(|x| *x != json!(false) && *x != json!([]) && !x.is_null())) {
                return Err(format!("{} is a simple item: it has no quality, stats or sockets", base.name));
            }
            item.flags |= F_COMPACT;
            item.name = None;
            if data.item_is(code, "gold") {
                return Err("gold is a character value, set it on the character".into());
            }
            if base.quest && base.quest_diff_check {
                item.quest_diff = Some(int(v, "quest_difficulty").unwrap_or(0));
            }
            return Ok(saved(item, Vec::new()));
        }
        if item.name.is_some() {
            item.flags |= F_PERSONALIZED;
        }
        let ilvl = int(v, "ilvl").unwrap_or(99).clamp(1, 99);
        let mut acc = Acc::default();
        let mut set_lists = Vec::new();
        let mut set_mask = None;
        let q = match quality.as_str() {
            "normal" => Quality::Normal(NormalData {
                charm: data.item_is(code, "char").then_some((0, 0)),
                body_part: (data.item_is(code, "body") && !data.item_is(code, "play")).then_some(int(v, "monster").unwrap_or(0) as u32),
                scroll: (data.item_is(code, "scro") || data.item_is(code, "book")).then_some(u32::from(code == "ibk" || code == "isc")),
            }),
            "low" | "inferior" => Quality::Low(int(v, "low_type").unwrap_or(0).clamp(0, 3) as u32),
            "superior" => Quality::Superior(int(v, "superior_type").unwrap_or(0).clamp(0, 7) as u32),
            "magic" => {
                let m = v.get("magic").unwrap_or(&Value::Null);
                let prefix = self.add_affix(base, ilvl, 0, m.get("prefix"), &mut acc)?;
                let suffix = self.add_affix(base, ilvl, 1, m.get("suffix"), &mut acc)?;
                Quality::Magic { prefix: prefix.unwrap_or(0), suffix: suffix.unwrap_or(0) }
            }
            "rare" | "crafted" => {
                let r = v.get(&quality).unwrap_or(&Value::Null);
                let name1 = self.rare_name(r.get("prefix"), true)?;
                let name2 = self.rare_name(r.get("suffix"), false)?;
                let mut affixes = [None; 6];
                for (k, key) in ["prefixes", "suffixes"].into_iter().enumerate() {
                    let wanted = list(r, key);
                    if wanted.len() > 3 {
                        return Err(format!("a {quality} item has at most three {key}"));
                    }
                    for (j, a) in wanted.iter().enumerate() {
                        affixes[j * 2 + k] = self.add_affix(base, ilvl, j * 2 + k, Some(a), &mut acc)?;
                    }
                }
                if quality == "rare" { Quality::Rare { name1, name2, affixes } } else { Quality::Crafted { name1, name2, affixes } }
            }
            "unique" | "set" => {
                let row = row.expect("looked up above");
                for p in &row.props {
                    self.apply(base, ilvl, p, &mut acc)?;
                }
                if quality == "unique" {
                    Quality::Unique(row.id)
                } else {
                    let mut mask = 0;
                    for (k, props) in row.bonuses.iter().enumerate() {
                        let stats = self.props_list(base, ilvl, props)?;
                        if !stats.is_empty() {
                            mask |= 1 << k;
                            set_lists.push(stats);
                        }
                    }
                    set_mask = Some(mask);
                    Quality::Set(row.id)
                }
            }
            other => return Err(format!("unknown quality '{other}'")),
        };
        self.fit(&mut acc);
        self.add_props_and_stats(v, base, ilvl, &mut acc)?;

        let mut children = self.children(list(v, "socketed"))?;
        let mut lists = vec![finish_list(data, acc.stats)?];
        lists.extend(set_lists);
        let mut runeword = None;
        if let Some(name) = text(v, "runeword") {
            if !matches!(quality.as_str(), "normal" | "superior") {
                return Err("a runeword needs a normal or superior base".into());
            }
            let (id, stats) = self.runeword(base, name, ilvl, &mut children)?;
            runeword = Some(id);
            lists.push(stats);
            item.flags |= F_RUNEWORD;
        }
        let allowed = data.max_sockets(base, ilvl);
        let sockets = int(v, "sockets")
            .or(acc.sockets.map(|s| s.min(allowed)))
            .or((!children.is_empty()).then_some(children.len() as i64))
            .filter(|n| *n != 0);
        if let Some(n) = sockets {
            self.check_sockets(base, ilvl, n, children.len(), runeword.is_some())?;
            item.flags |= F_SOCKETED;
        }
        let ethereal = flag(v, "ethereal").unwrap_or(false) || acc.ethereal;
        if ethereal {
            item.flags |= F_ETHEREAL;
            if matches!(quality.as_str(), "set" | "low" | "inferior") || base.quest || base.no_durability {
                self.warnings.push(format!("the game does not drop an ethereal {quality} {}", base.name));
            }
        }
        let armor = data.item_is(code, "armo");
        let (max_dur, cur_dur) = if armor || data.item_is(code, "weap") {
            let max = int(v, "max_durability").unwrap_or(base_durability(base, ethereal));
            let current = int(v, "durability").unwrap_or(max * (100 + acc.durability_percent) / 100);
            (Some(max), (max != 0).then_some(current))
        } else {
            (None, None)
        };
        let variants = data.types.get(&base.types[0]).map_or(0, |t| t.var_inv_gfx);
        item.ext = Some(Extended {
            n_socketed: children.len() as u32,
            seed: self.rng.next() as u32,
            ilvl: ilvl as u32,
            quality: q,
            gfx: (variants > 0).then(|| int(v, "gfx").map_or_else(|| self.rng.below(variants as u64), |g| g.clamp(0, variants - 1) as u64) as u32),
            auto_affix: None,
            runeword,
            defense: armor.then(|| int(v, "defense").unwrap_or_else(|| self.base_defense(base, acc.defense_bumps, ethereal))),
            max_dur,
            cur_dur,
            gold: None,
            quantity: base.stackable.then(|| int(v, "quantity").unwrap_or(base.max_stack).clamp(0, 511) as u32),
            sockets: sockets.map(|n| n as u32),
            set_mask,
            lists,
        });
        check_fields(data, item.ext.as_ref())?;
        Ok(saved(item, children))
    }

    fn add_props_and_stats(&mut self, v: &Value, base: &Base, ilvl: i64, acc: &mut Acc) -> Result<(), String> {
        for p in list(v, "props") {
            let cell = |key: &str| match p.get(key) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            let roll = PropRoll { code: cell("prop"), par: cell("par"), min: cell("min"), max: cell("max") };
            self.apply(base, ilvl, &roll, acc)?;
        }
        for s in list(v, "stats") {
            let s = self.explicit(s)?;
            acc.stats.retain(|have| have.id != s.id || have.param != s.param);
            acc.stats.push(s);
        }
        Ok(())
    }

    fn base_defense(&mut self, base: &Base, bumps: u32, ethereal: bool) -> i64 {
        // An item with enhanced defense starts one above the best plain roll.
        let plain = if bumps > 0 { base.ac[1] + i64::from(bumps) } else { self.roll.pick(base.ac[0], base.ac[1], &mut self.rng) };
        if ethereal { plain * 3 / 2 } else { plain }
    }

    fn check_sockets(&mut self, base: &Base, ilvl: i64, n: i64, filled: usize, runeword: bool) -> Result<(), String> {
        let hard = (base.size[0] * base.size[1]).min(6) as i64;
        let allowed = self.data.max_sockets(base, ilvl);
        if base.gem_sockets == 0 || !(1..=hard).contains(&n) {
            return Err(format!("{} cannot have {n} sockets", base.name));
        }
        if n > allowed {
            self.warnings.push(format!("{} takes at most {allowed} sockets at item level {ilvl} in normal play", base.name));
        }
        if filled as i64 > n || (runeword && filled as i64 != n) {
            return Err(format!("{n} sockets do not match {filled} socketed items"));
        }
        Ok(())
    }

    /// Whether `spec` makes the item anew instead of changing single values.
    pub fn is_replacement(spec: &Value) -> bool {
        ["quality", "unique", "set", "magic", "rare", "crafted"].iter().any(|k| spec.get(k).is_some())
    }

    /// Changes an existing item and keeps its place. Identity fields make it anew at the same place.
    pub fn modify(&mut self, old: &SavedItem, spec: &Value) -> Result<SavedItem, String> {
        let data = self.data;
        if Self::is_replacement(spec) || old.item.ext.is_none() {
            let mut spec = spec.clone();
            if text(&spec, "code").is_none() && text(&spec, "unique").is_none() && text(&spec, "set").is_none() {
                spec["code"] = json!(old.item.code_str());
            }
            let mut new = self.create(&spec)?;
            place_like(&mut new.item, &old.item);
            return Ok(new);
        }
        let outer = self.roll;
        if let Some(roll) = text(spec, "roll") {
            self.roll = Roll::parse(roll)?;
        }
        let changed = self.modify_in_place(old, spec, data);
        self.roll = outer;
        changed
    }

    fn modify_in_place(&mut self, old: &SavedItem, v: &Value, data: &'a Data) -> Result<SavedItem, String> {
        let mut new = old.clone();
        let old_code = old.item.code_str();
        let old_base = data.bases.get(&old_code).ok_or_else(|| format!("'{old_code}' is not in the tables"))?;
        let base = match text(v, "code") {
            Some(name) => data.base(name).ok_or_else(|| format!("no item base '{name}'"))?,
            None => old_base,
        };
        if base.code != old_base.code {
            if base.compact || base.family != old_base.family {
                return Err(format!("{} cannot become {} and keep its stats", old_base.name, base.name));
            }
            let mut bytes = *b"    ";
            bytes[..base.code.len().min(4)].copy_from_slice(&base.code.as_bytes()[..base.code.len().min(4)]);
            new.item.code = bytes;
        }
        let set_flag = |flags: &mut u32, bit: u32, on: bool| if on { *flags |= bit } else { *flags &= !bit };
        if let Some(on) = flag(v, "identified") {
            set_flag(&mut new.item.flags, F_IDENTIFIED, on);
        }
        if v.get("personalized").is_some() {
            new.item.name = personal_name(v)?;
            let on = new.item.name.is_some();
            set_flag(&mut new.item.flags, F_PERSONALIZED, on);
        }
        let was_ethereal = old.item.flags & F_ETHEREAL != 0;
        let ethereal = flag(v, "ethereal").unwrap_or(was_ethereal);
        set_flag(&mut new.item.flags, F_ETHEREAL, ethereal);

        let mut ext = new.item.ext.take().expect("checked by the caller");
        if let Some(ilvl) = int(v, "ilvl") {
            ext.ilvl = ilvl.clamp(1, 99) as u32;
        }
        let ilvl = i64::from(ext.ilvl);
        let rebuilt = base.code != old_base.code || ethereal != was_ethereal;
        if let Some(defense) = ext.defense {
            let plain = if was_ethereal { (defense * 2 + 2) / 3 } else { defense };
            let plain = if base.code != old_base.code { self.base_defense(base, 0, false) } else { plain };
            let changed = if !rebuilt { defense } else if ethereal { plain * 3 / 2 } else { plain };
            ext.defense = Some(int(v, "defense").unwrap_or(changed));
        }
        if let Some(max) = ext.max_dur {
            let max = int(v, "max_durability").unwrap_or(if rebuilt { base_durability(base, ethereal) } else { max });
            ext.max_dur = Some(max);
            let current = int(v, "durability").unwrap_or(if rebuilt { max } else { ext.cur_dur.unwrap_or(max) });
            ext.cur_dur = (max != 0).then_some(current);
        }
        if let (Some(q), true) = (int(v, "quantity"), ext.quantity.is_some()) {
            ext.quantity = Some(q.clamp(0, 511) as u32);
        }
        if let (Some(g), true) = (int(v, "gfx"), ext.gfx.is_some()) {
            ext.gfx = Some(g.clamp(0, 7) as u32);
        }

        if ext.lists.is_empty() {
            ext.lists.push(Vec::new());
        }
        if flag(v, "clear_stats") == Some(true) {
            ext.lists[0].clear();
        }
        let mut opened = None;
        if let Some(change) = v.get("affixes") {
            opened = self.change_affixes(base, &mut ext, change)?;
            if v.get("sockets").is_none() && v.get("socketed").is_none() && opened.is_some_and(|n| n < new.socketed.len() as i64) {
                return Err("the affix gave the sockets: empty them first".into());
            }
        }
        if let Some(ids) = v.get("affix_ids") {
            // The editor names the finished stats itself.
            let id = |key: &str, j: usize| ids[key][j].as_u64().map(|i| i as u32);
            affixes::store(&mut ext.quality, std::array::from_fn(|i| id(if affixes::is_prefix(i) { "prefixes" } else { "suffixes" }, i / 2)))?;
        }
        for entry in list(v, "remove_stats") {
            let wanted = match entry {
                Value::Object(_) => self.explicit(entry).map(|s| (s.id, Some(s.param)))?,
                Value::String(s) => (stat_id(data, s)?, None),
                other => (stat_id(data, &other.to_string())?, None),
            };
            let before: usize = ext.lists.iter().map(Vec::len).sum();
            for stats in &mut ext.lists {
                let hit = |s: &Stat| s.id == wanted.0 && wanted.1.is_none_or(|p| p == s.param);
                if stats.iter().any(hit) {
                    stats.retain(|s| !hit(s) && !grouped(wanted.0).contains(&s.id));
                }
            }
            if before == ext.lists.iter().map(Vec::len).sum::<usize>() {
                self.warnings.push(format!("the item does not have {}", data.stats[&wanted.0].name));
            }
        }
        let mut acc = Acc { stats: std::mem::take(&mut ext.lists[0]), ..Acc::default() };
        self.add_props_and_stats(v, base, ilvl, &mut acc)?;
        ext.lists[0] = finish_list(data, acc.stats)?;
        for stats in &mut ext.lists[1..] {
            *stats = finish_list(data, std::mem::take(stats))?;
        }

        let mut children = new.socketed;
        if v.get("socketed").is_some() {
            children = self.children(list(v, "socketed"))?;
            drop_runeword(&mut new.item.flags, &mut ext);
        }
        if let Some(name) = text(v, "runeword") {
            if !matches!(ext.quality, Quality::Normal(_) | Quality::Superior(_)) {
                return Err("a runeword needs a normal or superior base".into());
            }
            drop_runeword(&mut new.item.flags, &mut ext);
            if v.get("socketed").is_none() {
                children.clear();
            }
            let (id, stats) = self.runeword(base, name, ilvl, &mut children)?;
            ext.runeword = Some(id);
            ext.lists.push(stats);
            new.item.flags |= F_RUNEWORD;
            ext.sockets = Some(children.len() as u32);
        }
        let sockets = int(v, "sockets").or(acc.sockets).or(opened).or(ext.sockets.map(i64::from)).unwrap_or(0).max(
            // Filling an item opens the sockets it needs.
            if v.get("sockets").is_none() { children.len() as i64 } else { 0 },
        );
        if sockets > 0 {
            self.check_sockets(base, ilvl, sockets, children.len(), ext.runeword.is_some())?;
        } else if !children.is_empty() {
            return Err("empty the sockets before removing them".into());
        }
        ext.sockets = (sockets > 0).then_some(sockets as u32);
        set_flag(&mut new.item.flags, F_SOCKETED, sockets > 0);
        ext.n_socketed = children.len() as u32;
        check_fields(data, Some(&ext))?;
        new.item.ext = Some(ext);
        new.socketed = children;
        Ok(new)
    }
}

/// Defense, durability and quantity have fields of their own, as wide as the save's tables say.
fn check_fields(data: &Data, ext: Option<&Extended>) -> Result<(), String> {
    let Some(ext) = ext else { return Ok(()) };
    for (stat, label, value) in [("armorclass", "defense", ext.defense), ("maxdurability", "max_durability", ext.max_dur), ("durability", "durability", ext.cur_dur)] {
        if let (Some(value), Some((low, high))) = (value, data.item_range(stat))
            && !(low..=high).contains(&value)
        {
            return Err(format!("{label} can be {low} to {high} in this save, not {value}"));
        }
    }
    Ok(())
}

fn drop_runeword(flags: &mut u32, ext: &mut Extended) {
    if ext.runeword.take().is_some() {
        ext.lists.pop();
        *flags &= !F_RUNEWORD;
    }
}

fn base_durability(base: &Base, ethereal: bool) -> i64 {
    if ethereal && base.durability > 0 { base.durability / 2 + 1 } else { base.durability }
}

fn personal_name(v: &Value) -> Result<Option<Vec<u8>>, String> {
    let Some(name) = text(v, "personalized") else { return Ok(None) };
    if name.len() > 15 || !name.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("a personal name has up to 15 plain letters".into());
    }
    Ok(Some(name.as_bytes().to_vec()))
}

fn saved(item: Item, socketed: Vec<SavedItem>) -> SavedItem {
    SavedItem { item, pad_bits: 0, d2r: Default::default(), socketed }
}

fn seat(mut child: SavedItem, index: u32) -> SavedItem {
    child.item.mode = MODE_SOCKETED;
    child.item.body_loc = 0;
    child.item.x = index;
    child.item.y = 0;
    child.item.page = 0;
    child
}

pub fn place_like(item: &mut Item, old: &Item) {
    item.mode = old.mode;
    item.body_loc = old.body_loc;
    item.x = old.x;
    item.y = old.y;
    item.page = old.page;
    item.format = old.format;
}
