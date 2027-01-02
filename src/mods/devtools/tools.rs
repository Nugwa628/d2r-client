//! The commands as tools for Clanker, for other mods and for the chat line.
//!
//! The server's list decides what there is. Commands that take the number of a monster, an area or an item base get a
//! tool that takes its name; every other command becomes a tool as the server describes it.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::link::{ENDED, Session, Spec};
use crate::mods::Origin;
use crate::mods::clanker::extensions::{Extension, Runner, Tool};
use crate::mods::theorycrafter::build::{flag, int, text};
use crate::mods::theorycrafter::data::{Data, LEGACY};
use crate::mods::theorycrafter::hub::hub;

/// What Clanker is told besides the tool descriptions.
const INSTRUCTIONS: &str = "These commands change the running game at once. Names are English table names.";

/// Commands that only read.
const READS: [&str; 2] = ["player", "monster"];
/// The chat line has its own word for this one, which also works without the mod.
const PLAYERS: &str = "players";
const MOST_ITEMS: i64 = 40;

/// A tool that turns names into the numbers the server wants.
pub struct Named {
    pub name: &'static str,
    /// The command it needs.
    pub op: &'static str,
    description: &'static str,
    /// Its arguments in the order in which they are typed.
    pub order: &'static [&'static str],
    schema: fn() -> Value,
    run: fn(Session<'_>, &Data, &Value) -> Result<Value, String>,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

pub const NAMED: [Named; 3] = [
    Named {
        name: "spawn_monsters",
        op: "spawn-monster",
        description: "Spawns monsters around the hero. 'corpses' makes dead ones, for corpse skills.",
        order: &["monster", "count", "distance", "corpses"],
        schema: || object(json!({
            "monster": { "type": "string" }, "count": { "type": "integer", "minimum": 1, "maximum": 40 },
            "distance": { "type": "integer", "minimum": 1, "maximum": 20, "description": "In tiles of a fifth of a room square, default 6" },
            "corpses": { "type": "boolean" }
        }), &["monster"]),
        run: spawn_monsters,
    },
    Named {
        name: "travel",
        op: "warp",
        description: "Moves the hero to an area.",
        order: &["area"],
        schema: || object(json!({ "area": { "type": "string" } }), &["area"]),
        run: |game, data, v| {
            let name = need(v, "area")?;
            let level = data.level(name).ok_or_else(|| format!("no area '{name}', search for it first"))?;
            game.run("warp", &json!({ "level": level.id }))?;
            Ok(json!({ "arrived": level.name }))
        },
    },
    Named {
        name: "drop_item",
        op: "spawn-item",
        description: "Drops an item of a base next to the hero with random rolls. The server picks which unique or set item of the base it is.",
        order: &["item", "count", "level", "quality"],
        schema: || object(json!({
            "item": { "type": "string", "description": "Name or code of the base" },
            "quality": { "type": "string", "enum": ["low", "normal", "superior", "magic", "set", "rare", "unique", "crafted"] },
            "level": { "type": "integer", "minimum": 1, "maximum": 99, "description": "Item level, default that of the area" },
            "count": { "type": "integer", "minimum": 1, "maximum": MOST_ITEMS }
        }), &["item"]),
        run: |game, data, v| {
            let name = need(v, "item")?;
            let base = data.base(name).ok_or_else(|| format!("no item base '{name}', search for it first"))?;
            let (quality, level) = (text(v, "quality").unwrap_or("normal"), int(v, "level").unwrap_or(0));
            let count = drop_items(game, &base.code, quality, level, int(v, "count").unwrap_or(1))?;
            Ok(json!({ "dropped": base.name, "quality": quality, "count": count }))
        },
    },
];

/// Drops `count` items of one kind beside the hero and returns how many.
pub fn drop_items(game: Session<'_>, code: &str, quality: &str, level: i64, count: i64) -> Result<i64, String> {
    let count = count.clamp(1, MOST_ITEMS);
    for _ in 0..count {
        game.run("spawn-item", &json!({ "code": code, "quality": quality, "level": level }))?;
    }
    Ok(count)
}

fn need<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    text(v, key).ok_or_else(|| format!("'{key}' is missing"))
}

/// Evenly spread offsets on rings around the hero.
fn ring(index: i64, count: i64, distance: i64) -> (i64, i64) {
    let angle = std::f64::consts::TAU * index as f64 / count.max(1) as f64;
    let radius = (distance + 2 * (index % 2)) as f64;
    ((radius * angle.cos()).round() as i64, (radius * angle.sin()).round() as i64)
}

fn spawn_monsters(game: Session<'_>, data: &Data, v: &Value) -> Result<Value, String> {
    let name = need(v, "monster")?;
    let monster = data.monster(name).ok_or_else(|| format!("no monster '{name}', search for it first"))?;
    let count = int(v, "count").unwrap_or(1).clamp(1, 40);
    let distance = int(v, "distance").unwrap_or(6).clamp(1, 20);
    if flag(v, "corpses") == Some(true) {
        game.run("spawn-corpse", &json!({ "class": monster.id, "dx": 2, "dy": 2, "count": count }))?;
        return Ok(json!({ "spawned": monster.name, "corpses": count }));
    }
    let mut spawned = 0;
    let mut problem = None;
    for i in 0..count {
        let (dx, dy) = ring(i, count, distance);
        // A wall can block one spot; the others still count.
        match game.run("spawn-monster", &json!({ "class": monster.id, "dx": dx, "dy": dy })) {
            Ok(_) => spawned += 1,
            Err(e) => problem = Some(e),
        }
    }
    match (spawned, problem) {
        (0, Some(e)) => Err(e),
        (_, problem) => Ok(json!({ "spawned": monster.name, "count": spawned, "problem": problem })),
    }
}

/// The tables that have the numbers of the running game server.
fn data() -> Result<Arc<Data>, String> {
    // The hub knows the hero only while the theorycrafter is on.
    if hub().hosted().is_none() && !crate::ruleset::d2r() { Data::for_edition(LEGACY) } else { hub().data() }
}

/// Runs one of [`NAMED`] or a command of the server in this game. It waits for the answer, so not for the window thread.
pub fn call(game: Session<'_>, name: &str, arguments: &Value) -> Result<Value, String> {
    match NAMED.iter().find(|t| t.name == name) {
        Some(tool) => (tool.run)(game, &*data()?, arguments),
        None => game.run(name, arguments),
    }
}

/// A command the server offers, in the shape in which it is called.
pub struct Call {
    pub tool: Tool,
    /// Its arguments in the order in which they are typed.
    pub order: Vec<String>,
}

/// A tool is looked up by its name when the request arrives, which can be after the next game has offered its own.
fn bound(asked: Origin, here: Origin) -> Result<(), String> {
    if asked == here { Ok(()) } else { Err(ENDED.into()) }
}

/// The calls of the game `here`, which refuse what was asked for anywhere else.
pub fn calls(specs: &[Spec], game: Session<'static>, here: Origin) -> Vec<Call> {
    let has = |op: &str| specs.iter().any(|s| s.op == op);
    let named = NAMED.iter().filter(|t| has(t.op)).map(move |t| Call {
        tool: Tool {
            name: t.name.into(),
            description: t.description.into(),
            schema: (t.schema)(),
            writes: true,
            online: false,
            run: Runner::Native(Arc::new(move |arguments, asked| bound(asked, here).and_then(|()| call(game, t.name, arguments)))),
        },
        order: t.order.iter().map(|o| (*o).into()).collect(),
    });
    // Dead monsters are an option of the tool that takes names.
    let plain = specs.iter().filter(|s| s.op != "spawn-corpse" && NAMED.iter().all(|t| t.op != s.op)).map(|s| {
        let op = s.op.clone();
        let writes = !READS.contains(&op.as_str());
        Call {
            order: order(&s.args),
            tool: Tool {
                name: op.replace('-', "_"),
                description: s.description.clone(),
                schema: s.args.clone(),
                writes,
                online: !writes,
                run: Runner::Native(Arc::new(move |arguments, asked| bound(asked, here).and_then(|()| game.run(&op, arguments)))),
            },
        }
    });
    named.chain(plain).collect()
}

/// The arguments a command needs, then the others by name.
fn order(args: &Value) -> Vec<String> {
    let mut out: Vec<String> = args["required"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let all = args["properties"].as_object().map(Map::keys).into_iter().flatten();
    for key in all {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

/// What the mod gives Clanker while the server offers `specs`.
pub fn extension(specs: &[Spec], game: Session<'static>, here: Origin) -> Extension {
    Extension {
        title: "DevTools".into(),
        instructions: INSTRUCTIONS.into(),
        tools: calls(specs, game, here).into_iter().map(|c| c.tool).collect(),
        prompts: Vec::new(),
        words: None,
    }
}

/// The calls that can be typed.
pub fn typed(specs: &[Spec], game: Session<'static>, here: Origin) -> Vec<Call> {
    calls(specs, game, here).into_iter().filter(|c| c.tool.name != PLAYERS).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::mods::devtools::link::link;

    pub fn listed() -> Vec<Spec> {
        let spec = |op: &str, args: Value| Spec { op: op.into(), description: format!("About {op}."), args };
        let args = |properties: Value, required: &[&str]| json!({ "type": "object", "properties": properties, "required": required });
        vec![
            spec("spawn-monster", args(json!({ "class": { "type": "integer" } }), &["class"])),
            spec("spawn-corpse", args(json!({}), &[])),
            spec("warp", args(json!({ "level": { "type": "integer" } }), &["level"])),
            spec("player", args(json!({}), &[])),
            spec("heal", args(json!({}), &[])),
            spec("god", args(json!({ "on": { "type": "boolean" } }), &[])),
            spec("gold", args(json!({ "amount": { "type": "integer" } }), &[])),
            spec("give-skill", args(json!({ "a": { "type": "integer" }, "skill": { "type": "string" } }), &["skill"])),
            spec("players", args(json!({ "count": {} }), &["count"])),
        ]
    }

    #[test]
    fn the_server_decides_which_tools_there_are() {
        let tools = extension(&listed(), link().session(), Origin::default()).tools;
        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        // No drop_item: this server has no spawn-item. A command the client has never heard of is offered as well.
        assert_eq!(names, ["spawn_monsters", "travel", "player", "heal", "god", "gold", "give_skill", "players"]);
        assert!(tools.iter().all(|t| t.writes != (t.name == "player") && t.online != t.writes));
        assert!(extension(&[], link().session(), Origin::default()).tools.is_empty());
        for t in NAMED {
            let schema = (t.schema)();
            let all = schema["properties"].as_object().unwrap();
            assert!(t.order.len() == all.len() && t.order.iter().all(|o| all.contains_key(*o)), "{}", t.name);
        }
        let skill = calls(&listed(), link().session(), Origin::default()).into_iter().find(|c| c.tool.name == "give_skill").unwrap();
        assert_eq!(skill.order, ["skill", "a"]);
    }

    #[test]
    fn spawn_positions_keep_their_distance() {
        for i in 0..12 {
            let (x, y) = ring(i, 12, 6);
            let d = ((x * x + y * y) as f64).sqrt();
            assert!((5.0..9.0).contains(&d), "{i}: {d}");
        }
    }
}
