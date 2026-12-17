//! Client side of the `belt-refill` feature package: the per-character opt-in of the server's belt potion refill.
//!
//! The plugin keeps the wanted opt-in per character in a small JSON state file, re-sends it on every world entry, and
//! mirrors the server's `OP_STATUS` replies into [`BeltRefillPlugin::enabled`] for the overlay indicator.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use super::package::PackageId;

use d2_mod::hooks::{InputAction, InputActionPayload};
use d2_mod::net::builtin_wire::belt_refill::{decode_status, encode_request, Request};
use d2_mod::{
    HookFlow, LifecycleWorldEnter, LifecycleWorldLeave, LogLevel, ModContext, ModNetSender, ModNetTarget, ModPlugin,
    ModResult, Phase, PluginMetadata,
};

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "belt-refill";

/// `input.action` name that flips the opt-in (the `[[keybinds]]` id of the package manifest).
pub const ACTION_TOGGLE: &str = "refill-belt";

/// File name of the per-character preference map inside the client config `mods` folder.
pub const STATE_FILE: &str = "belt-refill-state.json";

const MAX_MESSAGES: usize = 16;

/// The default preference file, `<config_root>/mods/belt-refill-state.json`.
pub fn default_state_path() -> Option<PathBuf> {
    d2r_assets::app_paths::config_root().map(|root| root.join("mods").join(STATE_FILE))
}

#[derive(Default)]
struct State {
    state_path: Option<PathBuf>,
    prefs: BTreeMap<String, bool>,
    character: Option<String>,
    // Wanted state while no character is known; transient, never persisted.
    anonymous_wanted: Option<bool>,
    enabled: bool,
    in_world: bool,
    sender: Option<Arc<dyn ModNetSender>>,
    messages: Vec<String>,
    package: PackageId,
}

impl State {
    fn wanted(&self) -> Option<bool> {
        match &self.character {
            Some(name) => self.prefs.get(name).copied(),
            None => self.anonymous_wanted,
        }
    }

    fn push_message(&mut self, message: String) {
        if self.messages.len() == MAX_MESSAGES {
            self.messages.remove(0);
        }
        self.messages.push(message);
    }

    fn store_wanted(&mut self, on: bool) {
        match self.character.clone() {
            Some(name) => {
                self.prefs.insert(name, on);
                self.save();
            }
            None => self.anonymous_wanted = Some(on),
        }
    }

    fn save(&mut self) {
        let Some(path) = &self.state_path else { return };
        if let Err(err) = write_prefs(path, &self.prefs) {
            self.push_message(format!("Belt refill: could not save the preference ({err})"));
        }
    }

    fn clear_session(&mut self) {
        self.enabled = false;
        self.in_world = false;
        self.anonymous_wanted = None;
    }
}

/// Reads the preference map; a missing or corrupt file is an empty map.
fn read_prefs(path: &std::path::Path) -> BTreeMap<String, bool> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_prefs(path: &std::path::Path, prefs: &BTreeMap<String, bool>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Client plugin of the `belt-refill` package; clones share one state, so the manager owns the boxed plugin while the
/// overlay and the character wiring keep a handle.
#[derive(Clone)]
pub struct BeltRefillPlugin {
    state: Arc<Mutex<State>>,
}

impl Default for BeltRefillPlugin {
    fn default() -> Self {
        Self::new(default_state_path())
    }
}

impl BeltRefillPlugin {
    /// Creates the plugin over `state_path` (`None` keeps the preferences in memory only).
    pub fn new(state_path: Option<PathBuf>) -> Self {
        let prefs = state_path.as_deref().map(read_prefs).unwrap_or_default();
        Self {
            state: Arc::new(Mutex::new(State {
                state_path,
                prefs,
                ..State::default()
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the package is enabled under its manifest id.
    pub fn is_enabled(&self) -> bool {
        self.lock().package.is_bound()
    }

    /// Whether the server reports this player as opted in (the overlay indicator).
    pub fn enabled(&self) -> bool {
        self.lock().enabled
    }

    /// The opt-in the current character wants, `None` while it never chose.
    pub fn wanted(&self) -> Option<bool> {
        self.lock().wanted()
    }

    /// Chooses the opt-in for the current character, saves it and tells the server; [`Self::enabled`] follows the reply.
    pub fn set_enabled(&self, on: bool) {
        self.lock().store_wanted(on);
        let delivered = self.send(Request::Set(on));
        let mut state = self.lock();
        let mut message = format!("Belt refill: {}", if on { "on" } else { "off" });
        if !delivered {
            message.push_str(" (not connected, applies on the next world entry)");
        }
        state.push_message(message);
    }

    /// Flips the opt-in and returns the new wanted state; an unset choice flips the server's reported state.
    pub fn toggle(&self) -> bool {
        let on = {
            let state = self.lock();
            !state.wanted().unwrap_or(state.enabled)
        };
        self.set_enabled(on);
        on
    }

    /// Names the current character (`None` or an empty name forgets it); a change inside the world re-sends its choice.
    pub fn set_character(&self, name: Option<&str>) {
        let name = name.filter(|n| !n.is_empty()).map(str::to_owned);
        let resend = {
            let mut state = self.lock();
            if state.character == name {
                return;
            }
            state.character = name;
            state.in_world.then(|| state.wanted()).flatten()
        };
        if let Some(on) = resend {
            self.send(Request::Set(on));
        }
    }

    /// Drains the queued short status messages (toggles, save and connection problems).
    pub fn take_messages(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().messages)
    }

    fn send(&self, request: Request) -> bool {
        let Some(sender) = self.lock().sender.clone() else {
            return false;
        };
        let Some(channel) = sender.channel_for_mod(MOD_ID) else {
            return false;
        };
        sender
            .send_mod_message(ModNetTarget::Server, channel, &encode_request(request))
            .is_ok()
    }

    fn world_enter(&self) {
        let wanted = {
            let mut state = self.lock();
            state.in_world = true;
            state.wanted()
        };
        self.send(Request::Query);
        if let Some(on) = wanted {
            self.send(Request::Set(on));
        }
    }

    fn world_leave(&self) {
        self.lock().clear_session();
    }

    fn input_action(&self, payload: &mut InputActionPayload) {
        if payload.consumed || !self.lock().package.matches(MOD_ID, payload.mod_id.as_deref()) || payload.action != ACTION_TOGGLE {
            return;
        }
        payload.consumed = true;
        if payload.pressed {
            self.toggle();
        }
    }
}

impl ModPlugin for BeltRefillPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, "Belt refill", "0.1.0")
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        {
            let mut state = self.lock();
            state.package.bind(ctx);
            let sender = ctx.net_sender().map(|sender| state.package.sender(MOD_ID, sender));
            state.sender = sender;
        }
        let this = self.clone();
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |_| {
            this.world_enter();
            HookFlow::Continue
        });
        let this = self.clone();
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            this.world_leave();
            HookFlow::Continue
        });
        let this = self.clone();
        ctx.register_hook::<InputAction, _>(Phase::Before, 0, move |payload| {
            this.input_action(payload);
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        let mut state = self.lock();
        state.clear_session();
        state.character = None;
        state.sender = None;
        state.package.unbind();
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        match decode_status(payload) {
            Some(opted_in) => self.lock().enabled = opted_in,
            None => ctx.log(LogLevel::Warn, "ignored an invalid belt-refill frame"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::net::builtin_wire::belt_refill::{encode_status, OP_QUERY, OP_SET, OP_STATUS};
    use d2_mod::{HookRegistry, LifecycleWorldEnterPayload, LifecycleWorldLeavePayload, ModManager};

    const CHANNEL: u16 = 7;

    #[derive(Default)]
    struct Recorder {
        sent: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
    }

    impl Recorder {
        fn take(&self) -> Vec<Vec<u8>> {
            let mut sent = self.sent.lock().unwrap();
            assert!(sent.iter().all(|(target, channel, _)| *target == ModNetTarget::Server && *channel == CHANNEL));
            sent.drain(..).map(|(_, _, frame)| frame).collect()
        }
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.sent.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then_some(CHANNEL)
        }
    }

    struct TempState(PathBuf);

    impl TempState {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("d2r_belt_refill_{}_{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir.join("state").join(STATE_FILE))
        }

        fn path(&self) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent().and_then(|p| p.parent()) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    struct Rig {
        manager: ModManager,
        hooks: Arc<HookRegistry>,
        recorder: Arc<Recorder>,
        plugin: BeltRefillPlugin,
    }

    impl Rig {
        fn new(path: Option<PathBuf>) -> Self {
            let hooks = Arc::new(HookRegistry::new());
            let recorder = Arc::new(Recorder::default());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            manager.set_net_sender(recorder.clone());
            let plugin = BeltRefillPlugin::new(path);
            manager.register_plugin(Box::new(plugin.clone())).unwrap();
            manager.enable_all().unwrap();
            Self { manager, hooks, recorder, plugin }
        }

        fn enter(&self) {
            let mut payload = LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 };
            self.hooks.dispatch::<LifecycleWorldEnter>(&mut payload);
        }

        fn leave(&self) {
            let mut payload = LifecycleWorldLeavePayload { area_id: 1 };
            self.hooks.dispatch::<LifecycleWorldLeave>(&mut payload);
        }

        fn status(&mut self, frame: &[u8]) {
            assert!(self.manager.dispatch_net_message(MOD_ID, 0, CHANNEL, frame).unwrap());
        }

        fn input(&self, mod_id: Option<&str>, action: &str, pressed: bool) -> InputActionPayload {
            let mut payload = InputActionPayload {
                mod_id: mod_id.map(str::to_owned),
                action: action.to_owned(),
                pressed,
                consumed: false,
            };
            self.hooks.dispatch::<InputAction>(&mut payload);
            payload
        }
    }

    #[test]
    fn world_enter_queries_and_status_replies_drive_enabled() {
        let mut rig = Rig::new(None);
        assert!(!rig.plugin.enabled());
        rig.enter();
        assert_eq!(rig.recorder.take(), vec![vec![OP_QUERY]]);

        rig.status(&encode_status(true));
        assert!(rig.plugin.enabled());
        rig.status(&[OP_STATUS, 0]);
        assert!(!rig.plugin.enabled());
        rig.status(&encode_status(true));
        rig.status(&[OP_STATUS, 2]);
        rig.status(&[OP_SET, 1]);
        rig.status(&[]);
        assert!(rig.plugin.enabled(), "malformed frames leave the state alone");
    }

    #[test]
    fn input_action_toggle_matches_only_this_mod_and_the_toggle_action() {
        let rig = Rig::new(None);
        rig.enter();
        rig.recorder.take();

        for (mod_id, action) in [(Some("other-mod"), ACTION_TOGGLE), (None, ACTION_TOGGLE), (Some(MOD_ID), "other")] {
            assert!(!rig.input(mod_id, action, true).consumed, "{mod_id:?} {action}");
        }
        assert!(rig.input(Some(MOD_ID), ACTION_TOGGLE, false).consumed, "a release is swallowed too");
        assert!(rig.recorder.take().is_empty());
        assert_eq!(rig.plugin.wanted(), None);

        assert!(rig.input(Some(MOD_ID), ACTION_TOGGLE, true).consumed);
        assert_eq!(rig.recorder.take(), vec![vec![OP_SET, 1]]);
        assert_eq!(rig.plugin.wanted(), Some(true));
        rig.input(Some(MOD_ID), ACTION_TOGGLE, true);
        assert_eq!(rig.recorder.take(), vec![vec![OP_SET, 0]]);
        assert_eq!(rig.plugin.wanted(), Some(false));
        assert_eq!(rig.plugin.take_messages(), vec!["Belt refill: on", "Belt refill: off"]);
        assert!(rig.plugin.take_messages().is_empty());
    }

    #[test]
    fn an_unset_choice_toggles_from_the_servers_reported_state() {
        let mut rig = Rig::new(None);
        rig.enter();
        rig.status(&encode_status(true));
        rig.recorder.take();
        assert!(!rig.plugin.toggle());
        assert_eq!(rig.recorder.take(), vec![vec![OP_SET, 0]]);
    }

    #[test]
    fn preferences_persist_per_character_and_are_re_sent_on_world_enter() {
        let temp = TempState::new("persist");
        {
            let rig = Rig::new(temp.path());
            rig.plugin.set_character(Some("Alice"));
            rig.enter();
            rig.plugin.toggle();
            rig.leave();
            rig.plugin.set_character(Some("Bob"));
            assert_eq!(rig.plugin.wanted(), None, "Bob never chose");
            rig.plugin.set_enabled(true);
            rig.plugin.set_enabled(false);
        }
        assert!(temp.0.is_file());

        let rig = Rig::new(temp.path());
        rig.plugin.set_character(Some("Alice"));
        assert_eq!(rig.plugin.wanted(), Some(true));
        rig.enter();
        assert_eq!(rig.recorder.take(), vec![vec![OP_QUERY], vec![OP_SET, 1]]);
        rig.leave();

        rig.plugin.set_character(Some("Bob"));
        assert_eq!(rig.plugin.wanted(), Some(false));
        rig.enter();
        assert_eq!(rig.recorder.take(), vec![vec![OP_QUERY], vec![OP_SET, 0]]);
        rig.leave();

        rig.plugin.set_character(Some("Carol"));
        assert_eq!(rig.plugin.wanted(), None);
        rig.enter();
        assert_eq!(rig.recorder.take(), vec![vec![OP_QUERY]]);
    }

    #[test]
    fn a_character_named_inside_the_world_re_sends_its_choice() {
        let temp = TempState::new("rename");
        {
            let rig = Rig::new(temp.path());
            rig.plugin.set_character(Some("Alice"));
            rig.plugin.set_enabled(true);
        }
        let rig = Rig::new(temp.path());
        rig.enter();
        assert_eq!(rig.recorder.take(), vec![vec![OP_QUERY]]);
        rig.plugin.set_character(Some("Alice"));
        assert_eq!(rig.recorder.take(), vec![vec![OP_SET, 1]]);
        rig.plugin.set_character(Some("Alice"));
        assert!(rig.recorder.take().is_empty());
    }

    #[test]
    fn missing_and_corrupt_state_files_start_empty_and_heal_on_save() {
        let temp = TempState::new("corrupt");
        assert_eq!(BeltRefillPlugin::new(temp.path()).wanted(), None);

        std::fs::create_dir_all(temp.0.parent().unwrap()).unwrap();
        std::fs::write(&temp.0, b"{ not json").unwrap();
        let plugin = BeltRefillPlugin::new(temp.path());
        plugin.set_character(Some("Alice"));
        assert_eq!(plugin.wanted(), None);
        plugin.set_enabled(true);

        let reloaded = BeltRefillPlugin::new(temp.path());
        reloaded.set_character(Some("Alice"));
        assert_eq!(reloaded.wanted(), Some(true));
    }

    #[test]
    fn world_leave_and_disable_clear_the_session_but_keep_the_preferences() {
        let temp = TempState::new("leave");
        let mut rig = Rig::new(temp.path());
        rig.plugin.set_character(Some("Alice"));
        rig.enter();
        rig.plugin.set_enabled(true);
        rig.status(&encode_status(true));
        rig.recorder.take();
        assert!(rig.plugin.enabled());

        rig.leave();
        assert!(!rig.plugin.enabled());
        assert_eq!(rig.plugin.wanted(), Some(true));
        assert!(rig.recorder.take().is_empty(), "leaving sends nothing");

        rig.manager.disable_all();
        assert!(!rig.hooks.has_any_hooks());
        assert!(!rig.plugin.enabled());
        assert_eq!(rig.plugin.wanted(), None, "the detached plugin forgot the character");
        rig.plugin.set_character(Some("Alice"));
        assert_eq!(rig.plugin.wanted(), Some(true), "the saved choice is still on disk");
        rig.plugin.take_messages();
        rig.plugin.set_enabled(false);
        assert!(rig.recorder.take().is_empty(), "no sender after detach");
        assert_eq!(rig.plugin.take_messages().len(), 1);

        let reloaded = BeltRefillPlugin::new(temp.path());
        reloaded.set_character(Some("Alice"));
        assert_eq!(reloaded.wanted(), Some(false));
    }

    #[test]
    fn builtin_factory_shape_creates_a_plugin_with_the_package_id() {
        assert_eq!(BeltRefillPlugin::new(None).metadata().id.as_str(), MOD_ID);
    }
}
