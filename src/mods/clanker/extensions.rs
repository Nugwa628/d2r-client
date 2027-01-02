//! What mods give Clanker: tools, prompts, instructions and names for speech.
//!
//! A native mod calls [`register`] when it is switched on and [`remove`] when it is switched off. Every other mod
//! writes a `[clanker]` section into its `mod.toml`; its tools are carried out by a hook that its Wasm module
//! registers. Only mods that are switched on count, so the list of tools always shows what really works.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use d2_mod::HookRegistry;
use d2r_ui::bindings::mod_keys::Combo;
use serde_json::{Map, Value, json};

use crate::mods::{NO_GAME, Origin};
use crate::mods::section::{NAME_LIMIT, SHORT_LIMIT, Section};

const TOOL_LIMIT: usize = 64;
const PROMPT_LIMIT: usize = 32;
const TEXT_LIMIT: usize = 8_000;

/// Gets the arguments and the game in which it was asked for.
pub type Run = Arc<dyn Fn(&Value, Origin) -> Result<Value, String> + Send + Sync>;

#[derive(Clone)]
pub enum Runner {
    Native(Run),
    /// A hook `mod:<namespace>.<event>` that gets `{"tool", "arguments"}` and adds `"result"` or `"error"`.
    Hook(String),
}

#[derive(Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// The JSON schema of the arguments, an object.
    pub schema: Value,
    /// Changes the character or the game.
    pub writes: bool,
    /// Also works outside a private local game.
    pub online: bool,
    pub run: Runner,
}

/// A conversation the player starts with a button or a key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prompt {
    pub id: String,
    pub title: String,
    pub description: String,
    /// What Clanker is told for this conversation. The player does not see it as a message.
    pub instructions: String,
    /// The first message. `{name}` stands for a value of the launch.
    pub text: String,
    /// Sends the first message at once. Else it waits in the input field for the player.
    pub send: bool,
    /// Where its button appears: in the chat, beside the open inventory, on the game screen.
    pub chat: bool,
    pub inventory: bool,
    pub screen: bool,
    /// Its default key. The command is listed with the mod's hotkeys.
    pub hotkey: Option<Combo>,
}

/// Names for the speech recognizer.
#[derive(Clone, Debug, Default)]
pub struct Words {
    /// Every name, to put misheard ones right.
    pub names: Arc<Vec<String>>,
    /// Those that may be said now, the likeliest first.
    pub likely: Vec<String>,
    /// An example of what is said to the tools.
    pub orders: String,
}

pub type WordSource = Arc<dyn Fn() -> Option<Words> + Send + Sync>;

#[derive(Clone, Default)]
pub struct Extension {
    /// The mod's name as players see it.
    pub title: String,
    /// What Clanker is told in every conversation.
    pub instructions: String,
    pub tools: Vec<Tool>,
    pub prompts: Vec<Prompt>,
    pub words: Option<WordSource>,
}

/// A tool under the name Clanker sees.
#[derive(Clone)]
pub struct Offered {
    pub name: String,
    pub mod_id: String,
    pub tool: Tool,
}

/// What a mod's manifest says, as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub mod_id: String,
    pub name: String,
    pub toml: String,
}

#[derive(Default)]
struct State {
    native: BTreeMap<String, Extension>,
    declared: BTreeMap<String, Extension>,
    manifests: Vec<Manifest>,
}

#[derive(Default)]
pub struct Extensions {
    state: Mutex<State>,
    revision: AtomicU64,
}

pub fn extensions() -> &'static Extensions {
    static EXTENSIONS: OnceLock<Extensions> = OnceLock::new();
    EXTENSIONS.get_or_init(Extensions::default)
}

/// Clanker's name for a mod's tool.
fn offered_name(mod_id: &str, tool: &str) -> String {
    let id: String = mod_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("{id}_{tool}")
}

impl Extensions {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Changes when a mod adds or takes away something.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Adds what a native mod offers, in place of what it offered before.
    pub fn register(&self, mod_id: &str, extension: Extension) {
        self.lock().native.insert(mod_id.into(), extension);
        self.changed();
    }

    pub fn remove(&self, mod_id: &str) {
        if self.lock().native.remove(mod_id).is_some() {
            self.changed();
        }
    }

    /// Takes the manifests of all mods that are switched on. Returns the mods whose section is wrong, with the reason.
    pub fn declare(&self, manifests: Vec<Manifest>) -> Vec<(String, String)> {
        let mut s = self.lock();
        if s.manifests == manifests {
            return Vec::new();
        }
        let mut wrong = Vec::new();
        s.declared.clear();
        for m in &manifests {
            match parse(&m.mod_id, &m.name, &m.toml) {
                Ok(Some(e)) => {
                    s.declared.insert(m.mod_id.clone(), e);
                }
                Ok(None) => {}
                Err(e) => wrong.push((m.mod_id.clone(), format!("[clanker] {e}"))),
            }
        }
        s.manifests = manifests;
        drop(s);
        self.changed();
        wrong
    }

    fn all(&self) -> Vec<(String, Extension)> {
        let s = self.lock();
        s.native.iter().chain(&s.declared).map(|(id, e)| (id.clone(), e.clone())).collect()
    }

    /// Every tool, sorted by its name. The first of two equal names counts.
    pub fn tools(&self) -> Vec<Offered> {
        let mut tools: BTreeMap<String, Offered> = BTreeMap::new();
        for (mod_id, e) in self.all() {
            for tool in e.tools {
                let name = offered_name(&mod_id, &tool.name);
                tools.entry(name.clone()).or_insert(Offered { name, mod_id: mod_id.clone(), tool });
            }
        }
        tools.into_values().collect()
    }

    /// The prompts of each mod, under the mod's title.
    pub fn prompts(&self) -> Vec<(String, String, Vec<Prompt>)> {
        let mut by_mod: BTreeMap<String, (String, Vec<Prompt>)> = BTreeMap::new();
        for (mod_id, e) in self.all() {
            if !e.prompts.is_empty() {
                by_mod.entry(mod_id).or_insert_with(|| (e.title.clone(), Vec::new())).1.extend(e.prompts);
            }
        }
        by_mod.into_iter().map(|(id, (title, prompts))| (id, title, prompts)).collect()
    }

    pub fn prompt(&self, mod_id: &str, id: &str) -> Option<Prompt> {
        self.all().into_iter().filter(|m| m.0 == mod_id).flat_map(|m| m.1.prompts).find(|p| p.id == id)
    }

    /// What the mods tell Clanker, each under its title.
    pub fn instructions(&self) -> String {
        let mut out = String::new();
        for (_, e) in self.all().into_iter().filter(|m| !m.1.instructions.trim().is_empty()) {
            out += &format!("\n\n# {}\n{}", e.title, e.instructions.trim());
        }
        out
    }

    /// The names of all mods. Short lists come first: a long one would leave no room for them.
    pub fn words(&self) -> (Vec<Arc<Vec<String>>>, Words) {
        // The sources run without the lock, they may ask for anything.
        let mut all: Vec<Words> = self.all().into_iter().filter_map(|m| m.1.words).filter_map(|w| w()).collect();
        all.sort_by_key(|w| w.likely.len());
        let lists = all.iter().map(|w| w.names.clone()).collect();
        let orders = all.iter().map(|w| w.orders.as_str()).filter(|o| !o.is_empty()).collect::<Vec<_>>().join(" ");
        (lists, Words { names: Arc::default(), likely: all.into_iter().flat_map(|w| w.likely).collect(), orders })
    }

    /// Runs a tool by Clanker's name for it. It was `asked` for in one game, and another one or none can run `now`, a
    /// number as [`crate::mods::private_game`] gives it. The next game can begin after that look and offer a tool of the
    /// same name, so a tool that acts in one game compares `asked` with its own.
    pub fn call(&self, hooks: &HookRegistry, name: &str, arguments: &Value, asked: Origin, now: u64) -> Result<Value, String> {
        let offered = self.tools().into_iter().find(|t| t.name == name).ok_or_else(|| format!("no tool '{name}'"))?;
        if !offered.tool.online && asked.game == NO_GAME {
            return Err("this tool works only in a private local game that this client hosts".into());
        }
        if !offered.tool.online && asked.game != now {
            return Err("the game this was asked for has ended".into());
        }
        match &offered.tool.run {
            Runner::Native(run) => run(arguments, asked),
            Runner::Hook(hook) => {
                fits(&offered.tool.schema, arguments)?;
                let mut payload = json!({ "tool": offered.tool.name, "arguments": arguments });
                let report = hooks.dispatch_json(hook, &mut payload);
                crate::mods::record_dispatch_errors(&report);
                if let Some(e) = payload.get("error").filter(|e| !e.is_null()) {
                    return Err(e.as_str().map_or_else(|| e.to_string(), str::to_string));
                }
                if let Some(result) = payload.get("result") {
                    return Ok(result.clone());
                }
                Err(match report.errors.first() {
                    Some(e) => format!("the mod {} failed: {}", offered.mod_id, e.message),
                    None if report.invoked == 0 => format!("the mod {} does not listen to its hook {hook}", offered.mod_id),
                    None => format!("the mod {} gave no result", offered.mod_id),
                })
            }
        }
    }
}

/// Checks names, presence and plain types of the arguments, so that a module gets only what it declared.
fn fits(schema: &Value, arguments: &Value) -> Result<(), String> {
    let empty = Map::new();
    let properties = schema["properties"].as_object().unwrap_or(&empty);
    let arguments = arguments.as_object().ok_or("the arguments must be an object")?;
    for required in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !arguments.contains_key(required) {
            return Err(format!("'{required}' is missing"));
        }
    }
    for (name, value) in arguments {
        let Some(property) = properties.get(name) else { return Err(format!("there is no argument '{name}'")) };
        let right = match property["type"].as_str() {
            Some("string") => value.is_string(),
            Some("integer") => value.is_i64() || value.is_u64(),
            Some("number") => value.is_number(),
            Some("boolean") => value.is_boolean(),
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            _ => true,
        };
        if !right {
            return Err(format!("'{name}' must be of the type {}", property["type"].as_str().unwrap_or("")));
        }
        if let Some(choices) = property["enum"].as_array() && !choices.contains(value) {
            return Err(format!("'{name}' must be one of {}", Value::from(choices.clone())));
        }
    }
    Ok(())
}

/// Puts values into the `{name}` places of a text. The second value tells whether every place got one.
pub fn filled(text: &str, values: &HashMap<String, String>) -> (String, bool) {
    let (mut out, mut rest, mut whole) = (String::new(), text, true);
    while let Some(start) = rest.find('{') {
        out += &rest[..start];
        rest = &rest[start..];
        let name = rest.find('}').map(|end| &rest[1..end]).filter(|n| is_name(n));
        match name {
            Some(name) => {
                match values.get(name) {
                    Some(v) => out += v,
                    None => whole = false,
                }
                rest = &rest[name.len() + 2..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    (out + rest, whole)
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.len() <= 40 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Reads the `[clanker]` section of a manifest.
pub fn parse(mod_id: &str, title: &str, manifest: &str) -> Result<Option<Extension>, String> {
    let manifest: Value = toml::from_str(manifest).map_err(|e| e.to_string())?;
    let Some(section) = manifest.get("clanker") else { return Ok(None) };
    let mut s = Section::of(String::new(), section)?;
    let instructions = s.text("instructions", TEXT_LIMIT)?;
    let mut tools: Vec<Tool> = Vec::new();
    for (i, v) in s.list("tools", TOOL_LIMIT)?.iter().enumerate() {
        let tool = parse_tool(mod_id, Section::of(format!("tools[{i}]"), v)?)?;
        if tools.iter().any(|t| t.name == tool.name) {
            return Err(format!("tools[{i}] name {} is used twice", tool.name));
        }
        tools.push(tool);
    }
    let mut prompts: Vec<Prompt> = Vec::new();
    for (i, v) in s.list("prompts", PROMPT_LIMIT)?.iter().enumerate() {
        let prompt = parse_prompt(Section::of(format!("prompts[{i}]"), v)?)?;
        if prompts.iter().any(|p| p.id == prompt.id) {
            return Err(format!("prompts[{i}] id {} is used twice", prompt.id));
        }
        prompts.push(prompt);
    }
    let names = s.list("words", 2_000)?.iter().map(|w| w.as_str().map(str::to_string)).collect::<Option<Vec<_>>>().ok_or("words must be texts")?;
    s.end()?;
    let words = (!names.is_empty()).then(|| {
        let words = Words { likely: names.clone(), names: Arc::new(names), orders: String::new() };
        Arc::new(move || Some(words.clone())) as WordSource
    });
    Ok(Some(Extension { title: title.into(), instructions, tools, prompts, words }))
}

fn parse_tool(mod_id: &str, mut s: Section<'_>) -> Result<Tool, String> {
    let name = s.name("name")?;
    if offered_name(mod_id, &name).len() > NAME_LIMIT {
        return Err(s.wrong("name", "is too long together with the name of the mod"));
    }
    let description = s.needed("description", SHORT_LIMIT)?;
    let hook = s.text("hook", 200)?;
    let hook = if hook.is_empty() { default_hook(mod_id) } else { hook };
    if !d2_mod::is_custom_hook_id(&hook) {
        return Err(s.wrong("hook", "must look like mod:my-mod.event"));
    }
    let (writes, online) = (s.flag("writes", false)?, s.flag("online", false)?);
    let (mut properties, mut required) = (Map::new(), Vec::new());
    if let Some(v) = s.get("parameters") {
        for (key, v) in v.as_object().ok_or_else(|| s.wrong("parameters", "must be a table"))? {
            let bad = |what: &str| s.wrong(&format!("parameters.{key}"), what);
            let mut property = v.as_object().ok_or_else(|| bad("must be a table"))?.clone();
            if !is_name(key) {
                return Err(bad("may have only letters, digits and _"));
            }
            if !matches!(property.get("type").and_then(Value::as_str), Some("string" | "integer" | "number" | "boolean" | "array" | "object")) {
                return Err(bad("needs a type: string, integer, number, boolean, array or object"));
            }
            match property.remove("optional") {
                None | Some(Value::Bool(false)) => required.push(key.clone()),
                Some(Value::Bool(true)) => {}
                Some(_) => return Err(bad("optional must be true or false")),
            }
            properties.insert(key.clone(), property.into());
        }
    }
    let schema = json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false });
    s.end()?;
    Ok(Tool { name, description, schema, writes, online, run: Runner::Hook(hook) })
}

/// The hook that carries out a mod's tools unless the manifest names another one.
fn default_hook(mod_id: &str) -> String {
    format!("mod:{}.clanker", mod_id.replace('.', "-"))
}

fn parse_prompt(mut s: Section<'_>) -> Result<Prompt, String> {
    let prompt = Prompt {
        id: s.name("id")?,
        title: s.needed("title", 60)?,
        description: s.text("description", SHORT_LIMIT)?,
        instructions: s.text("instructions", TEXT_LIMIT)?,
        text: s.text("text", TEXT_LIMIT)?,
        send: s.flag("send", true)?,
        chat: s.flag("chat", true)?,
        inventory: s.flag("inventory", false)?,
        screen: s.flag("screen", false)?,
        hotkey: s.combo("hotkey", false)?,
    };
    s.end()?;
    // The player goes on writing after the last word.
    let prompt = if prompt.send || prompt.text.is_empty() { prompt } else { Prompt { text: prompt.text + " ", ..prompt } };
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookFlow, Phase};

    const MANIFEST: &str = r#"
id = "kill-counter"
name = "Kill Counter"

[clanker]
instructions = "Kills count from the start of the game."
words = ["Duriel"]

[[clanker.tools]]
name = "kills"
description = "Monsters killed in this game."
parameters.monster = { type = "string", description = "Only this kind", optional = true }

[[clanker.tools]]
name = "set_goal"
description = "Sets how many kills the player wants."
writes = true
online = true
parameters.count = { type = "integer", minimum = 1 }

[[clanker.prompts]]
id = "coach"
title = "Farming coach"
instructions = "Praise {mood} progress."
text = "How am I doing at {place}?"
inventory = true
hotkey = "Ctrl+F9"
"#;

    fn with_counter() -> Extensions {
        let e = Extensions::default();
        assert!(e.declare(vec![Manifest { mod_id: "kill-counter".into(), name: "Kill Counter".into(), toml: MANIFEST.into() }]).is_empty());
        e
    }

    #[test]
    fn a_manifest_offers_tools_prompts_and_names() {
        // The section is no obstacle for the shared manifest reader.
        assert_eq!(d2_mod::ModManifest::parse_toml(MANIFEST).unwrap().id, "kill-counter");
        let e = with_counter();
        let tools = e.tools();
        assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["kill_counter_kills", "kill_counter_set_goal"]);
        assert_eq!(tools[0].tool.schema["required"], json!([]));
        assert_eq!(tools[1].tool.schema["required"], json!(["count"]));
        assert_eq!(tools[1].tool.schema["properties"]["count"], json!({ "type": "integer", "minimum": 1 }));
        let prompt = e.prompt("kill-counter", "coach").unwrap();
        assert!(prompt.send && prompt.chat && prompt.inventory && !prompt.screen && prompt.hotkey == Combo::parse("Ctrl+F9"));
        assert!(e.instructions().contains("# Kill Counter\nKills count"));
        assert_eq!(e.words().1.likely, ["Duriel"]);
        let revision = e.revision();
        e.declare(Vec::new());
        assert!(e.tools().is_empty() && e.prompts().is_empty() && e.revision() > revision, "a mod that is switched off offers nothing");
    }

    #[test]
    fn mistakes_in_a_manifest_are_named() {
        for (old, new, reason) in [
            ("description = \"Monsters killed in this game.\"", "", "tools[0] description is missing"),
            ("writes = true", "write = true", "tools[1] write is not known"),
            ("type = \"integer\"", "type = \"int\"", "parameters.count needs a type"),
            ("name = \"set_goal\"", "name = \"kills\"", "is used twice"),
            ("name = \"set_goal\"", "name = \"set goal\"", "may have only letters"),
            ("hotkey = \"Ctrl+F9\"", "hotkey = \"Ctrl+\"", "is no key"),
            ("title = \"Farming coach\"", "", "prompts[0] title is missing"),
        ] {
            assert!(MANIFEST.contains(old), "{old}");
            let error = parse("kill-counter", "", &MANIFEST.replacen(old, new, 1)).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
        assert!(parse("plain", "", "id = \"plain\"").unwrap().is_none());
    }

    #[test]
    fn a_hook_carries_out_a_declared_tool() {
        let (e, hooks) = (with_counter(), HookRegistry::new());
        let call = |name: &str, arguments: Value, private| e.call(&hooks, name, &arguments, Origin { game: u64::from(private), session: 0 }, u64::from(private));
        assert!(call("kill_counter_kills", json!({}), true).unwrap_err().contains("does not listen"));
        hooks.register_json("mod:kill-counter.clanker", "kill-counter", Phase::Replace, 0, |v: &mut Value| {
            match v["tool"].as_str() {
                Some("kills") => v["result"] = json!({ "kills": 7, "of": v["arguments"]["monster"].clone() }),
                _ => v["error"] = json!("not now"),
            }
            HookFlow::Continue
        });
        assert_eq!(call("kill_counter_kills", json!({ "monster": "Fallen" }), true).unwrap(), json!({ "kills": 7, "of": "Fallen" }));
        assert!(call("kill_counter_kills", json!({}), false).unwrap_err().contains("private local game"));
        for now in [NO_GAME, 8] {
            assert!(e.call(&hooks, "kill_counter_kills", &json!({}), Origin { game: 7, session: 0 }, now).unwrap_err().contains("has ended"));
        }
        assert_eq!(call("kill_counter_set_goal", json!({ "count": 3 }), false).unwrap_err(), "not now");
        assert_eq!(call("kill_counter_set_goal", json!({}), false).unwrap_err(), "'count' is missing");
        assert!(call("kill_counter_set_goal", json!({ "count": "3" }), false).unwrap_err().contains("type integer"));
        assert!(call("kill_counter_set_goal", json!({ "count": 3, "x": 1 }), false).unwrap_err().contains("no argument 'x'"));
        assert!(call("format_disk", json!({}), true).unwrap_err().contains("no tool"));
    }

    #[test]
    fn places_in_a_text_take_their_values() {
        let values = HashMap::from([("item".to_string(), "Shako {x}".to_string())]);
        assert_eq!(filled("About {item}: { a } {", &values), ("About Shako {x}: { a } {".into(), true));
        assert_eq!(filled("Farm {place} now", &values), ("Farm  now".into(), false));
    }
}
