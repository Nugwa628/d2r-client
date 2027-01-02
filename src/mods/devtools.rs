//! DevTools: commands for testing in a game this client hosts.
//!
//! The commands travel on the mod's own channel of the mod protocol. The Wasm module `mods/devtools/server.wasm` runs in
//! the game server, which decides what commands exist and who may use them. This native plugin asks for that list when
//! a game starts and offers it to the chat line, to other mods and, as tools, to Clanker. Without the mod, or in
//! somebody else's game, nothing of it exists.

pub mod link;
pub mod stdio;
pub mod tools;
pub mod typed;

use d2_mod::{ModContext, ModError, ModManifest, ModPlugin, ModResult, PluginMetadata};

use link::link;

pub const MOD_ID: &str = "devtools";
pub const VERSION: &str = "0.1.0";
pub const BUNDLED_MANIFEST_TOML: &str = include_str!("../../mods/devtools/mod.toml");
const SERVER_MODULE: &[u8] = include_bytes!("../../mods/devtools/server.wasm");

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
        source_label: "Bundled (mods/devtools)".to_owned(),
        layer_summary: "native plugin, wasm:server.wasm".to_owned(),
    })
}

/// The server's copy of the mod follows the switch.
pub(super) fn install_server_part(mods: &std::path::Path, on: bool) -> Result<(), String> {
    crate::mods::files::install_server_part(mods, MOD_ID, BUNDLED_MANIFEST_TOML, SERVER_MODULE, &[], on)
}

#[derive(Default)]
pub struct DevToolsPlugin;

impl DevToolsPlugin {
    fn install(on: bool) -> ModResult<()> {
        crate::mods::startup_dir().map_or(Ok(()), |dir| install_server_part(&dir, on)).map_err(ModError::Plugin)
    }
}

impl ModPlugin for DevToolsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, "DevTools", VERSION)
    }

    fn on_enable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        Self::install(true)?;
        link().set_enabled(true);
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        link().set_enabled(false);
        // The switch works even when somebody else's file stays there.
        if let Err(error) = Self::install(false) {
            crate::mods::record_startup_warning(format!("DevTools: {error} Until then the game server can still load it."));
        }
        Ok(())
    }

    fn on_net_message(&mut self, _ctx: &mut ModContext, _sender: u32, _channel: u16, payload: &[u8]) -> ModResult<()> {
        link().receive(payload).map_err(ModError::Plugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_asks_for_the_right_to_run_commands() {
        let manifest = bundled_manifest().unwrap();
        assert_eq!((manifest.id.as_str(), manifest.version.as_str(), manifest.enabled, manifest.required), (MOD_ID, VERSION, false, false));
        let table: toml::Table = BUNDLED_MANIFEST_TOML.parse().unwrap();
        assert_eq!(table["permissions"].as_array().unwrap()[0].as_str(), Some("world.command"));
        assert!(bundled_display_meta(MOD_ID).is_some() && bundled_display_meta("other").is_none());
    }
}
