//! Items and properties as the game words them.

use d2_items::item_codec::*;
use d2_save::character::SavedItem;
use d2r_ui::item_stat_lines::{StatLine, StatSource, StatValue, StatViewer, property_lines_with_viewer};

use super::build::{Builder, Rng, Roll};
use super::data::{Data, PropRoll};
use super::hub::hub;

const POISON_LENGTH: u16 = 59;

/// The level that values growing with the character are worded for: the hero's, else the highest.
fn viewer_level() -> u32 {
    hub().game().snapshot().ok().and_then(|s| s.hud.attributes.get(&12).copied()).filter(|l| *l > 0).map_or(99, |l| l as u32)
}

pub fn stat_texts(data: &Data, stats: &[StatValue]) -> Vec<String> {
    let level = viewer_level();
    let poison_sources = Some(stats.iter().filter(|s| s.id == POISON_LENGTH).count().max(1));
    let source = StatSource::Socketed { stats: stats.to_vec(), poison_sources };
    property_lines_with_viewer(Some(&data.stat_text), &data.skill_names, &source, StatViewer::from_level(Some(level)))
        .into_iter()
        .filter_map(|line| match line {
            StatLine::Text { text, .. } => Some(super::data::plain(&text).replace("Based on Character Level)", &format!("Based on Character Level, here {level})"))),
            // A stat the game shows no line for is still worth naming in an editor.
            StatLine::Unknown { id, param, value, .. } => data.stats.get(&u32::from(id)).map(|s| {
                if param == 0 { format!("[{}] {value}", s.name) } else { format!("[{} {param}] {value}", s.name) }
            }),
            _ => None,
        })
        .collect()
}

pub fn values(stats: &[Stat]) -> Vec<StatValue> {
    stats.iter().map(|s| StatValue { id: s.id as u16, param: s.param, value: s.value }).collect()
}

/// One property row with its range, for example `+(20 to 30) to Strength`.
pub fn property_text(data: &Data, code: &str, p: &PropRoll) -> String {
    let Some(base) = data.bases.get(code).or_else(|| data.bases.get("rin")) else { return p.code.clone() };
    let line = |roll: Roll| -> Option<String> {
        let mut b = Builder { data, rng: Rng::seeded(0), class: None, roll, warnings: Vec::new() };
        let lines = stat_texts(data, &values(&b.property_stats(base, p).ok()?));
        (!lines.is_empty()).then(|| lines.join(", "))
    };
    match p.code.as_str() {
        "sock" => return if p.min == p.max || p.max.is_empty() { format!("Socketed ({})", if p.min.is_empty() { &p.par } else { &p.min }) } else { format!("Socketed ({} to {})", p.min, p.max) },
        "ethereal" => return "Ethereal".into(),
        _ => {}
    }
    if let Some(group) = data.property_groups.get(&p.code.to_ascii_lowercase()) {
        let choices: Vec<_> = group
            .choices
            .iter()
            .filter(|c| group.mode == 0 || c.weight > 0)
            .map(|c| {
                let [min, max] = c.value.map(|v| v.to_string());
                property_text(data, code, &PropRoll { code: c.code.clone(), par: c.param[0].clone(), min, max })
            })
            .collect();
        let count = if p.min == p.max || p.max.is_empty() { p.min.clone() } else { format!("{} to {}", p.min, p.max) };
        return if group.mode == 0 { choices.join(", ") } else { format!("{count} of: {}", choices.join(" / ")) };
    }
    match (line(Roll::Min), line(Roll::Max)) {
        (Some(min), Some(max)) if min == max => max,
        (Some(min), Some(max)) => merge_range(&min, &max),
        (None, Some(only)) | (Some(only), None) => only,
        (None, None) => [&p.code, &p.par, &p.min, &p.max].into_iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" "),
    }
}

/// `+20 to Strength` and `+30 to Strength` as `+20-30 to Strength`; texts that differ in more than numbers stay apart.
fn merge_range(min: &str, max: &str) -> String {
    let split = |s: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in s.chars() {
            match out.last_mut() {
                Some(last) if last.ends_with(|l: char| l.is_ascii_digit()) == c.is_ascii_digit() => last.push(c),
                _ => out.push(c.into()),
            }
        }
        out
    };
    let (a, b) = (split(min), split(max));
    let number = |s: &String| s.starts_with(|c: char| c.is_ascii_digit());
    if a.len() != b.len() || a.iter().zip(&b).any(|(x, y)| x != y && !(number(x) && number(y))) {
        return format!("{min} to {max}");
    }
    a.iter().zip(&b).map(|(x, y)| if x == y { x.clone() } else { format!("{x}-{y}") }).collect()
}

pub fn quality_name(q: &Quality) -> &'static str {
    match q {
        Quality::Low(_) => "low quality",
        Quality::Normal(_) => "normal",
        Quality::Superior(_) => "superior",
        Quality::Magic { .. } => "magic",
        Quality::Set(_) => "set",
        Quality::Rare { .. } => "rare",
        Quality::Unique(_) => "unique",
        Quality::Crafted { .. } => "crafted",
        _ => "other",
    }
}

pub struct ItemText {
    pub name: String,
    pub base: String,
    pub quality: &'static str,
    pub lines: Vec<String>,
}

pub fn item_text(data: &Data, item: &SavedItem) -> ItemText {
    let code = item.item.code_str();
    let base = data.bases.get(&code);
    let base_name = base.map_or(code.clone(), |b| b.name.clone());
    let Some(ext) = &item.item.ext else {
        return ItemText { name: base_name.clone(), base: base_name, quality: "normal", lines: Vec::new() };
    };
    let named = |list: &[super::data::Named], id: u32| list.iter().find(|n| n.id == id).map(|n| n.name.clone());
    let affix = |list: &[super::data::Affix], id: u32| (id as usize).checked_sub(1).and_then(|i| list.get(i)).map_or(String::new(), |a| a.name.clone());
    let name = match &ext.quality {
        Quality::Unique(id) => named(&data.uniques, *id),
        Quality::Set(id) => named(&data.set_items, *id),
        Quality::Magic { prefix, suffix } => Some(format!("{} {base_name} {}", affix(&data.prefixes, *prefix), affix(&data.suffixes, *suffix)).trim().to_string()),
        Quality::Rare { name1, name2, .. } | Quality::Crafted { name1, name2, .. } => {
            let part = |i: u32| data.rare_names.get(i as usize).cloned().unwrap_or_default();
            Some(format!("{} {}", part(*name1), part(*name2)))
        }
        _ => ext.runeword.and_then(|id| data.runewords.iter().find(|r| r.string_id == Some(id))).map(|r| r.name.clone()),
    };
    let mut lines = Vec::new();
    if let (Some(defense), Some(_)) = (ext.defense, base) {
        lines.push(format!("Base defense: {defense}"));
    }
    if let Some(base) = base {
        for (label, [min, max]) in [("One-hand damage", base.damage), ("Two-hand damage", base.damage_two_hand), ("Throw damage", base.damage_throw)] {
            if max > 0 {
                let up = |v: i64| if item.item.flags & F_ETHEREAL != 0 { v * 3 / 2 } else { v };
                lines.push(format!("{label}: {} to {}", up(min), up(max)));
            }
        }
    }
    if let (Some(max), Some(cur)) = (ext.max_dur, ext.cur_dur) {
        lines.push(format!("Durability: {cur} of {max}"));
    }
    if let Some(q) = ext.quantity {
        lines.push(format!("Quantity: {q}"));
    }
    // Set bonus lists count only with more pieces worn; the own list and a runeword's list always count.
    let own = ext.lists.first().into_iter().chain(ext.runeword.and(ext.lists.last()).filter(|_| ext.lists.len() > 1));
    lines.extend(stat_texts(data, &values(&own.flatten().cloned().collect::<Vec<_>>())));
    if ext.set_mask.is_some() {
        for bonus in ext.lists.iter().skip(1) {
            lines.extend(stat_texts(data, &values(bonus)).into_iter().map(|l| format!("(set bonus) {l}")));
        }
    }
    let mut state = Vec::new();
    if item.item.flags & F_ETHEREAL != 0 {
        state.push("Ethereal".to_string());
    }
    if let Some(n) = ext.sockets {
        let filled: Vec<_> = item.socketed.iter().map(|c| item_text(data, c).name).collect();
        state.push(if filled.is_empty() { format!("Socketed ({n})") } else { format!("Socketed ({n}: {})", filled.join(", ")) });
    }
    if !state.is_empty() {
        lines.push(state.join(", "));
    }
    ItemText { name: name.unwrap_or_else(|| base_name.clone()), base: base_name, quality: quality_name(&ext.quality), lines }
}
