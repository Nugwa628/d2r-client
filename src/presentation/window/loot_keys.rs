//! Applied Loot Filter bindings and the independent unfiltered-label display state.
use super::{GameKeys, KeyInput, MouseButton, PhysicalKey, Screen, UiState};
use crate::ui::skill_keys::{loot_action, LootAction};
use d2r_ui::bindings::Bindings;
use d2r_ui::ground_labels::{LabelMode, ShowItems, timed_secs, unfiltered_mode_from};
use d2r_ui::pause::GardenAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Keyboard(PhysicalKey),
    Mouse(u8),
    Wheel,
}

pub(super) fn released(event: &super::WindowEvent) -> Option<Source> {
    use super::{ElementState, WindowEvent};
    match event {
        WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
            Some(Source::Keyboard(event.physical_key))
        }
        WindowEvent::MouseInput { state: ElementState::Released, button: b, .. } => button(*b).map(Source::Mouse),
        _ => None,
    }
}

pub(super) fn button(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Middle => Some(3),
        MouseButton::Back => Some(4),
        MouseButton::Forward => Some(5),
        _ => None,
    }
}

pub(super) fn wheel(notches: i32) -> Option<KeyInput> {
    match notches.signum() {
        1 => Some(KeyInput::WheelUp),
        -1 => Some(KeyInput::WheelDown),
        _ => None,
    }
}

pub(super) fn keyboard(keys: &GameKeys, bindings: &Bindings, vk: u16, shift: bool, ctrl: bool, alt: bool) -> Option<LootAction> {
    if alt { return None; }
    let is_shift = d2r_ui::bindings::VK_SHIFTS.contains(&vk);
    let is_ctrl = d2r_ui::bindings::VK_CTRLS.contains(&vk);
    if shift && ctrl && !is_shift && !is_ctrl {
        return None;
    }
    let input = if ctrl && !shift && !is_ctrl {
        KeyInput::CtrlKey(vk)
    } else if shift && !ctrl && !is_shift {
        KeyInput::ShiftKey(vk)
    } else {
        KeyInput::Key(vk)
    };
    loot_action(keys, bindings, input)
}

// Keep the identity of each hold independent of the current Shift state and Controls document.
// A wheel event is a pulse, never a hold waiting for a release.
#[derive(Default)]
pub(super) struct Reveal {
    labels: ShowItems,
    held: Vec<Source>,
    pressed: bool,
    odd: bool,
    wheel: bool,
}

impl Reveal {
    fn press(&mut self, source: Source) {
        if source == Source::Wheel {
            self.wheel = true;
        } else if !self.owns(source) {
            self.held.push(source);
        } else {
            return;
        }
        self.pressed = true;
        self.odd = !self.odd;
    }

    pub(super) fn owns(&self, source: Source) -> bool {
        self.held.contains(&source)
    }

    pub(super) fn release(&mut self, source: Source) -> bool {
        let before = self.held.len();
        self.held.retain(|&s| s != source);
        before != self.held.len()
    }

    fn sample(&self, mode: LabelMode, dt: f32, secs: f32, frame: bool) -> (ShowItems, bool) {
        let mut labels = self.labels;
        labels.set_mode(mode);
        // Two distinct presses between frames toggle twice. Timed only needs the latest edge.
        let edge = if mode == LabelMode::Toggle { self.odd } else { self.pressed };
        // A quick tap still paints one frame. A later pointer down must see a released key as up.
        let held = !self.held.is_empty() || self.wheel || (frame && mode == LabelMode::Hold && self.pressed);
        let visible = labels.update_timed(held, edge, dt, secs);
        (labels, visible)
    }

    // A one-frame Hold tap must not grant auto-pickup after the physical input is up.
    pub(super) fn auto_gold(&self, frame_visible: bool) -> bool {
        frame_visible && (self.labels.mode != LabelMode::Hold || !self.held.is_empty())
    }

    fn at_press(&self, mode: LabelMode, dt: f32) -> bool {
        self.sample(mode, dt, timed_secs(), false).1
    }

    pub(super) fn frame(&mut self, mode: LabelMode, dt: f32, secs: f32) -> bool {
        let (labels, visible) = self.sample(mode, dt, secs, true);
        self.labels = labels;
        self.pressed = false;
        self.odd = false;
        self.wheel = false;
        visible
    }
}

pub(super) fn focus_lost(reveal: &mut Reveal, options: &mut d2r_ui::options::Options) {
    *reveal = Reveal::default();
    // A lost Shift-up must neither bind Shift nor turn the next key into a chord.
    options.cancel_capture();
}

fn allowed(screen: Screen, typing: bool, capturing: bool, modal: bool) -> bool {
    !super::gameplay_key_press_blocked(screen != Screen::Closed, typing, capturing, modal)
}

impl UiState {
    pub(super) fn reveal_at_press(&self) -> bool {
        let dt = self.show_items_clock.map_or(0., |t| t.elapsed().as_secs_f32().min(1.));
        self.loot_reveal.at_press(unfiltered_mode_from(&self.overlay.options.store), dt)
    }

    pub(super) fn loot_pointer(&mut self, input: KeyInput, source: Source) -> bool {
        if self.ctrl || self.alt { return false; }
        let Some(action) = loot_action(&self.keys, self.overlay.options.bindings(), input) else { return false };
        self.dispatch_loot(action, source)
    }

    pub(super) fn dispatch_loot(&mut self, action: LootAction, source: Source) -> bool {
        let modal = self.object_scroll.is_open() || self.assign_all.is_open() || self.vendor.notice_modal(self.snapshot.vendor.as_deref())
            || self.npc_menu.is_open()
            || self.trade_holds_panels() || self.waypoint.is_open() || self.picker.open.is_some()
            || self.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some())
            || super::dead_blocks_gameplay_key(self.snapshot.movement);
        if !allowed(self.overlay.screen, super::text_input_owns_keys(self), self.overlay.options.capturing(), modal) {
            return false;
        }
        match action {
            LootAction::OpenFilter => {
                if self.down || self.sorc.right_down || !self.mouse_presses.is_empty()
                    || !crate::ui::switch_on(crate::ui::PAUSE_ENV)
                {
                    return false;
                }
                self.overlay.open(Screen::Pause);
                self.chronicle.open(GardenAction::LootFilter);
            }
            LootAction::ShowUnfiltered => self.loot_reveal.press(source),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::skill_keys::{apply_client_overrides, client_defaults};
    use d2r_ui::bindings::COMMANDS;
    use winit::event::{DeviceId, ElementState, WindowEvent};
    use winit::keyboard::KeyCode;

    const KEY: Source = Source::Keyboard(PhysicalKey::Code(KeyCode::BracketLeft));

    fn row(id: &str) -> usize {
        COMMANDS.iter().position(|c| c.id == id).unwrap()
    }

    #[test]
    fn lost_key_up_clears_all_sources_and_cancels_pending_shift_capture() {
        let mut options = d2r_ui::options::Options::in_memory();
        let show = row("show_items_unfiltered");
        let mut state = Reveal::default();
        for mode in [LabelMode::Hold, LabelMode::Toggle, LabelMode::Timed] {
            state.press(KEY);
            assert!(state.frame(mode, 0., 10.));
            state.press(Source::Mouse(4));
            state.press(Source::Wheel);
            options.start_capture(show, 0);
            options.capture_key(KeyInput::Key(0x10));
            assert!(options.capturing());
            focus_lost(&mut state, &mut options);
            options.capture_shift_held(false);
            assert!(!options.capturing() && !options.dirty());
            assert!(!state.owns(KEY) && !state.release(Source::Mouse(4)));
            assert!(!state.at_press(mode, 0.));
            assert!(!state.frame(mode, 0., 10.));
        }
    }

    #[test]
    fn shifted_unfiltered_chord_reserves_the_plain_record_key_only_while_shifted() {
        use crate::ui::recorder;
        let mut b = client_defaults();
        let vk = 0x4b;
        b.assign(row("show_items_unfiltered"), 1, KeyInput::ShiftKey(vk));
        let keys = GameKeys::defaults();
        assert!(recorder::is_record_key(&b, vk));
        let mut rec = recorder::Rec::default();
        let chord = keyboard(&keys, &b, vk, true, false, false);
        assert_eq!(chord, Some(LootAction::ShowUnfiltered));
        assert!(!rec.key(&b, vk, chord.is_some()));
        let plain = keyboard(&keys, &b, vk, false, false, false);
        assert_eq!(plain, None);
        assert_eq!(rec.key(&b, vk, plain.is_some()), recorder::available());
    }

    #[test]
    fn shift_wheel_capture_is_plain_and_a_hold_pulse_cannot_authorize_auto_gold() {
        let mut options = d2r_ui::options::Options::in_memory();
        let show = row("show_items_unfiltered");
        options.start_capture(show, 1);
        options.capture_key(KeyInput::Key(0x10));
        assert!(!allowed(Screen::Options, false, options.capturing(), false));
        options.capture_key(KeyInput::WheelDown);
        options.capture_shift_held(false);
        assert!(!options.capturing());
        options.apply();
        assert_eq!(options.bindings().get(show, 1), Some(KeyInput::WheelDown));
        let mut state = Reveal::default();
        state.press(Source::Wheel);
        let visible = state.frame(LabelMode::Hold, 0., 1.);
        assert!(visible && !state.auto_gold(visible));
        assert!(!state.frame(LabelMode::Hold, 0., 1.));
    }

    #[test]
    fn exact_keyboard_chords_and_modal_ownership() {
        let mut b = client_defaults();
        let keys = GameKeys::defaults();
        b.assign(row("loot_filter"), 1, KeyInput::ShiftKey(0xdb));
        assert_eq!(keyboard(&keys, &b, 0xdb, true, false, false), Some(LootAction::OpenFilter));
        assert_eq!(keyboard(&keys, &b, 0xdb, false, false, false), None);
        assert_eq!(keyboard(&keys, &b, 0xdb, true, true, false), None);
        assert_eq!(keyboard(&keys, &b, 0xdb, true, false, true), None);
        assert_eq!(keyboard(&keys, &b, 0xdc, false, false, false), Some(LootAction::ShowUnfiltered));
        assert_eq!(keyboard(&keys, &b, 0xdc, true, false, false), None);
        b.assign(row("loot_filter"), 0, KeyInput::CtrlKey(0xdb));
        assert_eq!(keyboard(&keys, &b, 0xdb, false, true, false), Some(LootAction::OpenFilter));
        b.assign(row("show_items_unfiltered"), 0, KeyInput::Key(0x10));
        let keys = crate::ui::skill_keys::client_keys(GameKeys::defaults(), &b);
        assert_eq!(keyboard(&keys, &b, 0x10, true, false, false), Some(LootAction::ShowUnfiltered));
        for screen in [Screen::Options, Screen::Pause, Screen::Bestiary] {
            assert!(!allowed(screen, false, false, false));
        }
        assert!(!allowed(Screen::Closed, true, false, false));
        assert!(!allowed(Screen::Closed, false, true, false));
        assert!(!allowed(Screen::Closed, false, false, true));
        assert!(allowed(Screen::Closed, false, false, false));
    }

    #[test]
    fn mouse_and_keyboard_holds_retire_by_source_after_remap() {
        let mut b = client_defaults();
        let keys = GameKeys::defaults();
        let show = row("show_items_unfiltered");
        b.assign(show, 0, KeyInput::ShiftKey(0xdb));
        b.assign(show, 1, KeyInput::Mouse(5));
        assert_eq!(keyboard(&keys, &b, 0xdb, true, false, false), Some(LootAction::ShowUnfiltered));
        assert_eq!(button(MouseButton::Left), None);
        assert_eq!(button(MouseButton::Right), None);
        for (btn, code) in [(MouseButton::Middle, 3), (MouseButton::Back, 4), (MouseButton::Forward, 5)] {
            assert_eq!(button(btn), Some(code));
        }
        let code = button(MouseButton::Forward).unwrap();
        assert_eq!(loot_action(&keys, &b, KeyInput::Mouse(code)), Some(LootAction::ShowUnfiltered));
        let mut state = Reveal::default();
        state.press(KEY);
        state.press(Source::Mouse(code));
        assert!(state.frame(LabelMode::Hold, 0., 1.));
        b.clear(show, 0);
        b.clear(show, 1);
        assert_eq!(keyboard(&keys, &b, 0xdb, true, false, false), None);
        assert!(state.release(KEY));
        assert!(state.frame(LabelMode::Hold, 0., 1.));
        let up = WindowEvent::MouseInput {
            device_id: DeviceId::dummy(), state: ElementState::Released, button: MouseButton::Forward,
        };
        assert!(state.release(released(&up).unwrap()));
        assert!(!state.frame(LabelMode::Hold, 0., 1.));
    }

    #[test]
    fn wheel_direction_and_hold_pulse_do_not_latch() {
        let mut b = client_defaults();
        let mut keys = GameKeys::defaults();
        b.assign(row("show_items_unfiltered"), 1, KeyInput::WheelDown);
        apply_client_overrides(&mut keys, &b);
        assert_eq!(wheel(0), None);
        assert_eq!(loot_action(&keys, &b, wheel(1).unwrap()), None);
        assert_eq!(loot_action(&keys, &b, wheel(-2).unwrap()), Some(LootAction::ShowUnfiltered));
        let mut state = Reveal::default();
        state.press(Source::Wheel);
        assert!(state.at_press(LabelMode::Hold, 0.));
        assert!(state.frame(LabelMode::Hold, 0., 1.));
        assert!(!state.frame(LabelMode::Hold, 0., 1.));
    }

    #[test]
    fn pointer_peeks_preserve_edges_and_never_advance_time() {
        let mut state = Reveal::default();
        state.press(KEY);
        let queued = state.at_press(LabelMode::Hold, 0.);
        state.release(KEY);
        assert!(queued && !state.at_press(LabelMode::Hold, 0.));
        let pulse = state.frame(LabelMode::Hold, 0., 1.);
        assert!(pulse && !state.auto_gold(pulse));
        assert!(!state.frame(LabelMode::Hold, 0., 1.));
        state.press(KEY);
        state.release(KEY);
        assert!(state.frame(LabelMode::Timed, 0., 1.));
        assert!(state.auto_gold(true));
        for _ in 0..2 {
            assert!(state.at_press(LabelMode::Timed, 0.75));
        }
        assert!(state.frame(LabelMode::Timed, 0.75, 1.));
        assert!(!state.at_press(LabelMode::Timed, 0.25));
        assert!(!state.frame(LabelMode::Timed, 0.25, 1.));
    }

    #[test]
    fn live_mode_change_clears_the_previous_reveal_timer() {
        use d2r_ui::options::store::{Store, gameplay::ids::UNFILTERED_ITEM_LABEL_DISPLAY};
        let store = std::sync::Arc::new(std::sync::RwLock::new(Store::memory()));
        let mut state = Reveal::default();
        for (word, visible) in [("timed", true), ("hold", false), ("timed", false)] {
            assert!(store.write().unwrap().set(UNFILTERED_ITEM_LABEL_DISPLAY, word.into()));
            if visible {
                state.press(KEY);
                state.release(KEY);
            }
            assert_eq!(state.frame(unfiltered_mode_from(&store), 0.1, 10.), visible);
        }
    }

    #[test]
    fn toggle_repeats_two_taps_and_mode_changes_are_independent() {
        let mut ordinary = ShowItems::new(LabelMode::Toggle);
        assert!(ordinary.update_timed(false, true, 0., 1.));
        let mut state = Reveal::default();
        state.press(KEY);
        state.press(KEY);
        assert!(state.at_press(LabelMode::Toggle, 0.));
        assert!(state.frame(LabelMode::Toggle, 0., 1.));
        state.release(KEY);
        for _ in 0..2 {
            state.press(KEY);
            state.release(KEY);
        }
        assert!(state.frame(LabelMode::Toggle, 0., 1.));
        state.press(Source::Wheel);
        assert!(!state.at_press(LabelMode::Toggle, 0.));
        assert!(!state.frame(LabelMode::Toggle, 0., 1.));
        state.press(Source::Wheel);
        assert!(state.frame(LabelMode::Toggle, 0., 1.));
        assert!(!state.frame(LabelMode::Hold, 0., 1.));
        assert!(!state.frame(LabelMode::Toggle, 0., 1.));
        assert!(ordinary.update_timed(false, false, 1., 1.));
    }
}
