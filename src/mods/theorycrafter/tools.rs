//! The tools the mod gives Clanker. The editor panel calls the same functions.

use d2_items::item_codec::{Quality, Stat};
use d2_save::character::SavedItem;
use serde_json::{Map, Value, json};

use super::affixes;
use super::build::{Builder, Roll, flag, int, text};
use super::calc::{self, DIFFICULTIES, Speed};
use super::damage::{ELEMENTS, Fight, Log};
use super::data::Data;
use super::describe::{item_text, stat_texts};
use super::edits::{self, Edit, Place, Target, spec_name};
use super::hub::Game;
use super::kb::{self, Kind};
use super::view;
use crate::cast_sounds::AnimData;
use crate::mods::clanker::chat::{Speaker, chat};
use crate::mods::clanker::names::norm;
use crate::mods::devtools::link::link;
use crate::mods::devtools::tools::drop_items;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// Changes the character or the game.
    pub writes: bool,
    schema: fn() -> Value,
    run: fn(&Game<'_>, &Value) -> Result<Value, String>,
}

impl Tool {
    pub fn schema(&self) -> Value {
        (self.schema)()
    }
}

/// What Clanker is told besides the tool descriptions.
pub const INSTRUCTIONS: &str = "The tables hold the exact data of this installation. \
Names are English table names; search when a name is not found and take the obvious match. \
create_item without a place drops a simple item at once when the DevTools mod is on; exact stats, edits of carried items and hero changes are written to the save and \
appear when the player leaves and re-enters the game, so say that when a result says it is queued.";

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

fn nothing() -> Value {
    object(json!({}), &[])
}

fn item_schema() -> Value {
    json!({
        "type": "object",
        "description": "An item. Give 'code' (base name or code), or 'unique', 'set' or 'runeword' with a name. Everything else is optional.",
        "properties": {
            "code": { "type": "string", "description": "Base item, such as 'Archon Plate' or its table code" },
            "quality": { "type": "string", "enum": ["normal", "superior", "low", "magic", "rare", "crafted", "set", "unique"] },
            "unique": { "type": "string", "description": "Unique item name" },
            "set": { "type": "string", "description": "Set item name" },
            "runeword": { "type": "string", "description": "Runeword name; the runes are inserted" },
            "magic": { "type": "object", "description": "Makes a new magic item, {prefix, suffix}: affix names or ids, or {name or id, values: [one per variable stat], roll}" },
            "rare": { "type": "object", "description": "Makes a new rare item, {prefixes: [up to 3], suffixes: [up to 3]}: affixes as for magic, null for an empty slot" },
            "crafted": { "type": "object", "description": "As rare" },
            "roll": { "type": "string", "enum": ["max", "min", "average", "random"], "description": "Variable stats, default max" },
            "ilvl": { "type": "integer", "minimum": 1, "maximum": 99 },
            "ethereal": { "type": "boolean" },
            "identified": { "type": "boolean" },
            "sockets": { "type": "integer", "minimum": 0, "maximum": 6 },
            "socketed": { "type": "array", "description": "Runes, gems or jewels: names, codes or item objects" },
            "props": { "type": "array", "items": { "type": "object" }, "description": "Table properties: {prop, par, min, max}" },
            "stats": { "type": "array", "items": { "type": "object" }, "description": "Exact stats: {stat, value} and for skills {skill, level, charges} or {class, tab}" },
            "affixes": { "type": "object", "description": "modify_item only, changes single affixes of a magic, rare or crafted item and keeps the rest: {prefixes: [up to 3], suffixes: [up to 3]} in the order of hero_items, each 'keep', null to clear it, or an affix as for magic" },
            "remove_stats": { "type": "array", "description": "modify_item only: stat names" },
            "clear_stats": { "type": "boolean", "description": "modify_item only: removes all own stats first" },
            "personalized": { "type": "string" },
            "defense": { "type": "integer" },
            "durability": { "type": "integer" },
            "max_durability": { "type": "integer" },
            "quantity": { "type": "integer" },
            "count": { "type": "integer", "minimum": 1, "maximum": 40 }
        },
        "additionalProperties": false
    })
}

/// An item a tool was given. A field that nothing reads is an error, or the item would lack what was asked for.
fn item_spec<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    let spec = need_object(v, key)?;
    known_fields(spec, &item_schema()["properties"])?;
    Ok(spec)
}

fn known_fields(spec: &Value, known: &Value) -> Result<(), String> {
    let only = |place: &str, fields: &[&str]| match spec[place].as_object().and_then(|o| o.keys().find(|k| !fields.contains(&k.as_str()))) {
        Some(k) => Err(format!("'{place}' has no field '{k}', only {}", fields.join(", "))),
        None => Ok(()),
    };
    for field in spec.as_object().into_iter().flatten().map(|f| f.0.as_str()) {
        if known.get(field).is_none() {
            return Err(match field {
                "prefix" | "suffix" | "prefixes" | "suffixes" => {
                    format!("put '{field}' into 'magic', 'rare' or 'crafted' for a new item, or into 'affixes' to change one")
                }
                _ => format!("an item has no field '{field}'"),
            });
        }
    }
    only("magic", &["prefix", "suffix"])?;
    only("rare", &["prefix", "suffix", "prefixes", "suffixes"])?;
    only("crafted", &["prefix", "suffix", "prefixes", "suffixes"])?;
    only("affixes", &["prefix", "suffix", "prefixes", "suffixes"])?;
    if spec.get("affixes").is_some() && Builder::is_replacement(spec) {
        return Err("give 'affixes' to change single ones, or a quality with its own affixes for a new item, not both".into());
    }
    // An item in a socket is a specification too.
    spec["socketed"].as_array().into_iter().flatten().filter(|s| s.is_object()).try_for_each(|s| known_fields(s, known))
}

const PLACE: &str = "auto, inventory, stash, cube, 'inventory x,y', or worn: head, amulet, armor, weapon, shield, ring1, ring2, belt, boots, gloves, swap weapon, swap shield";

fn target_schema() -> Value {
    json!({ "type": "string", "description": "The item's 'at' from hero_items, such as 'head' or 'inventory 3,0', or its name" })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "search",
        description: "Searches items, uniques, sets, runewords, affixes, skills, monsters, areas, classes, item stats and properties by words.",
        writes: false,
        schema: || object(json!({
            "query": { "type": "string" },
            "kind": { "type": "string", "enum": Kind::ALL.map(|k| k.1) },
            "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
        }), &["query"]),
        run: |hub, v| {
            let kind = text(v, "kind").map(Kind::parse).transpose()?;
            let limit = int(v, "limit").unwrap_or(12).clamp(1, 50) as usize;
            let hits = kb::search(&*hub.data()?, need(v, "query")?, kind, limit);
            Ok(hits.iter().map(|h| json!({ "kind": h.kind.name(), "key": h.key, "name": h.name, "note": h.note })).collect())
        },
    },
    Tool {
        name: "lookup",
        description: "Everything about one entry: item base, unique, set, set_item, runeword, prefix, suffix, skill, monster, area, class, stat or property.",
        writes: false,
        schema: || object(json!({ "kind": { "type": "string", "enum": Kind::ALL.map(|k| k.1) }, "name": { "type": "string" } }), &["kind", "name"]),
        run: |hub, v| kb::lookup(&*hub.data()?, Kind::parse(need(v, "kind")?)?, need(v, "name")?),
    },
    Tool {
        name: "table_rows",
        description: "Raw rows of an installed game table (skills, treasureclassex, cubemain, missiles, superuniques and others) that contain a text. For facts the other tools do not word.",
        writes: false,
        schema: || object(json!({
            "table": { "type": "string" }, "text": { "type": "string" },
            "columns": { "type": "array", "items": { "type": "string" } },
            "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
        }), &["table"]),
        run: |hub, v| {
            let columns: Vec<String> = v.get("columns").and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect();
            kb::rows(&*hub.data()?, need(v, "table")?, text(v, "text").unwrap_or(""), &columns, int(v, "limit").unwrap_or(5).clamp(1, 50) as usize)
        },
    },
    Tool {
        name: "monster",
        description: "Level, life and resistances of a monster in all difficulties, for an area level and a number of players.",
        writes: false,
        schema: || object(json!({ "name": { "type": "string" }, "level": { "type": "integer" }, "players": { "type": "integer", "minimum": 1, "maximum": 8 } }), &["name"]),
        run: |hub, v| kb::monster(&*hub.data()?, need(v, "name")?, int(v, "level"), int(v, "players").unwrap_or(1)),
    },
    Tool {
        name: "experience",
        description: "Experience at a level and to the next one.",
        writes: false,
        schema: || object(json!({ "level": { "type": "integer", "minimum": 1, "maximum": 99 }, "class": { "type": "string" } }), &["level"]),
        run: |hub, v| {
            let data = hub.data()?;
            let class = text(v, "class").map_or(Ok(0), |c| data.class(c).map(|c| c.id).ok_or_else(|| format!("unknown class '{c}'")))?;
            calc::experience(&data, class, int(v, "level").unwrap_or(1) as u32).ok_or_else(|| "no such level".into())
        },
    },
    Tool {
        name: "breakpoints",
        description: "Frame breakpoints of a class for cast, recovery, block or attack speed. 'bonus' marks the reached and the next step; attack needs 'weapon' (a base name).",
        writes: false,
        schema: || object(json!({
            "class": { "type": "string", "description": "Default: the hero's class" },
            "speed": { "type": "string", "enum": Speed::ALL.map(|s| s.1) },
            "weapon": { "type": "string" }, "bonus": { "type": "integer", "minimum": 0 }
        }), &["speed"]),
        run: breakpoints,
    },
    Tool {
        name: "time_to_kill",
        description: "Seconds to kill a monster with the damage of the last measured fight or a given damage per second by element, after resistances. Ignores pierce, minus-resistance and the monster's healing.",
        writes: false,
        schema: || object(json!({
            "monster": { "type": "string" }, "difficulty": { "type": "string", "enum": DIFFICULTIES }, "level": { "type": "integer" },
            "players": { "type": "integer", "minimum": 1, "maximum": 8 },
            "dps": { "type": "object", "description": "For example {\"fire\": 2500}; default: the last fight's damage before resistances is not known, so its damage as dealt" }
        }), &["monster"]),
        run: time_to_kill,
    },
    Tool {
        name: "hero_status",
        description: "The hero: class, level, attributes, life, mana, resistances, speeds with breakpoints, damage, area, difficulty, gold.",
        writes: false,
        schema: nothing,
        run: |hub, _| Ok(view::status(&*hub.data()?, &*hub.snapshot()?)),
    },
    Tool {
        name: "hero_items",
        description: "Items worn and carried by the hero and worn by the mercenary, with their stats and the 'at' that edit tools take.",
        writes: false,
        schema: || object(json!({ "where": { "type": "string", "enum": ["worn", "inventory", "stash", "cube", "belt", "mercenary", "all"] } }), &[]),
        run: |hub, v| {
            let wanted = text(v, "where").unwrap_or("all");
            let (data, snapshot) = (hub.data()?, hub.snapshot()?);
            let items = view::items(&snapshot).into_iter().filter(|i| match i.place {
                Place::Worn(_) => matches!(wanted, "worn" | "all"),
                place => wanted == "all" || place.describe().starts_with(wanted),
            });
            let note = if matches!(wanted, "stash" | "cube") { Some("the stash and the cube are only known while they are open") } else { None };
            Ok(json!({ "items": items.map(|i| view::item_json(&data, &i)).collect::<Vec<_>>(), "note": note }))
        },
    },
    Tool {
        name: "preview_item",
        description: "Builds an item and returns its name and stats without giving it to the hero.",
        writes: false,
        schema: || object(json!({ "item": item_schema() }), &["item"]),
        run: |hub, v| {
            let data = hub.data()?;
            let mut builder = Builder::new(&data, None, Roll::Max);
            let item = item_text(&data, &builder.create(item_spec(v, "item")?)?);
            Ok(json!({ "name": item.name, "base": item.base, "quality": item.quality, "stats": item.lines, "notes": builder.warnings }))
        },
    },
    Tool {
        name: "create_item",
        description: "Gives the hero an item. Simple items drop next to the hero at once; items with exact stats, a roll or a place are queued for the next time the hero enters the game.",
        writes: true,
        schema: || object(json!({
            "item": item_schema(), "place": { "type": "string", "description": PLACE },
            "when": { "type": "string", "enum": ["auto", "now", "next_game"] }
        }), &["item"]),
        run: create_item,
    },
    Tool {
        name: "modify_item",
        description: "Changes an item the hero has: single values (sockets, ethereal, stats, defense, runeword ...) or, with a new quality or unique name, the whole item. Queued for the next time the hero enters the game.",
        writes: true,
        schema: || object(json!({ "target": target_schema(), "changes": item_schema() }), &["target", "changes"]),
        run: |hub, v| {
            let edit = Edit::Modify { target: target(hub, need(v, "target")?)?, spec: item_spec(v, "changes")?.clone() };
            queued(hub, edit)
        },
    },
    Tool {
        name: "copy_item",
        description: "Copies an item the hero has. Queued for the next time the hero enters the game.",
        writes: true,
        schema: || object(json!({ "target": target_schema(), "place": { "type": "string", "description": PLACE } }), &["target"]),
        run: |hub, v| {
            let place = Place::parse(text(v, "place").unwrap_or("auto"))?;
            queued(hub, Edit::Copy { target: target(hub, need(v, "target")?)?, place })
        },
    },
    Tool {
        name: "delete_item",
        description: "Deletes an item the hero has. Queued for the next time the hero enters the game.",
        writes: true,
        schema: || object(json!({ "target": target_schema() }), &["target"]),
        run: |hub, v| queued(hub, Edit::Delete { target: target(hub, need(v, "target")?)? }),
    },
    Tool {
        name: "edit_hero",
        description: "Sets level, attributes, unspent points, gold and skill points. The limits are those of the character's save format; an error names them. Queued for the next time the hero enters the game.",
        writes: true,
        schema: || {
            let number = || json!({ "type": "integer", "minimum": 0 });
            object(json!({
                "level": number(), "strength": number(), "dexterity": number(), "vitality": number(), "energy": number(),
                "stat_points": number(), "skill_points": number(), "gold": number(), "stash_gold": number(),
                "skills": { "type": "object", "description": "Points by skill name", "additionalProperties": { "type": "integer" } },
                "reset_stats": { "type": "boolean" }, "reset_skills": { "type": "boolean" }
            }), &[])
        },
        run: |hub, v| {
            if v.as_object().is_none_or(Map::is_empty) {
                return Err("nothing to change".into());
            }
            queued(hub, Edit::Hero(v.clone()))
        },
    },
    Tool {
        name: "builds",
        description: "Stored builds of this hero (attributes, skills, all items): list them, or queue storing the present one or loading one.",
        writes: true,
        schema: || object(json!({ "action": { "type": "string", "enum": ["list", "store", "load"] }, "name": { "type": "string" } }), &["action"]),
        run: |hub, v| match need(v, "action")? {
            "list" => Ok(json!({ "builds": super::builds_of(&hub.character()?) })),
            "store" => queued(hub, Edit::SaveBuild(super::build_name(need(v, "name")?)?)),
            "load" => queued(hub, Edit::LoadBuild(super::build_name(need(v, "name")?)?)),
            other => Err(format!("unknown action '{other}'")),
        },
    },
    Tool {
        name: "pending_changes",
        description: "Lists the queued changes, or cancels one ('cancel': id) or all ('cancel_all': true). The player must confirm a 'held' one in the editor: it may be meant for another hero of this name or for an older save.",
        writes: true,
        schema: || object(json!({ "cancel": { "type": "integer" }, "cancel_all": { "type": "boolean" } }), &[]),
        run: |hub, v| {
            if flag(v, "cancel_all") == Some(true) {
                return Ok(json!({ "cancelled": hub.cancel_all()? }));
            }
            let data = hub.own_data()?;
            if let Some(id) = int(v, "cancel") {
                let q = hub.cancel(Some(id as u64))?.ok_or("no such change")?;
                return Ok(json!({ "cancelled": q.edit.describe(&data) }));
            }
            let held: Vec<_> = hub.held().unwrap_or_default().into_iter().map(|q| q.id).collect();
            Ok(hub.waiting()?.iter().map(|q| json!({ "id": q.id, "character": q.hero.character, "change": q.edit.describe(&data), "held": held.contains(&q.id) })).collect())
        },
    },
    Tool {
        name: "nearby_monsters",
        description: "Monsters in sight of the hero with their life in percent.",
        writes: false,
        schema: nothing,
        run: |hub, _| Ok(view::monsters(&*hub.snapshot()?)),
    },
    Tool {
        name: "damage_report",
        description: "Damage of the last fight and of the session: total, per second, by element and monster. 'reset' starts a new measurement, 'export' writes the log to a CSV file.",
        writes: false,
        schema: || object(json!({ "reset": { "type": "boolean" }, "export": { "type": "boolean" } }), &[]),
        run: |hub, v| {
            let data = hub.own_data()?;
            let (export, reset) = (flag(v, "export") == Some(true), flag(v, "reset") == Some(true));
            // Numbers and file come from one look at the log of this game.
            let (mut out, csv) = hub.log(|log| {
                let out = json!({ "last_fight": fight_json(&data, &log.fight), "session": fight_json(&data, &log.session) });
                let csv = export.then(|| csv(&data, log));
                if reset && !export {
                    log.clear();
                }
                (out, csv)
            })?;
            if let Some(csv) = csv {
                out["file"] = json!(write_log(&csv)?);
                if reset {
                    // A game that ended meanwhile took its log along.
                    let _ = hub.log(Log::clear);
                }
            }
            Ok(out)
        },
    },
];

/// Runs a tool for the game in which it was asked for.
pub fn call(hub: &Game<'_>, name: &str, arguments: &Value) -> Result<Value, String> {
    let tool = TOOLS.iter().find(|t| t.name == name).ok_or_else(|| format!("no tool '{name}'"))?;
    (tool.run)(hub, arguments)
}

fn need<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    text(v, key).ok_or_else(|| format!("'{key}' is missing"))
}

fn need_object<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key).filter(|o| o.is_object() || o.is_string()).ok_or_else(|| format!("'{key}' is missing"))
}

/// Queues an edit after trying the item it makes, so that a mistake shows at once and not at the next join.
pub fn queued(hub: &Game<'_>, edit: Edit) -> Result<Value, String> {
    let data = hub.data()?;
    let mut notes = Vec::new();
    match &edit {
        Edit::Hero(v) => edits::check_hero_values(v, &data)?,
        Edit::Create { spec, .. } => {
            let mut b = Builder::new(&data, None, Roll::Max);
            b.create(spec)?;
            notes = b.warnings;
        }
        Edit::Modify { target, spec } => {
            let mut b = Builder::new(&data, None, Roll::Max);
            let plain = b.create(&json!({ "code": target.code }))?;
            // The stand-in has no sockets or stats, so only complaints about the values themselves count.
            let checked: Value = spec.as_object().into_iter().flatten()
                .filter(|(k, _)| matches!(k.as_str(), "stats" | "props" | "code" | "roll" | "runeword" | "unique" | "set" | "magic" | "rare" | "crafted" | "quality" | "personalized"))
                .map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>().into();
            b.warnings.clear();
            b.modify(&plain, &checked)?;
            if let Some(change) = spec.get("affixes") {
                b.modify(&stand_in(plain, target)?, &json!({ "affixes": change }))?;
            }
            notes = b.warnings;
        }
        _ => {}
    }
    let text = edit.describe(&data);
    let id = hub.queue(edit)?;
    Ok(json!({ "queued": text, "id": id, "notes": notes, "applies": "when the hero leaves the game and enters it again" }))
}

/// The chosen item as far as it is known, to try a change of its affixes.
fn stand_in(mut plain: SavedItem, target: &Target) -> Result<SavedItem, String> {
    let ext = plain.item.ext.as_mut().ok_or("this item has no affixes")?;
    let seen = &target.seen;
    ext.quality = match seen.quality {
        Some("magic") => Quality::Magic { prefix: 0, suffix: 0 },
        Some("rare") | None => Quality::Rare { name1: 0, name2: 0, affixes: [None; 6] },
        Some("crafted") => Quality::Crafted { name1: 0, name2: 0, affixes: [None; 6] },
        Some(_) => return Err("only magic, rare and crafted items have affixes".into()),
    };
    if let (Some(ids), Some(stats)) = (seen.affixes, &seen.stats) {
        affixes::store(&mut ext.quality, ids)?;
        ext.lists = vec![stats.iter().map(|s| Stat { id: s.id.into(), param: s.param, value: s.value }).collect()];
    }
    ext.ilvl = seen.level.map_or(99, u32::from);
    ext.sockets = seen.sockets.filter(|n| *n > 0).map(u32::from);
    Ok(plain)
}

/// Finds an item by its place or by its name.
fn target(hub: &Game<'_>, wanted: &str) -> Result<Target, String> {
    let items = view::items(&*hub.snapshot()?);
    if let Ok(place) = Place::parse(wanted) {
        return items.iter().find(|i| i.place == place).map(view::Item::target).ok_or_else(|| format!("no item at {wanted}"));
    }
    let named = norm(wanted);
    let matches: Vec<_> = items.iter().filter(|i| [&i.name, &i.base].into_iter().any(|n| norm(n) == named)).collect();
    match matches.as_slice() {
        [one] => Ok(one.target()),
        [] => Err(format!("the hero carries no '{wanted}'")),
        several => Err(format!("several items match: {}", several.iter().map(|i| i.place.describe()).collect::<Vec<_>>().join(", "))),
    }
}

/// The base, quality and level with which the server's item drop makes exactly this kind of item.
pub fn droppable(data: &Data, spec: &Value) -> Option<(String, &'static str, i64)> {
    let level = int(spec, "ilvl").unwrap_or(99).clamp(1, 99);
    let only = |keys: &[&str]| spec.as_object().is_none_or(|o| o.keys().all(|k| keys.contains(&k.as_str()) || matches!(k.as_str(), "ilvl" | "count" | "quality")));
    if let Some(name) = text(spec, "unique") {
        let unique = data.unique(name).filter(|_| only(&["unique", "code"]))?;
        // The server picks among the uniques of a base, so the name is only certain when there is one.
        let single = data.uniques_of(&unique.code).filter(|u| u.level <= level).count() == 1;
        let same_base = text(spec, "code").is_none_or(|c| data.base(c).is_some_and(|b| b.code == unique.code));
        return (single && same_base && unique.enabled && unique.level <= level).then(|| (unique.code.clone(), "unique", level));
    }
    let code = data.base(text(spec, "code").or(spec.as_str())?)?.code.clone();
    let quality = match text(spec, "quality").unwrap_or("normal") {
        "normal" => "normal",
        "superior" => "superior",
        "magic" => "magic",
        "rare" => "rare",
        _ => return None,
    };
    only(&["code"]).then_some((code, quality, level))
}

fn create_item(hub: &Game<'_>, v: &Value) -> Result<Value, String> {
    let data = hub.data()?;
    let spec = item_spec(v, "item")?;
    let when = text(v, "when").unwrap_or("auto");
    let drop = droppable(&data, spec);
    let commands = link().session();
    // Without DevTools nothing can be dropped, so the item comes with the next game.
    if when == "now" || (when != "next_game" && text(v, "place").is_none() && commands.has("spawn-item")) {
        if let Some((code, quality, level)) = drop {
            // Only a game that runs offers it. When this game still runs after that look, it was this one.
            commands.need("spawn-item")?;
            hub.character()?;
            let count = drop_items(commands, &code, quality, level, int(spec, "count").unwrap_or(1))?;
            return Ok(json!({ "dropped": spec_name(spec, &data), "count": count, "note": "on the ground next to the hero, with random rolls" }));
        }
        if when == "now" {
            return Err("the running game can only drop plain, superior, magic and rare bases and uniques that are alone on their base; use when = next_game".into());
        }
    }
    queued(hub, Edit::Create { spec: spec.clone(), place: Place::parse(text(v, "place").unwrap_or("auto"))? })
}

fn breakpoints(hub: &Game<'_>, v: &Value) -> Result<Value, String> {
    let data = hub.data()?;
    let wanted = need(v, "speed")?;
    let speed = Speed::ALL.iter().find(|s| s.1 == wanted).map(|s| s.0).ok_or("unknown speed")?;
    let class = match text(v, "class") {
        Some(name) => data.class(name).ok_or_else(|| format!("unknown class '{name}'"))?,
        None => hub.snapshot()?.hud.class.and_then(|c| data.classes.get(usize::from(c))).ok_or("name a class")?,
    };
    let (weapon, weapon_speed) = match text(v, "weapon") {
        Some(name) => view::weapon_class(&data, &data.base(name).ok_or_else(|| format!("no weapon '{name}'"))?.code),
        None if speed == Speed::Attack => return Err("attack breakpoints need 'weapon'".into()),
        None => ("hth".into(), 0),
    };
    let anim = AnimData::installed().ok_or("the animation table is not installed")?;
    let steps = calc::breakpoints(anim, class, speed, &weapon, weapon_speed).ok_or("no such animation")?;
    let reached = int(v, "bonus").map(|b| {
        let (now, next) = calc::position(&steps, b.max(0) as u32);
        json!({ "bonus": b, "frames": now.map(|s| s.1), "next_step": next.map(|s| json!({ "bonus": s.0, "frames": s.1 })) })
    });
    Ok(json!({
        "class": class.name, "bonus_name": speed.label(), "steps": steps.iter().map(|(b, f)| json!({ "bonus": b, "frames": f })).collect::<Vec<_>>(),
        "reached": reached, "note": "frames of 1/25 second in human form; normal attack only for attack speed",
    }))
}

fn time_to_kill(hub: &Game<'_>, v: &Value) -> Result<Value, String> {
    let data = hub.data()?;
    let name = need(v, "monster")?;
    let m = data.monster(name).ok_or_else(|| format!("no monster '{name}', search for it first"))?;
    let difficulty = match text(v, "difficulty") {
        Some(d) => calc::difficulty(d).ok_or("unknown difficulty")?,
        None => hub.snapshot().ok().and_then(|s| s.difficulty).unwrap_or(2),
    };
    let mut dps = [0.0; 6];
    if let Some(given) = v.get("dps").and_then(Value::as_object) {
        for (element, value) in given {
            let i = ELEMENTS.iter().position(|e| e == element).ok_or_else(|| format!("unknown element '{element}', use {}", ELEMENTS.join(", ")))?;
            dps[i] = value.as_f64().unwrap_or(0.0);
        }
    } else {
        let fight = hub.log(|log| log.fight.clone())?;
        if fight.total <= 0.0 {
            return Err("no damage is measured yet: hit something first or give 'dps'".into());
        }
        dps = fight.parts.map(|p| p / fight.seconds.max(1.0));
    }
    let life = calc::monster_life(&data, m, difficulty, int(v, "level"), int(v, "players").unwrap_or(1)).ok_or("no life data")?;
    let seconds = life.map(|l| calc::time_to_kill(l, m.resist[difficulty], dps).map(|s| (s * 10.0).round() / 10.0));
    Ok(json!({ "monster": m.name, "difficulty": DIFFICULTIES[difficulty], "life": life, "seconds": seconds,
        "immune": seconds[0].is_none(), "dps": ELEMENTS.iter().zip(dps).filter(|d| d.1 > 0.0).map(|(e, d)| ((*e).to_string(), json!(d.round()))).collect::<Map<_, _>>() }))
}

fn fight_json(data: &Data, f: &Fight) -> Value {
    let name = |class: i32| u32::try_from(class).ok().and_then(|c| data.monsters.iter().find(|m| m.id == c)).map_or_else(|| format!("monster {class}"), |m| m.name.clone());
    let mut victims: Vec<_> = f.by_victim.iter().collect();
    victims.sort_by(|a, b| b.1.total_cmp(a.1));
    json!({
        "damage": f.total.round(), "per_second": f.dps().round(), "seconds": (f.seconds * 10.0).round() / 10.0, "hits": f.hits, "kills": f.kills,
        "biggest_hit": f.biggest.round(), "damage_taken": f.taken.round(),
        "by_element": ELEMENTS.iter().zip(f.parts).filter(|p| p.1 > 0.0).map(|(e, p)| ((*e).to_string(), json!(p.round()))).collect::<Map<_, _>>(),
        "by_monster": victims.into_iter().take(8).map(|(c, d)| json!({ "name": name(*c), "damage": d.round() })).collect::<Vec<_>>(),
    })
}

/// Writes the damage log to the mod's directory and returns the file's path.
pub fn export_log(hub: &Game<'_>) -> Result<String, String> {
    let data = hub.own_data()?;
    write_log(&hub.log(|log| csv(&data, log))?)
}

fn csv(data: &Data, log: &Log) -> String {
    log.csv(|class| u32::try_from(class).ok().and_then(|c| data.monsters.iter().find(|m| m.id == c)).map_or_else(|| class.to_string(), |m| m.name.clone()))
}

fn write_log(csv: &str) -> Result<String, String> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = super::settings::directory().ok_or("no data directory")?.join("logs").join(format!("damage-{stamp}.csv"));
    crate::mods::files::write_file(&path, csv.as_bytes())?;
    chat().line(Speaker::Notice, format!("Damage log: {}", path.display()));
    Ok(path.display().to_string())
}

/// The worded difference between two stat lists, for comparing an item before and after.
pub fn changes(data: &Data, before: &[d2r_ui::item_stat_lines::StatValue], after: &[d2r_ui::item_stat_lines::StatValue]) -> (Vec<String>, Vec<String>) {
    let (old, new) = (stat_texts(data, before), stat_texts(data, after));
    let lost = old.iter().filter(|l| !new.contains(l)).cloned().collect();
    let gained = new.iter().filter(|l| !old.contains(l)).cloned().collect();
    (lost, gained)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_item_fields_are_refused() {
        let check = |spec: Value| item_spec(&json!({ "item": spec }), "item").map(|_| ());
        assert_eq!(check(json!({ "code": "Ring", "rare": { "prefixes": ["Cobalt", null], "suffixes": [] }, "roll": "max" })), Ok(()));
        assert_eq!(check(json!({ "code": "Ring", "affixes": { "prefixes": ["keep", null] } })), Ok(()));
        assert!(check(json!({ "code": "Ring", "quality": "rare", "prefixes": ["Cobalt"] })).unwrap_err().contains("'rare'"));
        assert!(check(json!({ "base": "Ring" })).unwrap_err().contains("'base'"));
        assert!(check(json!({ "code": "Ring", "magic": { "prefixes": ["Cobalt"] } })).unwrap_err().contains("only prefix, suffix"));
        assert!(check(json!({ "code": "Cap", "socketed": ["El Rune", { "code": "Jewel", "suffix": "of Fervor" }] })).is_err());
    }

    #[test]
    fn single_affixes_and_a_new_identity_do_not_mix() {
        let both = json!({ "item": { "affixes": { "prefixes": ["Cobalt"] }, "rare": { "prefixes": ["Azure"] } } });
        assert!(item_spec(&both, "item").unwrap_err().contains("not both"));
    }

    #[test]
    fn every_tool_has_an_object_schema_and_a_unique_name() {
        let mut names = std::collections::HashSet::new();
        for t in TOOLS {
            assert!(names.insert(t.name), "{}", t.name);
            let schema = t.schema();
            assert_eq!(schema["type"], "object", "{}", t.name);
            let properties = schema["properties"].as_object().unwrap();
            for required in schema["required"].as_array().unwrap() {
                assert!(properties.contains_key(required.as_str().unwrap()), "{}", t.name);
            }
        }
    }
}
