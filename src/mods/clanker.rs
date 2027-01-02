//! Clanker: Codex or Claude Code in the game, by text or voice, with the tools of every mod that offers some.
//!
//! This mod holds the conversation, the speech input and the tool server. It knows nothing about the game by itself:
//! other mods give it tools, instructions, names and prompts (see [`extensions`]). A prompt is a prepared
//! conversation that the player starts with a button or a key, or a mod with [`launch`].

pub mod ai;
pub mod chat;
pub mod extensions;
pub mod mcp;
pub mod names;
pub mod panel;
#[cfg(windows)]
pub mod realtime;
pub mod secret;
pub mod settings;
pub mod speech;
pub mod voice;
pub mod whisper;

use std::collections::HashMap;

use d2_mod::{HookFlow, ModContext, ModManifest, ModPlugin, ModResult, Phase, PluginMetadata};
use serde_json::{Value, json};

use ai::{Ask, clanker};
use chat::{Speaker, Topic, chat};
use extensions::{extensions, filled};

pub const MOD_ID: &str = "clanker";
pub const VERSION: &str = "0.1.0";
pub const BUNDLED_MANIFEST_TOML: &str = include_str!("../../mods/clanker/mod.toml");
/// Mods without native code start a conversation with this hook.
pub const ASK_HOOK: &str = "mod:clanker.ask";

pub fn bundled_manifest() -> ModResult<ModManifest> {
    ModManifest::parse_toml(BUNDLED_MANIFEST_TOML)
}

/// What the Mods panel shows while the mod has no directory of its own.
pub fn bundled_display_meta(id: &str) -> Option<super::ragdoll_physics::BundledModDisplayMeta> {
    let manifest = (id == MOD_ID).then(|| bundled_manifest().ok())??;
    Some(super::ragdoll_physics::BundledModDisplayMeta {
        author: "5andr0".to_owned(),
        description: manifest.description,
        source_label: "Bundled (mods/clanker)".to_owned(),
        layer_summary: "native plugin".to_owned(),
    })
}

#[derive(Default)]
pub struct ClankerPlugin;

impl ModPlugin for ClankerPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, "Clanker", VERSION)
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        chat().set_enabled(true);
        ctx.register_json_hook(ASK_HOOK, Phase::Replace, 0, |v: &mut Value| {
            match asked(v) {
                Ok(()) => v["accepted"] = json!(true),
                Err(e) => v["error"] = json!(e),
            }
            HookFlow::Continue
        });
        let port = chat().settings().external_port;
        if port != 0 && let Err(e) = mcp::external(port) {
            chat().line(Speaker::Problem, format!("The MCP server for other programs is off: {e}"));
        }
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        // First, so that nothing starts any more.
        chat().set_enabled(false);
        clanker().tidy();
        speech::voice().cancel(true);
        speech::voice().renew();
        Ok(())
    }
}

/// A launch from a hook: `{"mod", "prompt", "values"}`.
fn asked(v: &mut Value) -> Result<(), String> {
    if !v.is_object() {
        *v = json!({});
        return Err("the payload must be an object".into());
    }
    let text = |key: &str| v[key].as_str().ok_or_else(|| format!("'{key}' is missing"));
    let values = v["values"].as_object().into_iter().flatten()
        .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string)))
        .collect();
    open_prompt(text("mod")?, text("prompt")?, &values, Launch::Hook)
}

/// Starts a conversation with a mod's prompt and shows it. `values` fill the `{name}` places of its texts.
pub fn launch(mod_id: &str, prompt: &str, values: &HashMap<String, String>) -> Result<(), String> {
    open_prompt(mod_id, prompt, values, Launch::Direct)
}

enum Launch {
    Direct,
    Hook,
}

impl Launch {
    fn sends(self, send: bool, whole: bool, text: &str) -> bool {
        matches!(self, Self::Direct) && send && whole && !text.trim().is_empty()
    }
}

fn open_prompt(mod_id: &str, prompt: &str, values: &HashMap<String, String>, origin: Launch) -> Result<(), String> {
    if !chat().enabled() {
        return Err("the Clanker mod is switched off".into());
    }
    let prompt = extensions().prompt(mod_id, prompt).ok_or_else(|| format!("the mod {mod_id} has no prompt '{prompt}'"))?;
    let (text, whole) = filled(&prompt.text, values);
    let (instructions, _) = filled(&prompt.instructions, values);
    let topic = Topic { title: prompt.title, instructions };
    // Only the window can replace the topic of the input it is showing.
    if matches!(origin, Launch::Hook) {
        return chat().queue_hook(topic, text);
    }
    let sends = origin.sends(prompt.send, whole, &text);
    // An unfinished sentence of an earlier talk does not belong to this one.
    let draft = if sends { String::new() } else { text.clone() };
    let (ticket, _) = chat().begin(Some(topic), Some(draft)).ok_or("the Clanker mod is switched off")?;
    ended();
    if sends {
        clanker().ask_in(ticket, Ask::Text(text));
    }
    Ok(())
}

/// Called by the window before drawing and handling submissions for this frame.
pub fn take_draft() -> Option<String> {
    chat().take_draft(ended)
}

/// The programs and the recording of the last conversation end.
fn ended() {
    clanker().tidy();
    speech::voice().cancel(false);
}

/// Ends the conversation. The next message starts one without a topic.
pub fn new_conversation() {
    chat().begin(None, None);
    ended();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_manifest_names_this_plugin() {
        let m = bundled_manifest().unwrap();
        assert_eq!((m.id.as_str(), m.version.as_str(), m.enabled, m.builtin_plugin.as_deref()), (MOD_ID, VERSION, false, Some(MOD_ID)));
        assert!(m.is_client_only(), "the game server has nothing to do with it");
    }

    #[test]
    fn a_hook_can_only_propose_a_draft() {
        assert!(!Launch::Hook.sends(true, true, "Question"));
        assert!(Launch::Direct.sends(true, true, "Question"));
        assert!(!Launch::Direct.sends(false, true, "Question"));
        assert!(!Launch::Direct.sends(true, false, "Question"));
        assert!(!Launch::Direct.sends(true, true, "  "));
    }

    #[test]
    fn a_launch_from_a_hook_says_what_is_wrong() {
        assert!(asked(&mut json!({ "prompt": "x" })).unwrap_err().contains("'mod'"));
        assert!(asked(&mut json!([])).is_err());
    }
}
