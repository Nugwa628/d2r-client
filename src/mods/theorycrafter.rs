//! Theorycrafter: an item and hero editor, damage numbers and log, and game tools for Clanker.
//!
//! The mod has two parts. This native plugin holds the tables, the tools and the shared state; the window draws
//! them (`presentation/window/theorycrafter.rs`) and the local game worker carries them out. The Wasm module
//! `mods/theorycrafter/server.wasm` runs in the local game server and reports the hits it has applied.
//!
//! Nothing works outside a private local game: see [`hub::Hosted`].

pub mod affixes;
pub mod build;
pub mod calc;
pub mod damage;
pub mod data;
pub mod describe;
pub mod draft;
pub mod edits;
pub mod hub;
pub mod kb;
pub mod panel;
pub mod settings;
pub mod tools;
pub mod view;
pub mod words;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use d2_mod::{ModContext, ModError, ModManifest, ModPlugin, ModResult, PluginMetadata};

use crate::mods::clanker::extensions::{Extension, Runner, Tool, extensions};
pub use crate::mods::files::digest;
use crate::mods::files::write_file;
use hub::hub;

pub const MOD_ID: &str = "theorycrafter";
pub const VERSION: &str = "0.1.0";
pub const BUNDLED_MANIFEST_TOML: &str = include_str!("../../mods/theorycrafter/mod.toml");
const SERVER_MODULE: &[u8] = include_bytes!("../../mods/theorycrafter/server.wasm");

/// The manifest for registration without a mod directory. The server module is not for the client.
pub fn bundled_manifest() -> ModResult<ModManifest> {
    let mut manifest = ModManifest::parse_toml(BUNDLED_MANIFEST_TOML)?;
    manifest.wasm_module = None;
    Ok(manifest)
}

/// What the Mods panel shows while the mod has no directory of its own.
pub fn bundled_display_meta(id: &str) -> Option<super::ragdoll_physics::BundledModDisplayMeta> {
    let manifest = (id == MOD_ID).then(|| ModManifest::parse_toml(BUNDLED_MANIFEST_TOML).ok())??;
    Some(super::ragdoll_physics::BundledModDisplayMeta {
        author: "5andr0".to_owned(),
        description: manifest.description,
        source_label: "Bundled (mods/theorycrafter)".to_owned(),
        layer_summary: "native plugin, wasm:server.wasm".to_owned(),
    })
}

#[derive(Default)]
pub struct TheorycrafterPlugin;

impl ModPlugin for TheorycrafterPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, "Theorycrafter", VERSION)
    }

    fn on_enable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        if let Some(dir) = crate::mods::startup_dir() {
            install_server_part(&dir, true).map_err(ModError::Plugin)?;
        }
        hub().set_enabled(true);
        extensions().register(MOD_ID, extension(hub()));
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        hub().set_enabled(false);
        extensions().remove(MOD_ID);
        if let Some(dir) = crate::mods::startup_dir() {
            // The mod is off either way. Only the server could still load what is not ours.
            if let Err(error) = install_server_part(&dir, false) {
                crate::mods::record_startup_warning(format!("Theorycrafter: {error} Until then the game server can still load it."));
            }
        }
        Ok(())
    }
}

/// What the mod gives Clanker. Its prompts are in the manifest.
fn extension(hub: &'static hub::Hub) -> Extension {
    let tools = tools::TOOLS.iter().map(|t| Tool {
        name: t.name.into(),
        description: t.description.into(),
        schema: t.schema(),
        writes: t.writes,
        // The tables can be read anywhere. What needs the hero says so itself.
        online: !t.writes,
        run: Runner::Native(Arc::new(|arguments, asked| tools::call(&hub.numbered(asked.game), t.name, arguments))),
    });
    Extension {
        title: "Theorycrafter".into(),
        instructions: tools::INSTRUCTIONS.into(),
        tools: tools.collect(),
        prompts: Vec::new(),
        words: Some(Arc::new(|| words::words(hub))),
    }
}

/// The server has no Clanker, so its copy of the mod does not ask for one.
pub(super) fn install_server_part(mods: &Path, on: bool) -> Result<(), String> {
    let manifest = BUNDLED_MANIFEST_TOML.replace("dependencies = [\"clanker\"]", "dependencies = []");
    crate::mods::files::install_server_part(mods, MOD_ID, &manifest, SERVER_MODULE, &[BUNDLED_MANIFEST_TOML.as_bytes()], on)
}

/// A build name that is safe as a file name.
pub fn build_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    let fits = !name.is_empty() && name.chars().count() <= 40 && name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '+'));
    // Windows opens devices by these names, whatever the extension is.
    let device = ["con", "prn", "aux", "nul"].contains(&name.to_ascii_lowercase().as_str())
        || (name.len() == 4 && ["com", "lpt"].iter().any(|d| name.to_ascii_lowercase().starts_with(d)) && name.ends_with(|c: char| c.is_ascii_digit()));
    if fits && !device { Ok(name.to_string()) } else { Err("a build name is 1 to 40 letters, digits, spaces, - _ or +".into()) }
}

/// Stored builds of one character, as copies of its save.
pub struct BuildFiles(PathBuf);

impl BuildFiles {
    pub fn of(character: &str) -> Result<Self, String> {
        Ok(Self(settings::directory().ok_or("no settings directory")?.join("builds").join(build_name(character)?.to_lowercase())))
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".d2s")?.to_string()))
            .collect();
        names.sort();
        names
    }
}

impl edits::Builds for BuildFiles {
    fn store(&self, name: &str, save: &[u8]) -> Result<(), String> {
        write_file(&self.0.join(format!("{}.d2s", build_name(name)?)), save)
    }

    fn load(&self, name: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.0.join(format!("{}.d2s", build_name(name)?))).map_err(|_| format!("there is no build '{name}'"))
    }
}

pub fn builds_of(character: &str) -> Vec<String> {
    BuildFiles::of(character).map(|b| b.names()).unwrap_or_default()
}

/// Builds as they will be once the edited save is written. Until then no file changes, so that a failure can be tried
/// again.
struct NewBuilds {
    files: BuildFiles,
    /// By the lower case name: Windows has one file for both.
    new: std::cell::RefCell<std::collections::BTreeMap<String, (String, Vec<u8>)>>,
}

impl edits::Builds for NewBuilds {
    fn store(&self, name: &str, save: &[u8]) -> Result<(), String> {
        let name = build_name(name)?;
        self.new.borrow_mut().insert(name.to_lowercase(), (name, save.to_vec()));
        Ok(())
    }

    fn load(&self, name: &str) -> Result<Vec<u8>, String> {
        let new = self.new.borrow().get(&build_name(name)?.to_lowercase()).map(|b| b.1.clone());
        new.map_or_else(|| self.files.load(name), Ok)
    }
}

/// Applies the queued edits of a hero to its save image. `None` when nothing waits for it.
pub fn edited_save(hero: &hub::Hosted, save: &[u8]) -> Option<Result<Applied, String>> {
    let hub = hub();
    if !hub.enabled() {
        return None;
    }
    let (queued, others) = hub.edits_for(hero);
    if others > 0 {
        let text = format!("{others} waiting changes for {} were not applied: they may be for an earlier hero of this name or an older save. The editor asks you about each.", hero.character);
        super::clanker::chat::chat().line(super::clanker::chat::Speaker::Problem, text);
    }
    if queued.is_empty() {
        return None;
    }
    let files = BuildFiles::of(&hero.character);
    Some(files.and_then(|files| Applied::of(hub, files, &*data::Data::for_edition(hero.edition)?, save, queued)))
}

/// An edited save that is not written yet.
pub struct Applied {
    pub bytes: Vec<u8>,
    outcomes: Vec<edits::Outcome>,
    queued: Vec<hub::Queued>,
    builds: NewBuilds,
    hub: &'static hub::Hub,
}

impl Applied {
    fn of(hub: &'static hub::Hub, files: BuildFiles, data: &data::Data, save: &[u8], queued: Vec<hub::Queued>) -> Result<Self, String> {
        let builds = NewBuilds { files, new: Default::default() };
        let wanted: Vec<_> = queued.iter().map(|q| q.edit.clone()).collect();
        let (bytes, outcomes) = edits::apply(data, save, &wanted, &builds)?;
        Ok(Self { bytes, outcomes, queued, builds, hub })
    }

    /// Call once the save is written: the edits leave the queue, and the new builds are kept.
    pub fn done(mut self) {
        for (name, save) in self.builds.new.take().into_values() {
            if let Err(e) = edits::Builds::store(&self.builds.files, &name, &save) {
                self.outcomes.push(edits::Outcome { ok: false, text: format!("The build '{name}' was not stored: {e}") });
            }
        }
        self.hub.applied(&self.queued, &self.outcomes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::files::{WRITTEN_FILES, record_text};
    use edits::Builds;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("theorycrafter-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_server_part_follows_the_switch() {
        let manifest = bundled_manifest().unwrap();
        assert_eq!((manifest.id.as_str(), manifest.version.as_str(), manifest.enabled), (MOD_ID, VERSION, false));
        let mods = temp("mods");
        install_server_part(&mods, false).unwrap();
        assert!(!mods.exists(), "a mod that was never on leaves no files");
        for on in [true, false, true] {
            install_server_part(&mods, on).unwrap();
            let text = std::fs::read_to_string(mods.join(MOD_ID).join("mod.toml")).unwrap();
            let manifest = ModManifest::parse_toml(&text).unwrap();
            assert!(manifest.enabled == on && manifest.dependencies.is_empty(), "the server has no Clanker");
        }
        assert_eq!(std::fs::read(mods.join(MOD_ID).join("server.wasm")).unwrap(), SERVER_MODULE);
        std::fs::remove_dir_all(mods).unwrap();
    }

    #[test]
    fn files_of_others_in_the_server_part_stay() {
        for (name, other) in [("mod.toml", "server.wasm"), ("server.wasm", "mod.toml")] {
            let mods = temp(&format!("foreign-{}", name.replace('.', "-")));
            let dir = mods.join(MOD_ID);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(name), b"my own").unwrap();
            for on in [true, false] {
                let error = install_server_part(&mods, on).unwrap_err();
                assert!(error.contains(name), "{error}");
                assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"my own");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{other} is not written alone");
            }
            // The player edits a file that the client wrote.
            std::fs::remove_file(dir.join(name)).unwrap();
            install_server_part(&mods, true).unwrap();
            std::fs::write(dir.join(name), b"edited").unwrap();
            assert!(install_server_part(&mods, false).is_err());
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"edited");
            std::fs::remove_dir_all(mods).unwrap();
        }
    }

    #[test]
    fn files_of_another_client_version_are_replaced() {
        let mods = temp("older");
        let dir = mods.join(MOD_ID);
        std::fs::create_dir_all(&dir).unwrap();
        let old: [(&str, &[u8]); 2] = [("server.wasm", b"old module"), ("mod.toml", b"old manifest")];
        for (name, bytes) in old {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        std::fs::write(dir.join(WRITTEN_FILES), record_text(&old.map(|o| digest(o.1))).replace('\n', "\r\n")).unwrap();
        install_server_part(&mods, true).unwrap();
        assert_eq!(std::fs::read(dir.join("server.wasm")).unwrap(), SERVER_MODULE);
        // That version replaces them in turn.
        let record = std::fs::read_to_string(dir.join(WRITTEN_FILES)).unwrap();
        for name in ["server.wasm", "mod.toml"] {
            assert!(record.contains(&digest(&std::fs::read(dir.join(name)).unwrap())), "{name}");
        }
        assert!(record.contains(&digest(b"old module")));
        std::fs::remove_dir_all(mods).unwrap();
    }

    #[test]
    fn the_clanker_gets_every_tool_and_prompt() {
        assert_eq!(bundled_manifest().unwrap().dependencies, [crate::mods::clanker::MOD_ID]);
        let all = crate::mods::clanker::extensions::Extensions::default();
        all.register(MOD_ID, extension(hub()));
        let declared = crate::mods::clanker::extensions::Manifest { mod_id: MOD_ID.into(), name: "Theorycrafter".into(), toml: BUNDLED_MANIFEST_TOML.into() };
        assert_eq!(all.declare(vec![declared]), []);
        assert_eq!(all.tools().len(), tools::TOOLS.len());
        assert!(all.tools().iter().all(|t| t.name.len() <= 50));
        for prompt in ["hero-check", "build-plan", "damage", "item"] {
            assert!(all.prompt(MOD_ID, prompt).is_some(), "{prompt}");
        }
    }

    /// Clanker thinks while the hero leaves one game and enters the next, even with the same hero.
    #[test]
    fn what_was_asked_in_one_game_never_reaches_the_next() {
        let hub: &'static hub::Hub = Box::leak(Box::new(hub::Hub::new()));
        let all = crate::mods::clanker::extensions::Extensions::default();
        all.register(MOD_ID, extension(hub));
        let host = |game, character: &str| hub.set_hosted(Some(hub::Hosted { game, character: character.into(), edition: 3, ..Default::default() }));
        let edit = || hub.game().queue(edits::Edit::Hero(serde_json::json!({ "level": 5 }))).unwrap();
        let logs = || {
            let dir = settings::directory().map(|d| d.join("logs"));
            dir.and_then(|d| std::fs::read_dir(d).ok()).map_or(0, |files| files.count())
        };
        let before = logs();
        for next in ["Mira", "Other"] {
            host(1, "Mira");
            edit();
            host(2, next);
            let call = |tool: &str, arguments, asked, now| all.call(d2_mod::global_hooks(), &format!("theorycrafter_{tool}"), &arguments, crate::mods::Origin { game: asked, session: 0 }, now);
            let all_gone = || serde_json::json!({ "cancel_all": true });
            // The second look at the number is that of the hub: the game can end after the first.
            for now in [2, 1] {
                for (tool, arguments) in [
                    ("pending_changes", all_gone()), ("hero_status", serde_json::json!({})),
                    ("damage_report", serde_json::json!({})), ("damage_report", serde_json::json!({ "export": true })),
                    ("damage_report", serde_json::json!({ "export": true, "reset": true })), ("pending_changes", serde_json::json!({})),
                    ("damage_report", serde_json::json!({ "reset": true })),
                ] {
                    let error = call(tool, arguments, 1, now).unwrap_err();
                    assert!(error.contains("has ended"), "{tool}: {error}");
                }
            }
            assert_eq!(hub.queued().len(), 1);
            edit();
            assert_eq!(call("pending_changes", all_gone(), 2, 2).unwrap()["cancelled"], 2);
            hub.set_hosted(None);
        }
        assert_eq!(logs(), before, "no damage log was written");
    }

    #[test]
    fn a_stopped_installation_goes_on_later() {
        for (module, manifest) in [(true, false), (false, true), (false, false)] {
            let mods = temp("stopped");
            install_server_part(&mods, false).unwrap();
            let dir = mods.join(MOD_ID);
            std::fs::create_dir_all(&dir).unwrap();
            // The files of an older client, of which the newer one replaced some after it wrote its record.
            let old: [(&str, &[u8], bool); 2] = [("server.wasm", b"old module", module), ("mod.toml", b"old manifest", manifest)];
            let record = record_text(&[digest(old[0].1), digest(old[1].1), digest(SERVER_MODULE)]);
            std::fs::write(dir.join(WRITTEN_FILES), record).unwrap();
            for (name, bytes, new) in old {
                let on = BUNDLED_MANIFEST_TOML.replace("dependencies = [\"clanker\"]", "dependencies = []").replace("enabled = false", "enabled = true");
                let bytes = if !new { bytes } else if name == "mod.toml" { on.as_bytes() } else { SERVER_MODULE };
                std::fs::write(dir.join(name), bytes).unwrap();
            }
            install_server_part(&mods, false).unwrap();
            let text = std::fs::read_to_string(dir.join("mod.toml")).unwrap();
            assert!(!ModManifest::parse_toml(&text).unwrap().enabled);
            assert_eq!(std::fs::read(dir.join("server.wasm")).unwrap(), SERVER_MODULE);
            std::fs::remove_dir_all(mods).unwrap();
        }
    }

    #[test]
    fn a_new_build_is_kept_only_with_its_save() {
        let dir = temp("new-builds");
        let files = BuildFiles(dir.clone());
        files.store("Fire", b"old").unwrap();
        let hub = waiting_build();
        let edited = || {
            let builds = NewBuilds { files: BuildFiles(dir.clone()), new: Default::default() };
            builds.store("fire", b"new").unwrap();
            assert_eq!(builds.load("FIRE").unwrap(), b"new", "a later edit loads the new one");
            Applied { bytes: Vec::new(), outcomes: Vec::new(), queued: hub.queued(), builds, hub }
        };
        // The save could not be written.
        drop(edited());
        assert_eq!((files.load("Fire").unwrap(), hub.queued().len()), (b"old".to_vec(), 1));
        edited().done();
        assert!(hub.queued().is_empty() && files.load("Fire").unwrap() == b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn waiting_build() -> &'static hub::Hub {
        let hub: &'static hub::Hub = Box::leak(Box::new(hub::Hub::new()));
        hub.set_hosted(Some(hub::Hosted { game: 1, character: "Mira".into(), ..Default::default() }));
        hub.game().queue(edits::Edit::SaveBuild("fire".into())).unwrap();
        hub
    }

    /// The save has its changes by then, so they must not come a second time.
    #[test]
    fn a_build_that_cannot_be_written_is_reported_and_not_tried_again() {
        use crate::mods::clanker::chat::{Speaker, chat};
        let _one = crate::mods::hotkeys::INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        chat().set_enabled(true);
        let dir = temp("no-builds");
        std::fs::create_dir_all(&dir).unwrap();
        // A file where the directory of the builds would be.
        let blocked = dir.join("mira");
        std::fs::write(&blocked, b"mine").unwrap();
        let hub = waiting_build();
        let builds = NewBuilds { files: BuildFiles(blocked.clone()), new: Default::default() };
        builds.store("fire", b"new").unwrap();
        Applied { bytes: Vec::new(), outcomes: Vec::new(), queued: hub.queued(), builds, hub }.done();
        let told = chat().lines().iter().any(|l| l.speaker == Speaker::Problem && l.text.contains("The build 'fire' was not stored"));
        chat().set_enabled(false);
        assert!(told && hub.queued().is_empty());
        assert_eq!(std::fs::read(&blocked).unwrap(), b"mine");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn builds_are_files_with_safe_names() {
        for bad in ["", "../x", "a/b", "a\\b", "con", "COM1", "a.b", &"x".repeat(41)] {
            assert!(build_name(bad).is_err(), "{bad}");
        }
        let builds = BuildFiles(temp("builds"));
        assert!(builds.load("Fire Wall").is_err());
        builds.store("Fire Wall", b"one").unwrap();
        builds.store("Blizzard+", b"two").unwrap();
        assert_eq!(builds.names(), ["Blizzard+", "Fire Wall"]);
        assert_eq!(builds.load(" Fire Wall ").unwrap(), b"one");
        std::fs::remove_dir_all(&builds.0).unwrap();
    }
}
