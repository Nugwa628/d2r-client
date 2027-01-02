//! Search and lookup over the installed tables: what Clanker and the editor's search fields know.

use serde_json::{Map, Value, json};

use super::calc::{self, DIFFICULTIES};
use super::data::{Affix, Data, Family, Named, PropRoll};
use crate::mods::clanker::names::{distance, norm};
use super::describe::property_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Base,
    Unique,
    Set,
    SetItem,
    Runeword,
    Prefix,
    Suffix,
    Skill,
    Monster,
    Level,
    Class,
    Stat,
    Property,
}

impl Kind {
    pub const ALL: [(Self, &'static str); 13] = [
        (Self::Base, "base"), (Self::Unique, "unique"), (Self::Set, "set"), (Self::SetItem, "set_item"),
        (Self::Runeword, "runeword"), (Self::Prefix, "prefix"), (Self::Suffix, "suffix"), (Self::Skill, "skill"),
        (Self::Monster, "monster"), (Self::Level, "area"), (Self::Class, "class"), (Self::Stat, "stat"), (Self::Property, "property"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|k| k.0 == self).map_or("", |k| k.1)
    }

    pub fn parse(name: &str) -> Result<Self, String> {
        let wanted = norm(name);
        Self::ALL
            .iter()
            .find(|k| norm(k.1) == wanted)
            .map(|k| k.0)
            .ok_or_else(|| format!("unknown kind '{name}', use {}", Self::ALL.map(|k| k.1).join(", ")))
    }
}

/// One search hit. `key` finds the same entry again with [`lookup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    pub key: String,
    pub name: String,
    pub note: String,
}

/// How well `words` match an entry; the name counts more than the note.
fn score(words: &[String], whole: &str, name: &str, note: &str) -> Option<u32> {
    let (name_norm, note_norm) = (norm(name), norm(note));
    if words.is_empty() {
        return Some(1);
    }
    if name_norm == whole {
        return Some(1000);
    }
    let mut total = 0;
    for w in words {
        total += if name_norm.starts_with(w.as_str()) {
            30
        } else if name.split_whitespace().any(|n| norm(n).starts_with(w.as_str())) {
            20
        } else if name_norm.contains(w.as_str()) {
            10
        } else if note_norm.contains(w.as_str()) {
            3
        } else {
            return None;
        };
    }
    if name_norm.starts_with(whole) {
        total += 100;
    }
    // Among equal matches the shorter name is the closer one.
    Some(total * 4 + 100u32.saturating_sub(name_norm.len() as u32) / 25)
}

fn base_name(data: &Data, code: &str) -> String {
    data.bases.get(code).map_or_else(|| data.types.get(code).map_or(code.to_string(), |t| t.name.clone()), |b| b.name.clone())
}

fn entries<'a>(data: &'a Data, kind: Kind) -> Box<dyn Iterator<Item = Hit> + 'a> {
    let hit = move |key: String, name: &str, note: String| Hit { kind, key, name: name.to_string(), note };
    match kind {
        Kind::Base => Box::new(data.bases.values().filter(|b| b.spawnable || b.quest).map(move |b| hit(b.code.clone(), &b.name, base_name(data, &b.types[0])))),
        Kind::Unique => Box::new(data.uniques.iter().filter(|u| u.enabled).map(move |u| {
            // Rainbow Facets share one name; only their properties tell them apart.
            let alone = data.uniques.iter().filter(|o| o.enabled && o.name == u.name).count() == 1;
            let note = if alone { base_name(data, &u.code) } else { texts(data, &u.code, &u.props).join(", ") };
            hit(format!("#{}", u.id), &u.name, note)
        })),
        Kind::SetItem => Box::new(data.set_items.iter().filter(|u| u.enabled).map(move |u| hit(format!("#{}", u.id), &u.name, format!("{}, {}", base_name(data, &u.code), data.text(&u.set))))),
        Kind::Set => Box::new(data.sets.iter().map(move |s| {
            let items: Vec<_> = data.set_items.iter().filter(|i| i.set == s.key).map(|i| i.name.clone()).collect();
            hit(s.key.clone(), &s.name, items.join(", "))
        })),
        Kind::Runeword => Box::new(data.runewords.iter().map(move |r| {
            let types: Vec<_> = r.include.iter().map(|t| base_name(data, t)).collect();
            hit(r.key.clone(), &r.name, format!("{} in {}", rune_names(data, &r.runes), types.join(", ")))
        })),
        Kind::Prefix | Kind::Suffix => {
            let list = if kind == Kind::Prefix { &data.prefixes } else { &data.suffixes };
            Box::new(list.iter().filter(|a| a.spawnable && !a.mods.is_empty()).map(move |a| {
                let types: Vec<_> = a.include.iter().map(|t| base_name(data, t)).collect();
                hit(a.id.to_string(), &a.name, format!("{} (level {}, {})", texts(data, affix_base(data, a), &a.mods).join(", "), a.level, types.join(", ")))
            }))
        }
        Kind::Skill => Box::new(data.skills.values().filter(|s| !s.name.is_empty()).map(move |s| {
            hit(s.id.to_string(), &s.name, s.class.and_then(|c| data.classes.get(usize::from(c))).map_or("monster or item skill".into(), |c| c.name.clone()))
        })),
        Kind::Monster => Box::new(data.monsters.iter().filter(|m| m.enabled).map(move |m| hit(m.id.to_string(), &m.name, m.key.clone()))),
        Kind::Level => Box::new(data.levels.iter().filter(|l| !l.name.is_empty()).map(move |l| hit(l.id.to_string(), &l.name, format!("act {}", l.act)))),
        Kind::Class => Box::new(data.classes.iter().map(move |c| hit(c.id.to_string(), &c.name, c.code.clone()))),
        Kind::Stat => Box::new(data.stats.values().filter(|s| s.save_bits > 0).map(move |s| {
            let worded = super::describe::stat_texts(data, &[d2r_ui::item_stat_lines::StatValue { id: s.id as u16, param: 0, value: 1 }]);
            hit(s.id.to_string(), &s.name, worded.join(", "))
        })),
        Kind::Property => Box::new(data.properties.iter().map(move |(code, p)| hit(code.clone(), code, p.tooltip.clone()))),
    }
}

/// A base the affix fits, for wording its damage and defense properties.
fn affix_base<'a>(data: &'a Data, a: &Affix) -> &'a str {
    data.bases.values().find(|b| b.spawnable && data.fits(&b.code, &a.include, &a.exclude)).map_or("rin", |b| &b.code)
}

fn rune_names(data: &Data, codes: &[String]) -> String {
    codes.iter().map(|c| base_name(data, c).trim_end_matches(" Rune").to_string()).collect::<Vec<_>>().join(" ")
}

fn texts(data: &Data, code: &str, props: &[PropRoll]) -> Vec<String> {
    props.iter().map(|p| property_text(data, code, p)).collect()
}

/// How far mistyped or misheard `words` are from words of `name`; none if one is like no word of it.
fn close(words: &[String], name: &str) -> Option<u32> {
    let parts: Vec<String> = name.split_whitespace().map(norm).collect();
    let mut total = 0;
    for w in words {
        let best = parts.iter().map(|p| distance(w, p)).min()?;
        if best > (w.chars().count() as u32 + 1) / 4 {
            return None;
        }
        total += best;
    }
    Some(total * 10 + (parts.len() as u32).saturating_sub(words.len() as u32).min(9))
}

/// Entries whose name or note holds every word of `query`, best first, or else those with a similar name. No `kind` searches all of them.
pub fn search(data: &Data, query: &str, kind: Option<Kind>, limit: usize) -> Vec<Hit> {
    let words: Vec<String> = query.split_whitespace().map(norm).filter(|w| !w.is_empty()).collect();
    let whole = norm(query);
    let kinds = Kind::ALL.iter().map(|k| k.0).filter(|k| kind.is_none_or(|wanted| wanted == *k));
    let mut found: Vec<(u32, Hit)> =
        kinds.flat_map(|k| entries(data, k)).filter_map(|h| Some((score(&words, &whole, &h.name, &h.note)?, h))).collect();
    if found.is_empty() && !words.is_empty() {
        let kinds = Kind::ALL.iter().map(|k| k.0).filter(|k| kind.is_none_or(|wanted| wanted == *k));
        found = kinds.flat_map(|k| entries(data, k)).filter_map(|h| Some((1000 - close(&words, &h.name)?, h))).collect();
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(limit).map(|h| h.1).collect()
}

fn named_json(data: &Data, n: &Named) -> Value {
    let base = data.bases.get(&n.code);
    json!({
        "name": n.name,
        "base": base.map(|b| &b.name),
        "base_code": n.code,
        "item_level": n.level,
        "required_level": n.level_req,
        "obtainable": n.enabled,
        "properties": texts(data, &n.code, &n.props),
    })
}

/// Everything the tables say about one entry.
pub fn lookup(data: &Data, kind: Kind, name: &str) -> Result<Value, String> {
    let missing = || format!("no {} '{name}', search for it first", kind.name());
    Ok(match kind {
        Kind::Base => {
            let b = data.base(name).ok_or_else(missing)?;
            let range = |[min, max]: [i64; 2]| (max > 0).then(|| json!([min, max]));
            let tiers: Vec<_> = b.tiers.iter().filter(|t| !t.is_empty()).map(|t| base_name(data, t)).collect();
            json!({
                "name": b.name, "code": b.code, "type": base_name(data, &b.types[0]), "size": b.size,
                "item_level": b.level, "required_level": b.level_req, "required_strength": b.str_req, "required_dexterity": b.dex_req,
                "defense": (b.family == Family::Armor).then(|| json!(b.ac)),
                "damage": range(b.damage), "two_hand_damage": range(b.damage_two_hand), "throw_damage": range(b.damage_throw),
                "weapon_speed": (b.family == Family::Weapon).then_some(b.speed),
                "durability": b.durability, "max_sockets": data.max_sockets(b, 99), "tiers": tiers,
                "uniques": data.uniques_of(&b.code).map(|u| u.name.clone()).collect::<Vec<_>>(),
            })
        }
        Kind::Unique => named_json(data, data.unique(name).ok_or_else(missing)?),
        Kind::SetItem => {
            let item = data.set_item(name).ok_or_else(missing)?;
            let mut v = named_json(data, item);
            v["set"] = json!(data.text(&item.set));
            v["bonuses_with_more_pieces"] = item.bonuses.iter().enumerate().filter(|b| !b.1.is_empty())
                .map(|(i, b)| json!({ "step": i + 1, "properties": texts(data, &item.code, b) })).collect();
            v
        }
        Kind::Set => {
            let wanted = norm(name);
            let set = data.sets.iter().find(|s| norm(&s.name) == wanted || norm(&s.key) == wanted).ok_or_else(missing)?;
            let items: Vec<_> = data.set_items.iter().filter(|i| i.set == set.key).map(|i| named_json(data, i)).collect();
            let partial: Vec<_> = set.partial.iter().map(|(n, p)| format!("{n} items: {}", property_text(data, "rin", p))).collect();
            json!({ "name": set.name, "items": items, "partial_bonuses": partial, "full_bonuses": texts(data, "rin", &set.full) })
        }
        Kind::Runeword => {
            let r = data.runeword(name).ok_or_else(missing)?;
            let fits: Vec<_> = r.include.iter().map(|t| base_name(data, t)).collect();
            let sample = data.bases.values().find(|b| b.spawnable && data.fits(&b.code, &r.include, &r.exclude)).map_or("rin", |b| &b.code);
            let level = r.runes.iter().filter_map(|c| data.bases.get(c)).map(|b| b.level_req).max();
            json!({
                "name": r.name, "runes": rune_names(data, &r.runes), "sockets": r.runes.len(), "item_types": fits,
                "required_level": level, "properties": texts(data, sample, &r.props),
                "note": "the runes add their own properties",
            })
        }
        Kind::Prefix | Kind::Suffix => {
            let list = if kind == Kind::Prefix { &data.prefixes } else { &data.suffixes };
            let wanted = norm(name);
            let rows: Vec<_> = list.iter().filter(|a| a.id.to_string() == wanted || norm(&a.name) == wanted).map(|a| json!({
                "id": a.id, "name": a.name, "item_level": a.level, "required_level": a.level_req, "on_rares": a.rare, "can_roll": a.spawnable,
                "item_types": a.include.iter().map(|t| base_name(data, t)).collect::<Vec<_>>(),
                "properties": texts(data, affix_base(data, a), &a.mods),
            })).collect();
            if rows.is_empty() {
                return Err(missing());
            }
            json!(rows)
        }
        Kind::Skill => {
            let s = &data.skills[&data.skill_id(name).ok_or_else(missing)?];
            let row = data.tables["skills"].records().into_iter().find(|r| data.tables["skills"].get(r, "skill").trim() == s.key);
            json!({
                "id": s.id, "name": s.name, "class": s.class.and_then(|c| data.classes.get(usize::from(c))).map(|c| &c.name),
                "tab": s.page, "required_level": s.req_level, "max_level": s.max_level, "description": s.description,
                "table_row": row.map(|r| filled(&data.tables["skills"], r)),
            })
        }
        Kind::Monster => monster(data, name, None, 1)?,
        Kind::Level => {
            let l = data.level(name).ok_or_else(missing)?;
            let table = &data.tables["levels"];
            let row = table.records().into_iter().find(|r| table.get(r, "Id").trim() == l.id.to_string());
            let spawns = |prefix: &str| -> Vec<String> {
                let Some(row) = row else { return Vec::new() };
                (1..=25).filter_map(|n| data.monsters.iter().find(|m| m.key == table.get(row, &format!("{prefix}{n}")).trim())).map(|m| m.name.clone()).collect()
            };
            json!({
                "id": l.id, "name": l.name, "act": l.act, "waypoint": l.waypoint,
                "monster_level": { "normal": l.monster_level[0], "nightmare": l.monster_level[1], "hell": l.monster_level[2] },
                "monsters_normal": spawns("mon"), "monsters_nightmare_and_hell": spawns("nmon"),
            })
        }
        Kind::Class => {
            let c = data.class(name).ok_or_else(missing)?;
            let skills: Vec<_> = super::edits::class_skills(data, c.id).iter().map(|s| data.skills[s].name.clone()).collect();
            json!({
                "id": c.id, "name": c.name, "start": { "strength": c.stats[0], "dexterity": c.stats[1], "vitality": c.stats[2], "energy": c.stats[3] },
                "life_per_level": c.life_per_level as f64 / 4.0, "mana_per_level": c.mana_per_level as f64 / 4.0,
                "life_per_vitality": c.life_per_vitality as f64 / 4.0, "mana_per_energy": c.mana_per_energy as f64 / 4.0,
                "stat_points_per_level": c.stats_per_level, "skills": skills,
            })
        }
        Kind::Stat => {
            let s = &data.stats[&data.stat_id(name).ok_or_else(missing)?];
            let top = (1i64 << s.save_bits.min(32)) - 1 - s.save_add;
            let parameter = match (s.encode, s.save_param_bits, s.name.as_str()) {
                (2 | 3, ..) => "skill and level",
                (_, 0, _) => "none",
                (_, _, "item_addclassskills") => "class",
                (_, _, "item_addskill_tab") => "class and tab",
                _ => "skill or number",
            };
            json!({ "id": s.id, "name": s.name, "item_range": (s.save_bits > 0).then(|| json!([-s.save_add, top])), "parameter": parameter })
        }
        Kind::Property => {
            let code = name.trim().to_ascii_lowercase();
            let p = data.properties.get(&code).ok_or_else(missing)?;
            json!({ "code": code, "text": p.tooltip, "par": p.param_help, "min": p.min_help, "max": p.max_help,
                "stats": p.funcs.iter().map(|f| f.stat.clone()).filter(|s| !s.is_empty()).collect::<Vec<_>>() })
        }
    })
}

/// A monster in all difficulties. `level` replaces the table level, as an area does in nightmare and hell.
pub fn monster(data: &Data, name: &str, level: Option<i64>, players: i64) -> Result<Value, String> {
    let m = data.monster(name).ok_or_else(|| format!("no monster '{name}', search for it first"))?;
    let mut by = Map::new();
    for (d, label) in DIFFICULTIES.iter().enumerate() {
        let [physical, magic, fire, lightning, cold, poison] = m.resist[d];
        let level = level.or((d == 0 || m.boss).then_some(m.level[d]));
        by.insert((*label).into(), json!({
            "level": level.map_or_else(|| json!("the area's"), |l| json!(l)),
            "life": level.and_then(|l| calc::monster_life(data, m, d, Some(l), players)),
            "resistances": { "physical": physical, "magic": magic, "fire": fire, "lightning": lightning, "cold": cold, "poison": poison },
        }));
    }
    Ok(json!({ "id": m.id, "name": m.name, "key": m.key, "undead": m.undead, "demon": m.demon, "boss": m.boss, "players": players, "difficulties": by }))
}

fn filled(table: &d2_tables::table::Table, row: &[String]) -> Map<String, Value> {
    table.header.iter().zip(row).filter(|(h, v)| !v.trim().is_empty() && !h.starts_with('*')).map(|(h, v)| (h.clone(), json!(v.trim()))).collect()
}

/// Raw rows of an installed table in which some cell holds `text`.
pub fn rows(data: &Data, table: &str, text: &str, columns: &[String], limit: usize) -> Result<Value, String> {
    let wanted_table = table.trim().trim_end_matches(".txt").to_ascii_lowercase();
    let t = data.tables.get(wanted_table.as_str()).ok_or_else(|| {
        let mut names: Vec<_> = data.tables.keys().copied().collect();
        names.sort_unstable();
        format!("no table '{table}', there are {}", names.join(", "))
    })?;
    if let Some(unknown) = columns.iter().find(|c| t.col(c).is_none()) {
        return Err(format!("{wanted_table} has no column '{unknown}', its columns are {}", t.header.join(", ")));
    }
    let wanted = norm(text);
    let matches: Vec<_> = t.records().into_iter().filter(|r| wanted.is_empty() || r.iter().any(|c| norm(c).contains(&wanted))).collect();
    // A row whose first cell is the searched name comes before rows that only refer to it.
    let (first, rest): (Vec<_>, Vec<_>) = matches.iter().copied().partition(|r| r.first().is_some_and(|c| norm(c) == wanted));
    let picked: Vec<_> = first.into_iter().chain(rest).take(limit).map(|r| {
        let all = filled(t, r);
        if columns.is_empty() { all } else { columns.iter().map(|c| (c.clone(), json!(t.get(r, c).trim()))).collect() }
    }).collect();
    Ok(json!({ "table": wanted_table, "matches": matches.len(), "rows": picked }))
}
