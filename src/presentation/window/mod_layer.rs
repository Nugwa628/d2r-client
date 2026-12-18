//! Between-frame bookkeeping of the window's mod layer: which plugin-set generation it last synced to, the Controls rows
//! it registered, and what one frame has to do about it (run, wind down to zero enabled plugins, or nothing).

use std::collections::BTreeSet;

use d2r_ui::options::Options;

use crate::mods::ModKeybindSet;
use crate::ui::mod_keys::{self, ModKeys};

#[derive(Default)]
pub(super) struct ModLayerState {
    pub frame: u64,
    /// `mods::mod_state_generation()` at the last sync; `None` before the first.
    generation: Option<u64>,
    /// The overlays hold package handles that a wind-down must release.
    handles_held: bool,
    pub keybinds: BTreeSet<String>,
    pub character: Option<String>,
    pub policy: Option<d2_mod::SessionPolicy>,
    pub pad_failed: bool,
}

/// What one frame does for the mod layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// No plugin is enabled and nothing is left to release.
    Idle,
    /// The enabled set is empty or just became so: reap the plugins that left, drop their rows and release the handles.
    WindDown,
    /// Plugins are enabled; `resync` asks for a reap and a Controls row sync (the set changed, or every 30th frame).
    Run { resync: bool },
}

impl ModLayerState {
    /// Advances to this frame for the live plugin-set `generation`; a changed set also forgets the per-plugin hand-overs,
    /// because a re-enabled plugin is a new instance that has not been told its policy or character.
    pub fn step(&mut self, generation: u64, active: bool) -> Step {
        let changed = self.generation != Some(generation);
        if !active {
            if !(changed || !self.keybinds.is_empty() || self.handles_held) {
                return Step::Idle;
            }
            self.handles_held = false;
            self.forget_hand_overs(generation);
            return Step::WindDown;
        }
        self.frame = self.frame.wrapping_add(1);
        self.handles_held = true;
        if changed {
            self.forget_hand_overs(generation);
        }
        Step::Run { resync: changed || self.frame % 30 == 1 }
    }

    fn forget_hand_overs(&mut self, generation: u64) {
        self.generation = Some(generation);
        self.policy = None;
        self.character = None;
    }
}

/// Controls rows follow the enabled mods' `[[keybinds]]`: a newly enabled mod gets its rows, a disabled or vanished one
/// loses them and its held keys, and any mod in `reset_ids` (disabled and re-enabled between frames) is torn down and
/// re-registered cleanly so old held keys cannot release onto the new instance. Returns the registration warnings.
pub(super) fn sync_keybinds(
    registered: &mut BTreeSet<String>,
    sets: Vec<ModKeybindSet>,
    reset_ids: &BTreeSet<String>,
    options: &mut Options,
    keys: &mut ModKeys,
) -> Vec<String> {
    for id in reset_ids {
        mod_keys::unregister_mod_keybinds(options, keys, id);
        registered.remove(id);
    }
    let mut warnings = Vec::new();
    for set in &sets {
        let is_registered = registered.contains(&set.mod_id);
        if set.enabled && !is_registered {
            warnings.extend(mod_keys::register_mod_keybinds(options, &set.mod_id, &set.decls).warnings);
            registered.insert(set.mod_id.clone());
        } else if !set.enabled && is_registered {
            mod_keys::unregister_mod_keybinds(options, keys, &set.mod_id);
            registered.remove(&set.mod_id);
        }
    }
    let gone: Vec<String> = registered.iter().filter(|id| !sets.iter().any(|set| &set.mod_id == *id)).cloned().collect();
    for id in gone {
        mod_keys::unregister_mod_keybinds(options, keys, &id);
        registered.remove(&id);
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::data_patch::KeybindDecl;

    fn decl(action: &str) -> KeybindDecl {
        KeybindDecl { id: action.to_owned(), label: action.to_owned(), default: Some("F9".to_owned()), secondary_default: None }
    }

    fn set(mod_id: &str, enabled: bool) -> ModKeybindSet {
        ModKeybindSet { mod_id: mod_id.to_owned(), decls: vec![decl("open")], enabled }
    }

    fn rows(options: &Options) -> usize {
        options.mod_bindings().specs().len()
    }

    #[test]
    fn a_frame_with_no_plugins_is_idle_until_something_changes() {
        let mut state = ModLayerState::default();
        assert_eq!(state.step(0, false), Step::WindDown, "the first frame syncs once, even with nothing enabled");
        assert_eq!(state.step(0, false), Step::Idle);
        assert_eq!(state.step(0, false), Step::Idle, "an unmodded run does no work");
    }

    #[test]
    fn disabling_the_last_plugin_winds_the_layer_down_once() {
        let mut state = ModLayerState::default();
        assert_eq!(state.step(1, true), Step::Run { resync: true });
        assert_eq!(state.step(1, true), Step::Run { resync: false });
        state.keybinds.insert("alpha".into());
        state.character = Some("Hero".into());
        state.policy = Some(d2_mod::SessionPolicy::SinglePlayer);

        assert_eq!(state.step(2, false), Step::WindDown, "1 -> 0 is a step, not an early return");
        assert_eq!((state.character.as_deref(), state.policy), (None, None), "hand-overs are forgotten");
        assert_eq!(state.step(2, false), Step::WindDown, "the Controls rows are still registered");
        state.keybinds.clear();
        assert_eq!(state.step(2, false), Step::Idle);
    }

    #[test]
    fn a_disable_and_re_enable_between_frames_resyncs_with_forgotten_hand_overs() {
        let mut state = ModLayerState::default();
        state.step(1, true);
        state.policy = Some(d2_mod::SessionPolicy::LanHost);
        state.character = Some("Hero".into());
        assert_eq!(state.step(3, true), Step::Run { resync: true }, "two transitions happened between the frames");
        assert_eq!((state.character.as_deref(), state.policy), (None, None), "the re-enabled instance is told again");
        assert_eq!(state.step(3, true), Step::Run { resync: false });
    }

    #[test]
    fn a_running_layer_resyncs_every_thirtieth_frame() {
        let mut state = ModLayerState::default();
        let mut resyncs = Vec::new();
        for _ in 1..=61 {
            if state.step(0, true) == (Step::Run { resync: true }) {
                resyncs.push(state.frame);
            }
        }
        assert_eq!(resyncs, [1, 31, 61]);
    }

    #[test]
    fn disabling_the_last_enabled_mod_unregisters_its_controls_rows() {
        let (mut options, mut keys, mut registered) = (Options::in_memory(), ModKeys::default(), BTreeSet::new());
        let empty = BTreeSet::new();
        assert!(sync_keybinds(&mut registered, vec![set("alpha", true)], &empty, &mut options, &mut keys).is_empty());
        assert_eq!((registered.len(), rows(&options)), (1, 1));

        sync_keybinds(&mut registered, vec![set("alpha", false)], &empty, &mut options, &mut keys);
        assert_eq!((registered.len(), rows(&options)), (0, 0), "1 -> 0 enabled drops the row");
        sync_keybinds(&mut registered, vec![set("alpha", true)], &empty, &mut options, &mut keys);
        assert_eq!((registered.len(), rows(&options)), (1, 1), "and a re-enable brings it back");
    }

    #[test]
    fn a_mod_that_vanished_from_the_declarations_loses_its_rows() {
        let (mut options, mut keys, mut registered) = (Options::in_memory(), ModKeys::default(), BTreeSet::new());
        let empty = BTreeSet::new();
        sync_keybinds(&mut registered, vec![set("alpha", true), set("beta", true)], &empty, &mut options, &mut keys);
        assert_eq!(rows(&options), 2);
        sync_keybinds(&mut registered, vec![set("beta", true)], &empty, &mut options, &mut keys);
        assert_eq!((registered.iter().cloned().collect::<Vec<_>>(), rows(&options)), (vec!["beta".to_owned()], 1));
    }

    #[test]
    fn between_frame_re_enable_drops_held_keys_from_the_previous_instance() {
        use std::sync::{Arc, Mutex};
        use d2_mod::hooks::{HookFlow, HookRegistry, InputAction, InputActionPayload, Phase};
        use d2r_ui::bindings::Input;

        let (mut options, mut keys, mut registered) = (Options::in_memory(), ModKeys::default(), BTreeSet::new());
        let empty = BTreeSet::new();
        sync_keybinds(&mut registered, vec![set("alpha", true)], &empty, &mut options, &mut keys);

        let hooks = HookRegistry::new();
        let events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        hooks.register::<InputAction, _>("alpha", Phase::After, 0, move |p: &mut InputActionPayload| {
            sink.lock().unwrap().push(p.pressed);
            p.consumed = true;
            HookFlow::Continue
        });

        let f9 = Input::Key(0x78);
        assert!(keys.on_input(&hooks, options.mod_bindings(), f9, true), "press reaches the old instance");
        assert_eq!(*events.lock().unwrap(), vec![true]);

        // Between frames `alpha` was disabled and re-enabled: `sets` still shows `enabled: true`,
        // while `reset_ids` carries the disable transition.
        let resets = BTreeSet::from(["alpha".to_owned()]);
        sync_keybinds(&mut registered, vec![set("alpha", true)], &resets, &mut options, &mut keys);
        assert_eq!((registered.len(), rows(&options)), (1, 1), "fresh instance is registered");

        // Releasing the key held from the old instance must NOT fire `pressed: false` to the new instance.
        assert!(!keys.on_input(&hooks, options.mod_bindings(), f9, false));
        assert_eq!(*events.lock().unwrap(), vec![true], "stale release was dropped");

        // A brand-new press and release work normally on the new instance.
        assert!(keys.on_input(&hooks, options.mod_bindings(), f9, true));
        assert!(keys.on_input(&hooks, options.mod_bindings(), f9, false));
        assert_eq!(*events.lock().unwrap(), vec![true, true, false]);
    }
}
