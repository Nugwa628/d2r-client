//! Commands of mods that the player starts with a key.
//!
//! A mod lists them in its `mod.toml`:
//!
//! ```toml
//! [[hotkeys]]
//! id = "reset"
//! title = "Reset the count"
//! key = "Ctrl+F10"
//! ```
//!
//! The Controls page of the options shows them below the game's commands, and [`d2r_ui::bindings::mod_keys`] decides
//! which command a contested key belongs to. A key press and its release go to the mod's hook
//! `mod:<mod id>.hotkey` as `{"hotkey": "reset", "pressed": true}`. A command with `on_item = true` works on the item
//! under the cursor, whose unit id the press has as `item`. Prompts for Clanker with a hotkey are listed as
//! commands of their mod too.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use d2_mod::{HookReceipt, HookRegistry};
use d2r_ui::bindings::mod_keys::{self, Combo, ModCommand, Slot};
use serde_json::{Value, json};

use super::clanker::{self, extensions::{Manifest, extensions}};
use super::section::{SHORT_LIMIT, Section};

const LIMIT: usize = 32;
/// Before the id of a Clanker prompt. No other command id can have a slash.
const TALK: &str = "talk/";

/// What a command does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'c> {
    /// Opens or closes Clanker's window.
    Clanker,
    /// Clanker listens while the key is held.
    Voice,
    /// Opens or closes the editor.
    Editor,
    /// Opens the item under the cursor in the editor.
    EditItem,
    /// Starts a talk with this prompt of the mod.
    Talk(&'c str),
    /// The mod itself is told.
    Hook,
}

impl Target<'_> {
    /// The mod behind it can carry it out now.
    pub fn ready(self) -> bool {
        match self {
            Self::Clanker | Self::Voice | Self::Talk(_) => clanker::chat::chat().enabled(),
            Self::Editor => super::theorycrafter::hub::hub().enabled(),
            Self::EditItem => super::theorycrafter::hub::hub().hosted().is_some(),
            Self::Hook => true,
        }
    }
}

pub fn target(command: &ModCommand) -> Target<'_> {
    match (command.mod_id.as_str(), command.id.as_str()) {
        (clanker::MOD_ID, "open") => Target::Clanker,
        (clanker::MOD_ID, "talk") => Target::Voice,
        (super::theorycrafter::MOD_ID, "open") => Target::Editor,
        (super::theorycrafter::MOD_ID, "edit-item") => Target::EditItem,
        (_, id) => id.strip_prefix(TALK).map_or(Target::Hook, Target::Talk),
    }
}

/// Reads the `[[hotkeys]]` of a manifest.
pub fn parse(mod_id: &str, mod_name: &str, manifest: &str) -> Result<Vec<ModCommand>, String> {
    let manifest: Value = toml::from_str(manifest).map_err(|e| e.to_string())?;
    let mut all = Section::of(String::new(), &manifest)?;
    let mut out: Vec<ModCommand> = Vec::new();
    for (i, v) in all.list("hotkeys", LIMIT)?.iter().enumerate() {
        let mut s = Section::of(format!("hotkeys[{i}]"), v)?;
        let on_item = s.flag("on_item", false)?;
        // It opens the item under the cursor, so it can do nothing without one.
        if (mod_id, v["id"].as_str()) == (super::theorycrafter::MOD_ID, Some("edit-item")) && !on_item {
            return Err(s.wrong("on_item", "must be true for edit-item"));
        }
        let command = ModCommand {
            on_item,
            mod_id: mod_id.into(),
            mod_name: mod_name.into(),
            id: s.name("id")?,
            title: s.needed("title", 60)?,
            help: s.text("description", SHORT_LIMIT)?,
            default: s.combo("key", on_item)?,
        };
        s.end()?;
        if out.iter().any(|c| c.id == command.id) {
            return Err(format!("hotkeys[{i}] id {} is used twice", command.id));
        }
        out.push(command);
    }
    Ok(out)
}

/// The commands of all mods that are switched on, in load order, and the mods whose list is wrong with the reason.
/// Call it after Clanker got the same manifests.
pub fn commands(manifests: &[Manifest]) -> (Vec<ModCommand>, Vec<(String, String)>) {
    let clanker_on = manifests.iter().any(|m| m.mod_id == clanker::MOD_ID);
    let prompts = if clanker_on { extensions().prompts() } else { Vec::new() };
    let (mut out, mut wrong) = (Vec::new(), Vec::new());
    for m in manifests {
        match parse(&m.mod_id, &m.name, &m.toml) {
            Ok(commands) => out.extend(commands),
            Err(e) => wrong.push((m.mod_id.clone(), e)),
        }
        for prompt in prompts.iter().filter(|p| p.0 == m.mod_id).flat_map(|p| &p.2).filter(|p| p.hotkey.is_some()) {
            out.push(ModCommand {
                mod_id: m.mod_id.clone(),
                mod_name: m.name.clone(),
                id: format!("{TALK}{}", prompt.id),
                title: prompt.title.clone(),
                help: prompt.description.clone(),
                default: prompt.hotkey,
                on_item: false,
            });
        }
    }
    (out, wrong)
}

/// The hook that gets the key presses of a mod.
pub fn hook(mod_id: &str) -> String {
    format!("mod:{}.hotkey", mod_id.replace('.', "-"))
}

/// Keep the callbacks actually reached, including a cancelling or failing callback.
pub fn press(hooks: &HookRegistry, command: &ModCommand, item: Option<u32>) -> Result<HookReceipt, String> {
    let hook = hook(&command.mod_id);
    let mut payload = json!({ "hotkey": command.id, "pressed": true });
    if let Some(item) = item {
        payload["item"] = item.into();
    }
    let (report, receipt) = hooks.dispatch_json_with_receipt(&hook, &mut payload);
    super::record_dispatch_errors(&report);
    if report.invoked == 0 && report.errors.is_empty() {
        return Err(format!("the mod {} does not listen to its hook {hook}", command.mod_id));
    }
    Ok(receipt)
}

/// An empty or expired receipt has no recipient. Never broadcast a fallback release.
pub fn release(hooks: &HookRegistry, command: &ModCommand, receipt: &HookReceipt) {
    let mut payload = json!({ "hotkey": command.id, "pressed": false });
    super::record_dispatch_errors(&hooks.dispatch_json_to(receipt, &mut payload));
}

static LABELS: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

fn labels() -> MutexGuard<'static, BTreeMap<(String, String), String>> {
    LABELS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the names of the keys that work now for the windows of mods.
pub fn publish(commands: &[ModCommand], slots: &[[Slot; 2]], strings: &dyn Fn(&str) -> Option<String>) {
    *labels() = commands.iter().zip(slots).filter_map(|(c, pair)| {
        let key: Combo = pair.iter().find(|s| s.works())?.key?;
        Some(((c.mod_id.clone(), c.id.clone()), key.label(strings)))
    }).collect();
}

/// The name of the key that starts a command now.
pub fn label(mod_id: &str, id: &str) -> Option<String> {
    labels().get(&(mod_id.to_string(), id.to_string())).cloned()
}

/// The name of the key that starts a talk now.
pub fn talk_label(mod_id: &str, prompt: &str) -> Option<String> {
    label(mod_id, &format!("{TALK}{prompt}"))
}

/// What to tell the player about commands whose only keys are taken by others.
pub fn waiting(commands: &[ModCommand], slots: &[[Slot; 2]], game: &dyn Fn(d2r_ui::bindings::Input) -> String) -> Vec<String> {
    commands.iter().zip(slots).filter(|(_, pair)| !pair.iter().any(Slot::works)).filter_map(|(c, pair)| {
        let (key, holder) = pair.iter().find_map(|s| Some((s.key?, s.waits_for?)))?;
        let holder = match holder {
            mod_keys::Holder::Game(input) => game(input),
            mod_keys::Holder::Mod(i) => format!("{}: {}", commands[i].mod_name, commands[i].title),
        };
        Some(format!("{}: {} has no key. {} is used by {holder}. See Options > Controls.", c.mod_name, c.title, key.text()))
    }).collect()
}

/// Tests that install commands hold this: the list belongs to the whole program.
#[cfg(test)]
pub(crate) static INSTALLING: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookFlow, Phase};
    use d2r_ui::bindings::{Input, mod_keys::ModKeys};
    use std::sync::Arc;

    const MANIFEST: &str = r#"
id = "kill-counter"
name = "Kill Counter"

[[hotkeys]]
id = "reset"
title = "Reset the count"
description = "Starts at zero"
key = "Ctrl+F10"

[[hotkeys]]
id = "show"
title = "Show the count"
"#;

    #[test]
    fn a_manifest_lists_commands_with_and_without_a_key() {
        // The list is no obstacle for the shared manifest reader.
        assert_eq!(d2_mod::ModManifest::parse_toml(MANIFEST).unwrap().id, "kill-counter");
        let commands = parse("kill-counter", "Kill Counter", MANIFEST).unwrap();
        assert_eq!(commands.iter().map(|c| (c.id.as_str(), c.default)).collect::<Vec<_>>(), [("reset", Combo::parse("Ctrl+F10")), ("show", None)]);
        assert!(commands.iter().all(|c| target(c) == Target::Hook));
        let on_item = MANIFEST.replace("key = \"Ctrl+F10\"", "key = \"Ctrl+Mouse2\"\non_item = true");
        let commands = parse("kill-counter", "", &on_item).unwrap();
        assert_eq!((commands[0].on_item, commands[0].default), (true, Combo::parse("Ctrl+Mouse2")));
        assert!(parse("plain", "", "id = \"plain\"").unwrap().is_empty());
        for (old, new, reason) in [
            ("key = \"Ctrl+F10\"", "key = \"Ctrl+\"", "hotkeys[0] key is no key"),
            ("key = \"Ctrl+F10\"", "key = \"Escape\"", "is no key"),
            ("key = \"Ctrl+F10\"", "key = \"Ctrl+Mouse2\"", "needs on_item = true"),
            ("key = \"Ctrl+F10\"", "keys = \"F10\"", "hotkeys[0] keys is not known"),
            ("id = \"show\"", "id = \"reset\"", "is used twice"),
            ("id = \"show\"", "id = \"talk/x\"", "may have only letters"),
            ("title = \"Show the count\"", "", "hotkeys[1] title is missing"),
        ] {
            assert!(MANIFEST.contains(old), "{old}");
            let error = parse("kill-counter", "", &MANIFEST.replacen(old, new, 1)).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn the_bundled_mods_have_their_commands() {
        let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        let all: Vec<ModCommand> = [(clanker::MOD_ID, clanker::BUNDLED_MANIFEST_TOML), (super::super::theorycrafter::MOD_ID, super::super::theorycrafter::BUNDLED_MANIFEST_TOML)]
            .into_iter().flat_map(|(id, toml)| parse(id, id, toml).unwrap()).collect();
        assert_eq!(all.iter().map(target).collect::<Vec<_>>(), [Target::Clanker, Target::Voice, Target::Editor, Target::EditItem]);
        let careless = super::super::theorycrafter::BUNDLED_MANIFEST_TOML.replace("on_item = true", "").replace("Mouse2", "F10");
        assert!(parse(super::super::theorycrafter::MOD_ID, "", &careless).unwrap_err().contains("on_item must be true"));
        assert!(all.iter().all(|c| !target(c).ready()), "both mods are off");
        // None of them takes a key that the game or another one of them uses by default.
        let game: Vec<Input> = crate::ui::skill_keys::client_defaults().slots.iter().flatten().flatten().copied().collect();
        let slots = ModKeys::default().resolve(&all, &game);
        assert!(slots.iter().all(|pair| pair[0].works()), "{slots:?}");
    }

    #[test]
    fn a_mod_hears_of_its_keys_and_a_silent_one_is_named() {
        let hooks = HookRegistry::new();
        let command = parse("kill.counter", "", MANIFEST).unwrap().remove(0);
        assert!(press(&hooks, &command, None).unwrap_err().contains("mod:kill-counter.hotkey"));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = heard.clone();
        hooks.register_json("mod:kill-counter.hotkey", "kill.counter", Phase::Replace, 0, move |v: &mut Value| {
            log.lock().unwrap().push(v.to_string());
            HookFlow::Continue
        });
        let receipt = press(&hooks, &command, Some(7)).unwrap();
        release(&hooks, &command, &receipt);
        assert_eq!(*heard.lock().unwrap(), [r#"{"hotkey":"reset","item":7,"pressed":true}"#, r#"{"hotkey":"reset","pressed":false}"#]);
    }

    #[test]
    fn a_listener_reporting_an_error_still_gets_its_release() {
        let hooks = HookRegistry::new();
        let command = parse("error-observer", "", MANIFEST).unwrap().remove(0);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = heard.clone();
        let handle = hooks.register_serialized(hook(&command.mod_id), "error-observer", Phase::Replace, 0, move |bytes| {
            let value: Value = serde_json::from_slice(bytes).unwrap();
            log.lock().unwrap().push(value["pressed"].as_bool().unwrap());
            Err("test callback error".to_owned())
        });
        let receipt = press(&hooks, &command, None).unwrap();
        assert_eq!(receipt.handles(), &[handle]);
        release(&hooks, &command, &receipt);
        assert_eq!(*heard.lock().unwrap(), [true, false]);
    }

    #[test]
    fn switching_mods_moves_a_contested_key_only_when_it_is_free() {
        let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        let store = Arc::new(std::sync::RwLock::new(d2r_ui::options::store::Store::memory()));
        let mut options = d2r_ui::options::Options::new(store.clone());
        let manifest = |id: &str| Manifest { mod_id: id.into(), name: id.into(), toml: MANIFEST.into() };
        // The mod that Ctrl+F10 starts after these are switched on.
        let mut starts = |on: &[&str]| {
            let (commands, wrong) = commands(&on.iter().map(|id| manifest(id)).collect::<Vec<_>>());
            assert!(wrong.is_empty());
            mod_keys::install(&store, commands).unwrap();
            let (commands, slots) = options.mod_keys();
            mod_keys::pressed(&slots, Combo::parse("Ctrl+F10").unwrap()).map(|i| commands[i].mod_id.clone())
        };
        assert_eq!(starts(&["old"]).as_deref(), Some("old"));
        assert_eq!(starts(&["new", "old"]).as_deref(), Some("old"), "the new mod waits, whatever the load order");
        assert_eq!(starts(&["new"]).as_deref(), Some("new"));
        assert_eq!(starts(&["old", "new"]).as_deref(), Some("new"), "the old mod comes back and waits");
        assert_eq!(starts(&["old"]).as_deref(), Some("old"));
        assert_eq!(starts(&[]), None);
    }

    #[test]
    fn the_player_is_told_who_has_the_key() {
        let mut commands = parse("kill-counter", "Kill Counter", MANIFEST).unwrap();
        commands.extend(parse("other", "Other", &MANIFEST.replace("Reset the count", "Roll")).unwrap());
        let mut keys = ModKeys::default();
        keys.settle(&commands);
        let told = |game: &[Input]| waiting(&commands, &keys.resolve(&commands, game), &|_| "Skill 1".into());
        let end = "See Options > Controls.";
        assert_eq!(told(&[]), [format!("Other: Roll has no key. Ctrl+F10 is used by Kill Counter: Reset the count. {end}")]);
        assert_eq!(told(&[Input::Key(0x79)])[0], format!("Kill Counter: Reset the count has no key. Ctrl+F10 is used by Skill 1. {end}"));
    }
}
