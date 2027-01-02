//! The item the editor works on: a new one, or changes to one the hero has.

use d2_items::item_codec::{Stat, grouped};
use d2r_ui::item_stat_lines::StatValue;
use serde_json::{Map, Value, json};

use super::affixes::{self, Chosen, Solved};
use super::build::{Builder, Rng, Roll, finish_list, int, text};
use super::data::{Base, Data};
use super::describe::{item_text, stat_texts};
use super::edits::{Edit, Place};
use super::view;

#[derive(Clone, Debug)]
pub struct Draft {
    /// The item being changed; `None` for a new one.
    pub target: Option<view::Item>,
    /// The values the player chose. Everything else keeps its default or the item's own value.
    pub spec: Map<String, Value>,
    /// Own stats. For a changed item all of them, for a new one those added to what its identity gives.
    pub stats: Vec<StatValue>,
    /// The affixes of the item being changed, once they were worked out.
    kept: Option<Solved>,
}

/// A stat that is stored together with others, such as minimum and maximum fire damage, under its first id.
fn leader(id: u16) -> u16 {
    (0..id).find(|l| grouped(u32::from(*l)).contains(&u32::from(id))).unwrap_or(id)
}

fn plain(stats: &[StatValue]) -> Vec<Stat> {
    stats.iter().map(|s| Stat { id: s.id.into(), param: s.param, value: s.value }).collect()
}

impl Draft {
    pub fn new(spec: Value) -> Self {
        Self { target: None, spec: spec.as_object().cloned().unwrap_or_default(), stats: Vec::new(), kept: None }
    }

    pub fn of(item: &view::Item) -> Self {
        Self { target: Some(item.clone()), spec: Map::new(), stats: item.stats.clone(), kept: None }
    }

    pub fn base<'a>(&self, data: &'a Data) -> Option<&'a Base> {
        let spec = Value::Object(self.spec.clone());
        let named = text(&spec, "unique").and_then(|n| data.unique(n)).or_else(|| data.set_item(text(&spec, "set")?));
        let code = text(&spec, "code").map(str::to_string).or_else(|| named.map(|n| n.code.clone())).or_else(|| self.target.as_ref().map(|t| t.code.clone()))?;
        data.base(&code)
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.spec.get(key).and_then(Value::as_str)
    }

    pub fn number(&self, key: &str) -> Option<i64> {
        self.spec.get(key).and_then(Value::as_i64)
    }

    pub fn flag(&self, key: &str) -> Option<bool> {
        self.spec.get(key).and_then(Value::as_bool)
    }

    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.spec.insert(key.into(), value.into());
    }

    /// The quality word of the finished item.
    pub fn quality(&self) -> &str {
        let chosen = self.text("quality").or_else(|| ["unique", "set", "magic", "rare", "crafted"].into_iter().find(|k| self.spec.contains_key(*k)));
        chosen.or_else(|| self.target.as_ref().map(|t| t.quality)).unwrap_or("normal")
    }

    /// Identity fields replace the whole item, so old stats do not carry over.
    pub fn replaces(&self) -> bool {
        self.target.is_none() || Builder::is_replacement(&Value::Object(self.spec.clone()))
    }

    /// Chooses what the item is and drops what only fits the old identity.
    pub fn identify(&mut self, key: &str, value: Value) {
        let code = self.text("code").map(str::to_string).or_else(|| self.target.as_ref().map(|t| t.code.clone()));
        for old in ["quality", "unique", "set", "magic", "rare", "crafted", "runeword"] {
            self.spec.remove(old);
        }
        if matches!(key, "unique" | "set") {
            self.spec.remove("code");
        } else if let Some(code) = code {
            self.set("code", code);
        }
        self.set(key, value);
        self.kept = None;
        if self.target.is_some() {
            self.stats.clear();
        }
    }

    fn builder<'a>(&self, data: &'a Data) -> Builder<'a> {
        let roll = self.text("roll").and_then(|r| Roll::parse(r).ok()).unwrap_or_default();
        Builder { data, rng: Rng::seeded(1), class: None, roll, warnings: Vec::new() }
    }

    pub fn level(&self) -> i64 {
        self.number("ilvl").or_else(|| self.target.as_ref().and_then(|t| t.level).map(i64::from)).unwrap_or(99)
    }

    /// The affix slots: those of a magic item or of a rare or crafted one. `None` when the item has none, or when the
    /// server has not told them.
    pub fn slots(&mut self, data: &Data) -> Option<Solved> {
        let quality = self.quality().to_string();
        if !matches!(quality.as_str(), "magic" | "rare" | "crafted") {
            return None;
        }
        if self.replaces() {
            let spec = self.spec.get(&quality).cloned().unwrap_or(Value::Null);
            let count = if quality == "magic" { 2 } else { 6 };
            let slots = std::array::from_fn(|i| if i < count { affixes::read(&spec, quality == "magic", i) } else { None });
            return Some(Solved { slots, ..Solved::default() });
        }
        if self.kept.is_none() {
            // Affixes without all stats would be stored with values that do not belong to them.
            let ids = self.target.as_ref().filter(|t| t.complete)?.affixes?;
            let base = self.base(data)?;
            self.kept = Some(self.builder(data).solve(base, self.level(), quality == "crafted", ids, &plain(&self.stats)));
        }
        self.kept.clone()
    }

    /// Puts an affix into a slot or clears it. An item that stays keeps everything the affix does not give.
    pub fn set_affix(&mut self, data: &Data, slot: usize, chosen: Option<Chosen>) -> Result<(), String> {
        if self.replaces() {
            let quality = self.quality().to_string();
            affixes::write(self.spec.entry(quality.clone()).or_insert(Value::Null), quality == "magic", slot, chosen.as_ref());
            return Ok(());
        }
        let Solved { slots, .. } = self.slots(data).ok_or("the affixes of this item are not known")?;
        let base = self.base(data).ok_or("this item is not in the tables")?;
        let (mut b, ilvl) = (self.builder(data), self.level());
        // An affix without values of its own gets the best ones, so that the next change knows them.
        let chosen = chosen.map(|mut c| {
            if let Some(a) = affixes::affix(data, slot, c.id) {
                let ranges: Vec<_> = b.ranges(base, ilvl, a).into_iter().flatten().collect();
                c.values.resize(ranges.len(), None);
                c.values.iter_mut().zip(ranges).for_each(|(v, r)| *v = v.or(Some(r[1])));
            }
            c
        });
        let old = slots[slot].as_ref().map(|c| b.affix_gain(base, ilvl, slot, c)).transpose()?.unwrap_or_default();
        let new = chosen.as_ref().map(|c| b.affix_gain(base, ilvl, slot, c)).transpose()?.unwrap_or_default();
        let has = self.sockets();
        let sockets = affixes::sockets_after(has, old.1, new.1);
        if sockets < self.filled() {
            return Err("the affix gave the sockets: empty them first".into());
        }
        let mut stats = plain(&self.stats);
        affixes::exchange(data, &mut stats, &old.0, &new.0);
        self.stats = stats.iter().map(|s| StatValue { id: s.id as u16, param: s.param, value: s.value }).collect();
        if sockets != has {
            self.set("sockets", sockets);
        }
        if let Some(kept) = &mut self.kept {
            kept.slots[slot] = chosen;
            kept.estimated[slot] = false;
        }
        Ok(())
    }

    /// The affix ids to store when they differ from those of the item.
    fn new_ids(&self) -> Option<[Option<u32>; 6]> {
        let before = self.target.as_ref().filter(|_| !self.replaces())?.affixes?;
        self.kept.as_ref().map(|k| affixes::ids(&k.slots)).filter(|now| *now != before)
    }

    pub fn sockets(&self) -> i64 {
        self.number("sockets").or_else(|| self.target.as_ref().filter(|_| !self.replaces()).and_then(|t| t.sockets).map(|s| s.1.into())).unwrap_or(0)
    }

    /// How many sockets have something in them.
    fn filled(&self) -> i64 {
        if self.spec.contains_key("socketed") {
            return self.socketed().len() as i64;
        }
        self.target.as_ref().filter(|_| !self.replaces()).and_then(|t| t.sockets).map_or(0, |s| s.0.into())
    }

    /// Whether single stats and affixes can be changed: what the server has not told cannot be kept.
    pub fn knows_stats(&self) -> bool {
        self.replaces() || self.target.as_ref().is_none_or(|t| t.complete)
    }

    pub fn socketed(&self) -> Vec<Value> {
        self.spec.get("socketed").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    /// The specification the builder takes.
    pub fn finished(&self) -> Value {
        let mut out = self.spec.clone();
        let entry = |s: &StatValue| json!({ "stat": s.id, "param": s.param, "value": s.value });
        let before = self.target.as_ref().filter(|_| !self.replaces()).map(|t| t.stats.clone()).unwrap_or_default();
        let same = |list: &[StatValue], group: (u16, u32)| -> Vec<StatValue> { list.iter().filter(|s| (leader(s.id), s.param) == group).copied().collect() };
        let mut groups: Vec<(u16, u32)> = before.iter().chain(&self.stats).map(|s| (leader(s.id), s.param)).collect();
        groups.sort_unstable();
        groups.dedup();
        let (mut removed, mut changed) = (Vec::new(), Vec::new());
        for group in groups {
            let (mut old, mut new) = (same(&before, group), same(&self.stats, group));
            old.sort_by_key(|s| s.id);
            new.sort_by_key(|s| s.id);
            if old == new {
                continue;
            }
            // Removing also reaches the bonus lists of a set item, so a mere change there only overwrites.
            let in_set = self.target.as_ref().is_some_and(|t| t.quality == "set");
            if !old.is_empty() && (new.is_empty() || !in_set) {
                removed.push(json!({ "stat": group.0, "param": group.1 }));
            }
            changed.extend(new.iter().map(entry));
        }
        if !removed.is_empty() {
            out.insert("remove_stats".into(), removed.into());
        }
        if !changed.is_empty() {
            out.insert("stats".into(), changed.into());
        }
        if let Some(ids) = self.new_ids() {
            out.insert("affix_ids".into(), affixes::lists(ids));
        }
        out.into()
    }

    pub fn changed(&self) -> bool {
        self.finished().as_object().is_some_and(|o| !o.is_empty())
    }

    pub fn edit(&self, place: Place) -> Result<Edit, String> {
        let spec = self.finished();
        if !self.knows_stats() && ["stats", "remove_stats", "affix_ids"].iter().any(|k| spec.get(k).is_some()) {
            return Err("the server has not told all stats of this item, so none of them can be changed".into());
        }
        Ok(match &self.target {
            Some(t) => Edit::Modify { target: t.target(), spec },
            None => Edit::Create { spec, place },
        })
    }

    /// Name, base, quality, text lines and notes of the finished item, or why it cannot be made.
    pub fn preview(&self, data: &Data) -> Result<Preview, String> {
        if let Some(target) = self.target.as_ref().filter(|_| !self.replaces()) {
            return self.preview_change(data, target);
        }
        let mut spec = self.finished();
        if text(&spec, "code").is_none() && text(&spec, "unique").is_none() && text(&spec, "set").is_none() {
            spec["code"] = json!(self.target.as_ref().ok_or("choose an item")?.code);
        }
        let mut b = Builder { data, rng: Rng::seeded(1), class: None, roll: Roll::Max, warnings: Vec::new() };
        let item = item_text(data, &b.create(&spec)?);
        Ok(Preview { name: item.name, base: item.base, quality: item.quality.into(), lines: item.lines, notes: b.warnings })
    }

    fn preview_change(&self, data: &Data, target: &view::Item) -> Result<Preview, String> {
        let mut shown = target.clone();
        let spec = self.finished();
        self.edit(Place::Auto)?;
        // Values that the save's fields cannot hold are refused here as they are when the change is applied.
        finish_list(data, plain(&self.stats))?;
        shown.stats.clone_from(&self.stats);
        let (mut name, mut extra, mut notes) = (target.name.clone(), Vec::new(), Vec::new());
        if let Some(ids) = self.new_ids().filter(|_| target.quality == "magic") {
            let word = |slot: usize| ids[slot].and_then(|i| affixes::affix(data, slot, i)).map_or("", |a| a.name.as_str());
            let base = data.bases.get(&target.code).map_or(target.base.as_str(), |b| b.name.as_str());
            name = format!("{} {base} {}", word(0), word(1)).trim().to_string();
        }
        if let Some(base) = self.text("code").and_then(|c| data.base(c)) {
            shown.base.clone_from(&base.name);
        }
        if let Some(word) = self.text("runeword") {
            let rw = data.runeword(word).ok_or("no such runeword")?;
            name.clone_from(&rw.name);
            extra.extend(rw.props.iter().map(|p| super::describe::property_text(data, &target.code, p)));
            let n = rw.runes.len() as u8;
            shown.sockets = Some((n, n));
        }
        let socketed = self.socketed();
        if let Some(n) = int(&spec, "sockets") {
            shown.sockets = (n > 0).then_some((if spec.get("socketed").is_some() { socketed.len() as u8 } else { target.sockets.map_or(0, |s| s.0) }, n as u8));
        } else if !socketed.is_empty() {
            shown.sockets = Some((socketed.len() as u8, (socketed.len() as u8).max(target.sockets.map_or(0, |s| s.1))));
        }
        if let Some(on) = self.flag("ethereal") {
            shown.ethereal = on;
            if on != target.ethereal {
                notes.push("defense and durability follow the ethereal state".into());
            }
        }
        shown.identified = self.flag("identified").unwrap_or(shown.identified);
        shown.defense = int(&spec, "defense").or(shown.defense);
        shown.quantity = int(&spec, "quantity").or(shown.quantity);
        if let Some((now, max)) = shown.durability {
            shown.durability = Some((int(&spec, "durability").unwrap_or(now), int(&spec, "max_durability").unwrap_or(max)));
        }
        let mut lines = view::lines(data, &shown);
        lines.extend(extra);
        Ok(Preview { name, base: shown.base, quality: target.quality.into(), lines, notes })
    }

    /// The text of one stat row; the partners of a grouped stat are worded with their first.
    pub fn stat_text(&self, data: &Data, row: StatValue) -> String {
        let group: Vec<_> = self.stats.iter().filter(|s| leader(s.id) == leader(row.id) && s.param == row.param).copied().collect();
        let worded = stat_texts(data, if leader(row.id) == row.id { &group } else { std::slice::from_ref(&row) });
        let name = || data.stats.get(&u32::from(row.id)).map_or_else(|| row.id.to_string(), |s| s.name.clone());
        if leader(row.id) == row.id { worded.first().cloned().unwrap_or_else(name) } else { format!("   {}", name()) }
    }

    /// Removes a row with its partners.
    pub fn remove_stat(&mut self, row: StatValue) {
        self.stats.retain(|s| (leader(s.id), s.param) != (leader(row.id), row.param));
    }

    pub fn add_stat(&mut self, id: u16, param: u32, value: i64) {
        for id in std::iter::once(id).chain(grouped(u32::from(id)).iter().map(|f| *f as u16)) {
            if !self.stats.iter().any(|s| s.id == id && s.param == param) {
                self.stats.push(StatValue { id, param, value });
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub name: String,
    pub base: String,
    pub quality: String,
    pub lines: Vec<String>,
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(id: u16, value: i64) -> StatValue {
        StatValue { id, param: 0, value }
    }

    fn ring(quality: &'static str) -> view::Item {
        view::Item {
            place: Place::Worn(6), name: "Test Ring".into(), base: "Ring".into(), code: "rin".into(), quality, level: Some(50), ethereal: false, art: None,
            identified: true, sockets: None, defense: None, durability: None, quantity: None, stats: vec![stat(0, 10), stat(48, 5), stat(49, 9)],
            set_bonuses: Vec::new(), usable: false, id: 1, affixes: None,
            complete: true, seen: Default::default(),
        }
    }

    #[test]
    fn only_changed_stats_are_sent() {
        let mut draft = Draft::of(&ring("rare"));
        assert!(!draft.changed());
        draft.stats[2].value = 20;
        // Fire damage is one group: both halves are written again.
        let spec = draft.finished();
        assert_eq!(spec["remove_stats"], json!([{ "stat": 48, "param": 0 }]));
        assert_eq!(spec["stats"], json!([{ "stat": 48, "param": 0, "value": 5 }, { "stat": 49, "param": 0, "value": 20 }]));
        draft.stats[2].value = 9;
        draft.remove_stat(stat(0, 10));
        assert_eq!(draft.finished(), json!({ "remove_stats": [{ "stat": 0, "param": 0 }] }));
    }

    #[test]
    fn stats_that_are_not_known_stay_as_they_are() {
        let mut draft = Draft::of(&view::Item { complete: false, ..ring("rare") });
        draft.set("quantity", 3);
        assert!(draft.edit(Place::Auto).is_ok(), "other values can change");
        draft.stats[0].value = 11;
        assert!(draft.edit(Place::Auto).unwrap_err().contains("not told"));
        draft.identify("magic", json!({}));
        assert!(draft.edit(Place::Auto).is_ok(), "a new identity keeps nothing of the old stats");
    }

    #[test]
    fn a_changed_set_item_keeps_its_bonuses() {
        let mut draft = Draft::of(&ring("set"));
        draft.stats[0].value = 11;
        assert_eq!(draft.finished(), json!({ "stats": [{ "stat": 0, "param": 0, "value": 11 }] }));
    }

    #[test]
    fn a_new_identity_drops_the_old_one() {
        let mut draft = Draft::of(&ring("rare"));
        draft.identify("magic", json!({}));
        assert!(draft.replaces() && draft.stats.is_empty());
        assert_eq!(draft.finished(), json!({ "code": "rin", "magic": {} }));
        draft.identify("unique", json!("#1"));
        assert_eq!(draft.finished(), json!({ "unique": "#1" }));
    }

    #[test]
    fn grouped_stats_arrive_together() {
        let mut draft = Draft::new(json!({ "code": "rin" }));
        draft.add_stat(54, 0, 3);
        assert_eq!(draft.stats.iter().map(|s| s.id).collect::<Vec<_>>(), [54, 55, 56]);
        draft.remove_stat(stat(55, 3));
        assert!(draft.stats.is_empty());
    }
}
