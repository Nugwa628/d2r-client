//! Single affixes of magic, rare and crafted items: what each one rolled, and how an item changes with one of them.
//!
//! An item stores its affixes and its stats apart, and adds up stats that several affixes give. What one affix
//! rolled therefore follows from the sums: each affix gets what it gives at least, then as much of the rest as its
//! table row allows, in slot order. With one source per stat that is exact. Other sources are a second affix, the
//! recipe of a crafted item and the automatic bonus of some types.

use d2_items::item_codec::*;
use serde_json::{Value, json};

use super::build::{Builder, Roll, text};
use super::data::{Affix, Base, Data};

/// An affix in a slot and the values of its variable properties, in the order of the affix. `None` follows the roll
/// of the whole item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chosen {
    pub id: u32,
    pub values: Vec<Option<i64>>,
}

/// The slots in the order of a save: prefix and suffix by turns. Magic items use the first two.
pub type Slots = [Option<Chosen>; 6];

pub fn is_prefix(slot: usize) -> bool {
    slot % 2 == 0
}

pub fn table(data: &Data, slot: usize) -> &[Affix] {
    if is_prefix(slot) { &data.prefixes } else { &data.suffixes }
}

pub fn affix(data: &Data, slot: usize, id: u32) -> Option<&Affix> {
    table(data, slot).get((id as usize).checked_sub(1)?)
}

pub fn ids(slots: &Slots) -> [Option<u32>; 6] {
    std::array::from_fn(|i| slots[i].as_ref().map(|c| c.id))
}

/// The affix ids an item stores, when its quality has affixes.
pub fn stored(quality: &Quality) -> Option<[Option<u32>; 6]> {
    match quality {
        Quality::Magic { prefix, suffix } => {
            let id = |i: u32| (i > 0).then_some(i);
            Some([id(*prefix), id(*suffix), None, None, None, None])
        }
        Quality::Rare { affixes, .. } | Quality::Crafted { affixes, .. } => Some(affixes.map(|a| a.filter(|i| *i > 0))),
        _ => None,
    }
}

pub fn store(quality: &mut Quality, ids: [Option<u32>; 6]) -> Result<(), String> {
    match quality {
        Quality::Magic { prefix, suffix } if ids[2..].iter().all(Option::is_none) => (*prefix, *suffix) = (ids[0].unwrap_or(0), ids[1].unwrap_or(0)),
        Quality::Magic { .. } => return Err("a magic item has one prefix and one suffix".into()),
        Quality::Rare { affixes, .. } | Quality::Crafted { affixes, .. } => *affixes = ids,
        _ => return Err("only magic, rare and crafted items have affixes".into()),
    }
    Ok(())
}

/// An item's sockets after an affix that opened `old` of them made way for one that opens `new`. Sockets that the item
/// has beyond those of the affix stay.
pub fn sockets_after(has: i64, old: Option<i64>, new: Option<i64>) -> i64 {
    let rest = if old.is_some_and(|o| o >= has) { 0 } else { has };
    rest.max(new.unwrap_or(0))
}

/// Refuses fields that nothing reads.
pub fn fields(what: &str, v: &Value, known: &[&str]) -> Result<(), String> {
    let all = v.as_object().ok_or_else(|| format!("{what}: {v} is no object"))?;
    match all.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(format!("{what}: no field '{k}', only {}", known.join(", "))),
        None => Ok(()),
    }
}

/// Affixes by slot as a specification names them: `{"prefixes": [..], "suffixes": [..]}`.
pub fn lists(ids: [Option<u32>; 6]) -> Value {
    let side = |k: usize| (0..3).map(|j| ids[j * 2 + k]).collect::<Vec<_>>();
    json!({ "prefixes": side(0), "suffixes": side(1) })
}

/// Names a slot in the specification of a new item, which has single entries for a magic item and lists otherwise.
pub fn write(spec: &mut Value, magic: bool, slot: usize, chosen: Option<&Chosen>) {
    let value = chosen.map_or(Value::Null, |c| if c.values.iter().all(Option::is_none) { json!(c.id) } else { json!({ "id": c.id, "values": c.values }) });
    if !spec.is_object() {
        *spec = json!({});
    }
    if magic {
        spec[if is_prefix(slot) { "prefix" } else { "suffix" }] = value;
        return;
    }
    let key = if is_prefix(slot) { "prefixes" } else { "suffixes" };
    let mut list = spec[key].as_array().cloned().unwrap_or_default();
    list.resize(3, Value::Null);
    list[slot / 2] = value;
    spec[key] = list.into();
}

/// The affix a specification of this window has in a slot.
pub fn read(spec: &Value, magic: bool, slot: usize) -> Option<Chosen> {
    let value = if magic {
        &spec[if is_prefix(slot) { "prefix" } else { "suffix" }]
    } else {
        &spec[if is_prefix(slot) { "prefixes" } else { "suffixes" }][slot / 2]
    };
    let id = value.as_u64().or_else(|| value["id"].as_u64()).filter(|i| *i > 0)?;
    let values = value["values"].as_array().map(|l| l.iter().map(Value::as_i64).collect()).unwrap_or_default();
    Some(Chosen { id: id as u32, values })
}

/// A stat with a skill, where level and charges vary and the skill names the entry, or one packed in another way.
fn packed(data: &Data, id: u32) -> Option<u8> {
    data.stats.get(&id).map(|s| s.encode as u8).filter(|e| matches!(e, 2..=4))
}

fn same(data: &Data, a: &Stat, b: &Stat) -> bool {
    let skill = |p: u32| if matches!(packed(data, a.id), Some(2 | 3)) { p >> 6 } else { p };
    a.id == b.id && skill(a.param) == skill(b.param)
}

/// What one source of a packed stat gives adds up only for chances of the very same skill and level.
fn adds(data: &Data, s: &Stat) -> bool {
    packed(data, s.id).is_none_or(|e| e == 2)
}

fn group(id: u32) -> u32 {
    (0..id).find(|l| grouped(*l).contains(&id)).unwrap_or(id)
}

/// Takes `old` out of an item's stats and adds `new`. Stats that reach zero disappear with their group.
pub fn exchange(data: &Data, stats: &mut Vec<Stat>, old: &[Stat], new: &[Stat]) {
    for o in old {
        // Two affixes can give one skill at two levels. Only the entry of this one goes.
        let exact = stats.iter().position(|s| s.id == o.id && s.param == o.param);
        let Some(at) = exact.or_else(|| stats.iter().position(|s| same(data, s, o))) else { continue };
        let left = stats[at].value - o.value;
        // An item that had less than the affix gives was edited before: nothing negative stays behind.
        let keeps = exact.is_some() && adds(data, o) && left.signum() == stats[at].value.signum();
        stats[at].value = if keeps { left } else { 0 };
    }
    for n in new {
        match stats.iter_mut().find(|s| s.id == n.id && s.param == n.param) {
            Some(s) if !adds(data, n) => s.value = n.value,
            Some(s) => s.value += n.value,
            None => stats.push(n.clone()),
        }
    }
    let touched = |s: &Stat| old.iter().chain(new).any(|t| group(t.id) == group(s.id));
    let empty: Vec<_> = stats.iter().filter(|s| touched(s)).map(|s| (group(s.id), s.param)).collect();
    let filled: Vec<_> = stats.iter().filter(|s| s.value != 0).map(|s| (group(s.id), s.param)).collect();
    stats.retain(|s| {
        let key = (group(s.id), s.param);
        !empty.contains(&key) || filled.contains(&key)
    });
}

/// What the affixes of an item give.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Solved {
    pub slots: Slots,
    /// Slots whose values could also be split in another way between the sources that share a stat.
    pub estimated: [bool; 6],
}

impl Builder<'_> {
    /// The range of every property of an affix that rolls, `None` for a fixed one.
    pub fn ranges(&mut self, base: &Base, ilvl: i64, affix: &Affix) -> Vec<Option<[i64; 2]>> {
        affix.mods.iter().map(|p| {
            // What a group of properties draws is no single value.
            if self.data.property_groups.contains_key(&p.code.to_ascii_lowercase()) {
                return None;
            }
            let (min, max) = (p.min.trim().parse::<i64>().ok()?, p.max.trim().parse::<i64>().ok()?);
            let (min, max) = (min.min(max), min.max(max));
            let low = self.raw(base, ilvl, p, Roll::At(min)).ok()?;
            (min != max && low != self.raw(base, ilvl, p, Roll::At(max)).ok()?).then_some([min, max])
        }).collect()
    }

    /// The stats of one affix, with the sockets it opens.
    pub fn affix_gain(&mut self, base: &Base, ilvl: i64, slot: usize, chosen: &Chosen) -> Result<(Vec<Stat>, Option<i64>), String> {
        let data = self.data;
        let affix = affix(data, slot, chosen.id).ok_or_else(|| format!("affix {} is not in the tables", chosen.id))?;
        let rolls = self.rolls(base, ilvl, affix, &chosen.values)?;
        let (mut stats, mut sockets) = (Vec::<Stat>::new(), None);
        for (p, roll) in affix.mods.iter().zip(rolls) {
            let (gain, opened) = self.raw(base, ilvl, p, roll)?;
            for g in gain {
                match stats.iter_mut().find(|s| s.id == g.id && s.param == g.param) {
                    Some(s) => s.value += g.value,
                    None => stats.push(g),
                }
            }
            sockets = sockets.or(opened);
        }
        Ok((stats, sockets))
    }

    /// The roll of every property of an affix when its variable ones have these values.
    pub fn rolls(&mut self, base: &Base, ilvl: i64, affix: &Affix, values: &[Option<i64>]) -> Result<Vec<Roll>, String> {
        let outer = self.roll;
        if values.is_empty() {
            return Ok(vec![outer; affix.mods.len()]);
        }
        let ranges = self.ranges(base, ilvl, affix);
        let count = ranges.iter().flatten().count();
        if values.len() > count {
            return Err(format!("{} has {count} variable values, not {}", affix.name, values.len()));
        }
        let mut values = values.iter();
        ranges.into_iter().map(|range| {
            let Some([min, max]) = range else { return Ok(outer) };
            match values.next().copied().flatten() {
                Some(v) if (min..=max).contains(&v) => Ok(Roll::At(v)),
                Some(v) => Err(format!("{} rolls {min} to {max}, not {v}", affix.name)),
                None => Ok(outer),
            }
        }).collect()
    }

    /// The values the affixes of an item rolled, from the sums it has. An affix that the tables do not have keeps its
    /// slot and cannot be changed, because nothing says which stats are its own.
    pub fn solve(&mut self, base: &Base, ilvl: i64, crafted: bool, ids: [Option<u32>; 6], stats: &[Stat]) -> Solved {
        let data = self.data;
        let mut out = Solved::default();
        let mut left = stats.to_vec();
        // (slot, index of the value, range, stats at least, stats at most)
        let mut open = Vec::new();
        // Something that is no known affix may give a part of any stat.
        let mut others = crafted || base.auto_prefix;
        for (slot, id) in ids.into_iter().enumerate() {
            let Some(id) = id else { continue };
            let Some(affix) = affix(data, slot, id) else {
                others = true;
                out.slots[slot] = Some(Chosen { id, values: Vec::new() });
                continue;
            };
            let mut values = Vec::new();
            for (p, range) in affix.mods.iter().zip(self.ranges(base, ilvl, affix)) {
                let low = range.map_or(self.roll, |r| Roll::At(r[0]));
                let Ok((least, _)) = self.raw(base, ilvl, p, low) else { continue };
                for l in &least {
                    if let Some(s) = left.iter_mut().find(|s| same(data, s, l)) {
                        s.value -= l.value;
                    }
                }
                if let Some(range) = range {
                    open.push((slot, values.len(), range, least, p));
                    values.push(Some(range[0]));
                }
            }
            out.slots[slot] = Some(Chosen { id: affix.id, values });
        }
        let shared: Vec<bool> = open.iter().enumerate().map(|(i, a)| {
            open.iter().enumerate().any(|(j, b)| i != j && a.3.iter().any(|x| b.3.iter().any(|y| same(data, x, y))))
        }).collect();
        // Sums at the very bottom or top leave only one way to split them.
        let bottom: Vec<bool> = open.iter().map(|o| o.3.iter().all(|l| left.iter().find(|s| same(data, s, l)).is_none_or(|s| s.value == 0))).collect();
        let mut picked = Vec::new();
        for (slot, index, [min, max], least, p) in &open {
            let mut best = (*min, Vec::new());
            for v in min + 1..=*max {
                let Ok((gain, _)) = self.raw(base, ilvl, p, Roll::At(v)) else { break };
                let more: Vec<Stat> = gain.into_iter().map(|g| Stat { value: g.value - least.iter().find(|l| same(data, l, &g)).map_or(0, |l| l.value), ..g }).collect();
                let fits = more.iter().all(|m| left.iter().find(|s| same(data, s, m)).is_some_and(|s| {
                    m.value == 0 || s.value.signum() == m.value.signum() && s.value.abs() >= m.value.abs()
                }));
                // A roll that chooses a skill fits only where the item has that skill.
                if fits {
                    best = (v, more);
                }
            }
            for m in &best.1 {
                if let Some(s) = left.iter_mut().find(|s| same(data, s, m)) {
                    s.value -= m.value;
                }
            }
            picked.push(best.0 == *max);
            if let Some(c) = &mut out.slots[*slot] {
                c.values[*index] = Some(best.0);
            }
        }
        for (n, o) in open.iter().enumerate() {
            let partners_full = (0..open.len()).filter(|m| *m == n || open[*m].3.iter().any(|x| o.3.iter().any(|y| same(data, x, y)))).all(|m| picked[m]);
            // More than the affixes can give comes from elsewhere, and then so can any part of it.
            let rest = o.3.iter().any(|l| left.iter().any(|s| same(data, s, l) && s.value != 0));
            out.estimated[o.0] |= !bottom[n] && (others || rest || shared[n] && !partners_full);
        }
        out
    }

    /// Changes single affixes of an item that stays. `"keep"` leaves a slot, null clears it. Returns the number of
    /// sockets when an affix with sockets came or went.
    pub(super) fn change_affixes(&mut self, base: &Base, ext: &mut Extended, change: &Value) -> Result<Option<i64>, String> {
        let data = self.data;
        let before = stored(&ext.quality).ok_or("only magic, rare and crafted items have affixes")?;
        let ilvl = i64::from(ext.ilvl);
        let crafted = matches!(ext.quality, Quality::Crafted { .. });
        let had = self.solve(base, ilvl, crafted, before, &ext.lists[0]).slots;
        let (mut after, mut sockets) = (before, i64::from(ext.sockets.unwrap_or(0)));
        let magic = matches!(ext.quality, Quality::Magic { .. });
        fields("affixes", change, &["prefixes", "prefix", "suffixes", "suffix"])?;
        for (k, keys) in [["prefixes", "prefix"], ["suffixes", "suffix"]].into_iter().enumerate() {
            let one;
            let wanted = match (change.get(keys[0]), change.get(keys[1])) {
                (Some(_), Some(_)) => return Err(format!("give '{}' or '{}', not both", keys[0], keys[1])),
                (Some(Value::Array(list)), _) => list.as_slice(),
                (Some(_), _) => return Err(format!("'{}' is a list", keys[0])),
                (None, Some(v)) => {
                    one = [v.clone()];
                    &one
                }
                (None, None) => continue,
            };
            if wanted.len() > 3 {
                return Err(format!("an item has at most three {}", keys[0]));
            }
            for (j, v) in wanted.iter().enumerate() {
                if v.as_str() == Some("keep") {
                    continue;
                }
                let slot = j * 2 + k;
                if magic && j > 0 && !v.is_null() {
                    return Err("a magic item has one prefix and one suffix".into());
                }
                let new = self.chosen(slot, &base.code, ilvl, Some(v))?;
                let old = match &had[slot] {
                    Some(c) => self.affix_gain(base, ilvl, slot, c)?,
                    None => Default::default(),
                };
                let gain = match &new {
                    Some(c) => self.affix_gain(base, ilvl, slot, c)?,
                    None => Default::default(),
                };
                exchange(data, &mut ext.lists[0], &old.0, &gain.0);
                sockets = sockets_after(sockets, old.1, gain.1);
                after[slot] = new.map(|c| c.id);
            }
        }
        store(&mut ext.quality, after)?;
        Ok((sockets != i64::from(ext.sockets.unwrap_or(0))).then_some(sockets))
    }

    /// An affix of a specification: a name or id, or `{"id" or "name", "values": [..]}` with `"roll"` for all its values.
    pub(super) fn chosen(&mut self, slot: usize, code: &str, ilvl: i64, v: Option<&Value>) -> Result<Option<Chosen>, String> {
        let data = self.data;
        let list = table(data, slot);
        let Some(Value::Object(entry)) = v else { return Ok(self.affix(list, code, ilvl, v)?.map(|id| Chosen { id, values: Vec::new() })) };
        let v = Value::Object(entry.clone());
        // A field that is not read would leave another item than the one asked for, or clear the slot.
        fields("an affix", &v, &["id", "name", "values", "value", "roll"])?;
        let which = match (entry.get("id"), entry.get("name")) {
            (Some(id), None) => id,
            (None, Some(name)) => name,
            (Some(_), Some(_)) => return Err("an affix has an 'id' or a 'name', not both".into()),
            (None, None) => return Err("an affix needs its 'id' or its 'name'; null alone clears the slot".into()),
        };
        let id = self.affix(list, code, ilvl, Some(which))?.ok_or_else(|| format!("{which} is no affix; null alone clears the slot"))?;
        if entry.get("roll").is_some_and(|r| !r.is_string()) {
            return Err("the 'roll' of an affix is max, min, average or random".into());
        }
        let mut values: Vec<Option<i64>> = match (entry.get("values"), entry.get("value")) {
            (Some(_), Some(_)) => return Err("an affix has a 'value' or 'values', not both".into()),
            (None, Some(n)) => vec![Some(n.as_i64().ok_or_else(|| format!("bad affix value {n}"))?)],
            (values, None) => match values {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(l)) => l.iter().map(|n| match n {
                    Value::Null => Ok(None),
                    n => n.as_i64().map(Some).ok_or_else(|| format!("bad affix value {n}")),
                }).collect::<Result<_, _>>()?,
                Some(other) => return Err(format!("the values of an affix are a list, not {other}")),
            },
        };
        if let (Some(roll), Some(base), Some(affix)) = (text(&v, "roll"), data.bases.get(code), affix(data, slot, id)) {
            let roll = Roll::parse(roll)?;
            let ranges: Vec<_> = self.ranges(base, ilvl, affix).into_iter().flatten().collect();
            values.resize(ranges.len().max(values.len()), None);
            for (value, [min, max]) in values.iter_mut().zip(ranges) {
                *value = value.or_else(|| Some(roll.pick(min, max, &mut self.rng)));
            }
        }
        Ok(Some(Chosen { id, values }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockets_of_an_affix_go_with_it() {
        assert_eq!(sockets_after(2, Some(2), None), 0);
        assert_eq!(sockets_after(2, Some(2), Some(1)), 1);
        assert_eq!(sockets_after(2, Some(1), None), 2, "more than the affix gave came from elsewhere");
        assert_eq!(sockets_after(0, None, Some(3)), 3);
        assert_eq!(sockets_after(2, None, None), 2);
    }

    #[test]
    fn misspelled_fields_are_refused() {
        assert_eq!(fields("an affix", &json!({ "id": 3 }), &["id"]), Ok(()));
        assert!(fields("an affix", &json!({ "valeus": [3] }), &["id", "values"]).unwrap_err().contains("'valeus'"));
        assert!(fields("affixes", &json!([1]), &["prefixes"]).is_err());
    }
}
