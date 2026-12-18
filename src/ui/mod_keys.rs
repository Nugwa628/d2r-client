//! Mod keybinds: manifest keybind declarations become Controls rows, and bound keys dispatch `input.action`.
use std::collections::{BTreeMap, HashSet};

use d2_mod::data_patch::KeybindDecl;
use d2_mod::hooks::{HookRegistry, InputAction, InputActionPayload};
use d2r_ui::bindings::{Input, ModBindings, ModKeybindSpec, VK_CTRLS, VK_SHIFTS};
use d2r_ui::options::Options;

/// The result of registering one mod's keybind declarations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeybindReport {
    /// rows added to the Controls Mods category
    pub registered: usize,
    /// declarations the host fixed up or skipped (an unknown default key, a repeated id)
    pub warnings: Vec<String>,
}

/// The Controls rows of a mod's declarations, with the problems found; an unknown default key leaves the row unbound.
pub fn specs_from_decls(mod_id: &str, decls: &[KeybindDecl]) -> (Vec<ModKeybindSpec>, Vec<String>) {
    let mut seen = HashSet::new();
    let (mut specs, mut warnings) = (Vec::new(), Vec::new());
    for d in decls {
        if !seen.insert(d.id.as_str()) {
            warnings.push(format!("{mod_id}: keybind {:?} is declared twice, the first one stays", d.id));
            continue;
        }
        let default_key = match d.default.as_deref() {
            None => None,
            Some(name) => {
                let key = Input::from_key_name(name);
                if key.is_none() {
                    warnings.push(format!("{mod_id}: keybind {:?} has the unknown default key {name:?}, it starts unbound", d.id));
                }
                key
            }
        };
        let default_secondary = match d.secondary_default.as_deref() {
            None => None,
            Some(name) => {
                let key = Input::from_key_name(name);
                if key.is_none() {
                    warnings.push(format!(
                        "{mod_id}: keybind {:?} has the unknown secondary default key {name:?}, its secondary slot starts unbound",
                        d.id
                    ));
                }
                key
            }
        };
        specs.push(ModKeybindSpec {
            mod_id: mod_id.to_owned(),
            action_id: d.id.clone(),
            label: d.label.clone(),
            default_key,
            default_secondary,
        });
    }
    (specs, warnings)
}

/// Registers a mod's keybinds in the Controls Mods category (replacing its earlier rows); its saved keys apply.
pub fn register_mod_keybinds(options: &mut Options, mod_id: &str, decls: &[KeybindDecl]) -> KeybindReport {
    let (specs, warnings) = specs_from_decls(mod_id, decls);
    KeybindReport { registered: options.register_mod_keybinds(mod_id, specs), warnings }
}

/// Removes a disabled mod's rows (its saved keys stay) and forgets its held keys; returns the rows removed.
pub fn unregister_mod_keybinds(options: &mut Options, keys: &mut ModKeys, mod_id: &str) -> usize {
    keys.forget_mod(mod_id);
    options.unregister_mod_keybinds(mod_id)
}

struct Held {
    mod_id: String,
    action_id: String,
    consumed: bool,
}

/// The mod keys currently down: turns key events into `input.action` presses and releases.
#[derive(Default)]
pub struct ModKeys {
    held: BTreeMap<Input, Vec<Held>>,
}

impl ModKeys {
    /// One key or mouse event; returns whether a mod handler consumed it (the game must not act on it).
    pub fn on_input(&mut self, hooks: &HookRegistry, mods: &ModBindings, input: Input, pressed: bool) -> bool {
        if matches!(input, Input::WheelUp | Input::WheelDown) {
            let down = self.press(hooks, mods, input);
            return self.release(hooks, input) | down;
        }
        if pressed { self.press(hooks, mods, input) } else { self.release(hooks, input) }
    }

    fn press(&mut self, hooks: &HookRegistry, mods: &ModBindings, input: Input) -> bool {
        if let Some(held) = self.held.get(&input) {
            return held.iter().any(|h| h.consumed);
        }
        let actions: Vec<(String, String)> = mods.actions_for(input).into_iter().map(|(m, a)| (m.to_owned(), a.to_owned())).collect();
        let held: Vec<Held> = actions
            .into_iter()
            .map(|(mod_id, action_id)| {
                let consumed = dispatch(hooks, &mod_id, &action_id, true);
                Held { mod_id, action_id, consumed }
            })
            .collect();
        let consumed = held.iter().any(|h| h.consumed);
        if !held.is_empty() {
            self.held.insert(input, held);
        }
        consumed
    }

    // A Shift or Ctrl chord is released with its key or with its modifier, whichever goes up first.
    fn release(&mut self, hooks: &HookRegistry, input: Input) -> bool {
        let mut keys = vec![input];
        match input {
            Input::Key(vk) | Input::ShiftKey(vk) | Input::CtrlKey(vk) if VK_SHIFTS.contains(&vk) => {
                keys.extend(self.held.keys().copied().filter(|k| matches!(k, Input::ShiftKey(_))));
            }
            Input::Key(vk) | Input::ShiftKey(vk) | Input::CtrlKey(vk) if VK_CTRLS.contains(&vk) => {
                keys.extend(self.held.keys().copied().filter(|k| matches!(k, Input::CtrlKey(_))));
            }
            Input::Key(vk) => {
                keys.push(Input::ShiftKey(vk));
                keys.push(Input::CtrlKey(vk));
            }
            Input::ShiftKey(vk) => {
                keys.push(Input::Key(vk));
                keys.push(Input::CtrlKey(vk));
            }
            Input::CtrlKey(vk) => {
                keys.push(Input::Key(vk));
                keys.push(Input::ShiftKey(vk));
            }
            _ => {}
        }
        let mut consumed = false;
        for key in keys {
            for h in self.held.remove(&key).unwrap_or_default() {
                consumed |= dispatch(hooks, &h.mod_id, &h.action_id, false) | h.consumed;
            }
        }
        consumed
    }

    /// Releases every key held (focus lost); returns whether a handler consumed a release.
    pub fn release_all(&mut self, hooks: &HookRegistry) -> bool {
        let keys: Vec<Input> = self.held.keys().copied().collect();
        keys.into_iter().fold(false, |any, k| self.release(hooks, k) | any)
    }

    /// Drops the keys a mod holds without telling it (it is disabled and its hooks are gone).
    pub fn forget_mod(&mut self, mod_id: &str) {
        for h in self.held.values_mut() {
            h.retain(|h| h.mod_id != mod_id);
        }
        self.held.retain(|_, h| !h.is_empty());
    }

    pub fn is_held(&self, mod_id: &str, action_id: &str) -> bool {
        self.held.values().flatten().any(|h| h.mod_id == mod_id && h.action_id == action_id)
    }
}

/// One `input.action` dispatch; returns whether a handler consumed it.
fn dispatch(hooks: &HookRegistry, mod_id: &str, action_id: &str, pressed: bool) -> bool {
    let mut payload = InputActionPayload { mod_id: Some(mod_id.to_owned()), action: action_id.to_owned(), pressed, consumed: false };
    let report = hooks.dispatch::<InputAction>(&mut payload);
    crate::mods::record_dispatch_errors(&report);
    payload.consumed
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::hooks::{HookFlow, Phase};
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(Option<String>, String, bool)>>>;

    fn decl(id: &str, default: Option<&str>) -> KeybindDecl {
        KeybindDecl {
            id: id.into(),
            label: format!("{id} label"),
            default: default.map(Into::into),
            secondary_default: None,
        }
    }

    fn decl_pair(id: &str, default: Option<&str>, secondary_default: Option<&str>) -> KeybindDecl {
        KeybindDecl {
            id: id.into(),
            label: format!("{id} label"),
            default: default.map(Into::into),
            secondary_default: secondary_default.map(Into::into),
        }
    }

    fn registered() -> Options {
        let mut o = Options::in_memory();
        let r = register_mod_keybinds(&mut o, "sample.mod", &[decl("toggle", Some("F5")), decl("hold", Some("Shift+K")), decl("free", None)]);
        assert_eq!((r.registered, r.warnings.is_empty()), (3, true));
        o
    }

    fn recorder(hooks: &HookRegistry, consume: &'static [&'static str]) -> Seen {
        let seen: Seen = Arc::default();
        let log = Arc::clone(&seen);
        hooks.register::<InputAction, _>("sample.mod", Phase::Before, 0, move |p| {
            log.lock().unwrap().push((p.mod_id.clone(), p.action.clone(), p.pressed));
            p.consumed = consume.contains(&p.action.as_str());
            HookFlow::Continue
        });
        seen
    }

    fn rebind(o: &mut Options, row: usize, slot: usize, input: Input) {
        o.start_capture(d2r_ui::bindings::mod_row(row), slot);
        o.capture_key(input);
        o.apply();
    }

    #[test]
    fn mod_keys_register_manifest_keybinds_with_parsed_defaults() {
        let o = registered();
        let m = o.mod_bindings();
        assert_eq!(m.len(), 3);
        assert_eq!(m.specs()[0].label, "toggle label");
        assert_eq!(m.get(0, 0), Some(Input::Key(0x74)));
        assert_eq!(m.get(1, 0), Some(Input::ShiftKey(0x4B)));
        assert!(m.unbound(2));
        assert_eq!(o.edit_mods, *m);
    }

    #[test]
    fn mod_keys_report_unknown_default_keys_and_repeated_ids() {
        let mut o = Options::in_memory();
        let r = register_mod_keybinds(&mut o, "sample.mod", &[decl("a", Some("Hyper")), decl("b", Some("G")), decl("a", Some("H"))]);
        assert_eq!(r.registered, 2);
        assert_eq!(r.warnings.len(), 2);
        assert!(r.warnings[0].contains("Hyper") && r.warnings[1].contains("twice"));
        assert!(o.mod_bindings().unbound(0), "an unknown default starts unbound");
        assert_eq!(o.mod_bindings().get(1, 0), Some(Input::Key(0x47)));
        // registering again replaces the rows
        assert_eq!(register_mod_keybinds(&mut o, "sample.mod", &[decl("c", None)]).registered, 1);
        assert_eq!(o.mod_bindings().len(), 1);
    }

    #[test]
    fn mod_keys_dispatch_press_and_release_with_the_mod_id() {
        let o = registered();
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &[]);
        let mut keys = ModKeys::default();
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true));
        assert!(keys.is_held("sample.mod", "toggle"));
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), false));
        assert!(!keys.is_held("sample.mod", "toggle"));
        let id = Some("sample.mod".to_owned());
        assert_eq!(*seen.lock().unwrap(), vec![(id.clone(), "toggle".to_owned(), true), (id, "toggle".to_owned(), false)]);
        // an unbound key and a release without a press do nothing
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x41), true));
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x41), false));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn mod_keys_follow_a_rebind_and_the_old_key_stops() {
        let mut o = registered();
        rebind(&mut o, 0, 0, Input::Key(0x47));
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &[]);
        let mut keys = ModKeys::default();
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true);
        assert!(seen.lock().unwrap().is_empty(), "F5 no longer triggers it");
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x47), true);
        assert_eq!(seen.lock().unwrap()[0].1, "toggle");
        assert_eq!(o.mod_bindings().actions_for(Input::Key(0x47)), vec![("sample.mod", "toggle")]);
    }

    #[test]
    fn mod_keys_propagate_consumed_from_the_handler() {
        let o = registered();
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &["toggle"]);
        let mut keys = ModKeys::default();
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true), "the press is consumed");
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true), "so is the auto-repeat");
        assert_eq!(seen.lock().unwrap().len(), 1, "the repeat is not dispatched again");
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), false), "and the release");
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::ShiftKey(0x4B), true), "another action stays unconsumed");
    }

    #[test]
    fn mod_keys_release_a_shift_chord_with_either_key_and_on_focus_loss() {
        let o = registered();
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &[]);
        let mut keys = ModKeys::default();
        // Key released first
        keys.on_input(&hooks, o.mod_bindings(), Input::ShiftKey(0x4B), true);
        assert!(keys.is_held("sample.mod", "hold"));
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x4B), false);
        assert!(!keys.is_held("sample.mod", "hold"));
        // Shift released first
        keys.on_input(&hooks, o.mod_bindings(), Input::ShiftKey(0x4B), true);
        assert!(keys.is_held("sample.mod", "hold"));
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(VK_SHIFTS[0]), false);
        assert!(!keys.is_held("sample.mod", "hold"));
        // Focus loss releases all held actions
        keys.on_input(&hooks, o.mod_bindings(), Input::ShiftKey(0x4B), true);
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true);
        keys.release_all(&hooks);
        assert!(!keys.is_held("sample.mod", "hold") && !keys.is_held("sample.mod", "toggle"));
        let pressed: Vec<bool> = seen.lock().unwrap().iter().map(|s| s.2).collect();
        assert_eq!(pressed, vec![true, false, true, false, true, true, false, false]);
    }

    #[test]
    fn mod_keys_wheel_is_a_press_and_release_in_one_event() {
        let mut o = registered();
        rebind(&mut o, 2, 0, Input::WheelUp);
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &["free"]);
        let mut keys = ModKeys::default();
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::WheelUp, true));
        assert!(!keys.is_held("sample.mod", "free"));
        let events: Vec<(String, bool)> = seen.lock().unwrap().iter().map(|s| (s.1.clone(), s.2)).collect();
        assert_eq!(events, vec![("free".to_owned(), true), ("free".to_owned(), false)]);
    }

    #[test]
    fn mod_keys_unregister_cleans_up_a_disabled_mod() {
        let mut o = registered();
        register_mod_keybinds(&mut o, "other.mod", &[decl("x", Some("G"))]);
        rebind(&mut o, 0, 0, Input::Key(0x41));
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &[]);
        let mut keys = ModKeys::default();
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x41), true);
        keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x47), true);
        assert!(keys.is_held("sample.mod", "toggle") && keys.is_held("other.mod", "x"));
        assert_eq!(unregister_mod_keybinds(&mut o, &mut keys, "sample.mod"), 3);
        assert!(!keys.is_held("sample.mod", "toggle") && keys.is_held("other.mod", "x"));
        assert_eq!(o.mod_bindings().len(), 1);
        assert_eq!(o.edit_mods.len(), 1);
        let before = seen.lock().unwrap().len();
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x74), true), "the disabled mod's default is gone");
        assert!(!keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x41), false));
        assert_eq!(seen.lock().unwrap().len(), before, "no release is sent to the removed mod");
        // enabling it again brings its saved key back
        register_mod_keybinds(&mut o, "sample.mod", &[decl("toggle", Some("F5"))]);
        assert_eq!(o.mod_bindings().actions_for(Input::Key(0x41)), vec![("sample.mod", "toggle")]);
    }

    #[test]
    fn mod_keys_two_mods_on_one_key_both_get_the_action() {
        let mut o = Options::in_memory();
        register_mod_keybinds(&mut o, "a.mod", &[decl("go", Some("G"))]);
        register_mod_keybinds(&mut o, "b.mod", &[decl("go", Some("G"))]);
        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &["go"]);
        let mut keys = ModKeys::default();
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x47), true));
        let ids: Vec<Option<String>> = seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
        assert_eq!(ids, vec![Some("a.mod".to_owned()), Some("b.mod".to_owned())]);
    }

    #[test]
    fn mod_keys_ctrl_chord_and_secondary_default_both_fire_and_release_cleanly() {
        let mut o = Options::in_memory();
        let report = register_mod_keybinds(
            &mut o,
            "sample.mod",
            &[decl_pair("panel", Some("Ctrl+F12"), Some("F12")), decl_pair("bad_sec", Some("F6"), Some("Hyper"))],
        );
        assert_eq!(report.registered, 2);
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("Hyper"));
        assert_eq!(o.mod_bindings().get(0, 0), Some(Input::CtrlKey(0x7B)));
        assert_eq!(o.mod_bindings().get(0, 1), Some(Input::Key(0x7B)));
        assert_eq!(o.mod_bindings().get(1, 0), Some(Input::Key(0x75)));
        assert_eq!(o.mod_bindings().get(1, 1), None);

        let hooks = HookRegistry::new();
        let seen = recorder(&hooks, &["panel"]);
        let mut keys = ModKeys::default();

        // Ctrl+F12 pressed, F12 released first (with Ctrl still down as CtrlKey, then as plain Key).
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::CtrlKey(0x7B), true));
        assert!(keys.is_held("sample.mod", "panel"));
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::CtrlKey(0x7B), false));
        assert!(!keys.is_held("sample.mod", "panel"));

        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::CtrlKey(0x7B), true));
        assert!(keys.is_held("sample.mod", "panel"));
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x7B), false));
        assert!(!keys.is_held("sample.mod", "panel"));

        // Ctrl+F12 pressed, Ctrl released first.
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::CtrlKey(0x7B), true));
        assert!(keys.is_held("sample.mod", "panel"));
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(VK_CTRLS[0]), false));
        assert!(!keys.is_held("sample.mod", "panel"));

        // Secondary slot F12 fires the same action.
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x7B), true));
        assert!(keys.is_held("sample.mod", "panel"));
        assert!(keys.on_input(&hooks, o.mod_bindings(), Input::Key(0x7B), false));
        assert!(!keys.is_held("sample.mod", "panel"));

        let events: Vec<(String, bool)> = seen.lock().unwrap().iter().map(|s| (s.1.clone(), s.2)).collect();
        assert_eq!(
            events,
            vec![
                ("panel".to_owned(), true),
                ("panel".to_owned(), false),
                ("panel".to_owned(), true),
                ("panel".to_owned(), false),
                ("panel".to_owned(), true),
                ("panel".to_owned(), false),
                ("panel".to_owned(), true),
                ("panel".to_owned(), false),
            ]
        );
    }
}
