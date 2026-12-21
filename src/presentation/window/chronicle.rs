//! Chronicle and Loot Filter are children of Pause. Keep that screen active for the whole visit so the existing
//! overlay gates continue to own the world, inventory, held actions and HUD.
use super::{Action, ElementState, Input, Key, MouseButton, NamedKey, Overlay, Screen, Snapshot, Ui, WindowEvent};
use super::super::{ChronicleView, GameMode};
use d2r_ui::chronicle::ChroniclePanel;
use d2r_ui::mods_panel::ModsKey;
use d2r_ui::pause::{garden_frame_with_mods, GardenAction};
use d2r_ui::overlay::FrameOut;
use d2r_ui::ui::UiState;

pub(super) fn available(mode: GameMode, screen: Screen, snapshot: &Snapshot) -> Option<(&ChronicleView, u8)> {
    if mode != GameMode::Expansion || screen != Screen::Pause {
        return None;
    }
    Some((snapshot.chronicle.as_deref()?, snapshot.hud.class?))
}

#[derive(Default)]
pub(super) struct Window {
    panel: ChroniclePanel,
    #[cfg(d2r_world_host)]
    filter: super::loot_filter::Panel,
    mods: crate::mods_ui::ModsWindowController,
    widgets: UiState,
    pointer: Input,
}

impl Window {
    fn is_open(&self) -> bool {
        #[cfg(d2r_world_host)]
        if self.filter.is_open() { return true; }
        self.panel.is_open() || self.mods.is_open()
    }

    pub(super) fn open(&mut self, action: GardenAction) {
        self.reset_pointer();
        match action {
            GardenAction::Chronicle => self.panel.open(),
            GardenAction::LootFilter => {
                #[cfg(d2r_world_host)]
                self.filter.open();
            }
            GardenAction::Mods => self.mods.open(),
        }
    }

    // Pause-only mnemonics, after the recorder binding. Never reserve a gameplay key.
    pub(super) fn shortcut(&mut self, vk: Option<u16>, modified: bool, repeat: bool, chronicle: bool) -> bool {
        if modified || repeat || self.is_open() { return false; }
        match vk {
            Some(key) if chronicle && key == u16::from(b'C') => self.open(GardenAction::Chronicle),
            #[cfg(d2r_world_host)]
            Some(key) if key == u16::from(b'L') => self.open(GardenAction::LootFilter),
            Some(key) if key == u16::from(b'M') => self.open(GardenAction::Mods),
            _ => return false,
        }
        true
    }

    pub(super) fn close_chronicle(&mut self) {
        if self.panel.is_open() {
            self.panel.close();
            self.reset_pointer();
        }
    }

    pub(super) fn close(&mut self) {
        self.close_chronicle();
        #[cfg(d2r_world_host)]
        if self.filter.is_open() {
            self.filter.close();
            self.reset_pointer();
        }
        if self.mods.is_open() {
            self.mods.close();
            self.reset_pointer();
        }
    }

    /// Pause is no longer the screen. Unlike Esc, which backs out of one child
    /// dialog at a time, close the filter outright so the next event reaches play.
    pub(super) fn force_close(&mut self) {
        self.close_chronicle();
        #[cfg(d2r_world_host)]
        if self.filter.is_open() {
            self.filter.dismiss();
            self.reset_pointer();
        }
        if self.mods.is_open() {
            self.mods.force_close();
            self.reset_pointer();
        }
    }

    fn text(&mut self, text: &str) {
        #[cfg(d2r_world_host)]
        if self.filter.is_open() {
            self.filter.text(text);
            return;
        }
        self.panel.text(text);
    }

    fn reset_pointer(&mut self) {
        self.pointer = Input::default();
        self.widgets.clear_overlay_interaction();
    }

    pub(super) fn capture(&mut self, event: &WindowEvent) -> bool {
        if !self.is_open() {
            return false;
        }
        match event {
            WindowEvent::MouseInput { button, state, .. } => {
                if *button == MouseButton::Left {
                    self.left(*state == ElementState::Pressed);
                }
                true
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } if event.state == ElementState::Pressed => {
                if !*is_synthetic {
                    if self.mods.is_open() {
                        match event.logical_key.as_ref() {
                            Key::Named(NamedKey::Escape) if !event.repeat => {
                                self.mods.handle_key(ModsKey::Escape);
                                self.reset_pointer();
                            }
                            Key::Named(NamedKey::ArrowUp) => self.mods.handle_key(ModsKey::Up),
                            Key::Named(NamedKey::ArrowDown) => self.mods.handle_key(ModsKey::Down),
                            Key::Named(NamedKey::PageUp) => self.mods.handle_key(ModsKey::PageUp),
                            Key::Named(NamedKey::PageDown) => self.mods.handle_key(ModsKey::PageDown),
                            Key::Named(NamedKey::Home) => self.mods.handle_key(ModsKey::Home),
                            Key::Named(NamedKey::End) => self.mods.handle_key(ModsKey::End),
                            Key::Named(NamedKey::Enter | NamedKey::Space) if !event.repeat => {
                                self.mods.handle_key(ModsKey::Toggle);
                            }
                            Key::Character(c) if !event.repeat && c.eq_ignore_ascii_case("r") => {
                                self.mods.handle_key(ModsKey::Reload);
                            }
                            _ => {}
                        }
                    } else {
                        match event.logical_key.as_ref() {
                            Key::Named(NamedKey::Escape) if !event.repeat => self.close(),
                            Key::Named(NamedKey::Backspace) => self.text("\u{8}"),
                            Key::Named(NamedKey::Enter) => self.text("\n"),
                            Key::Character(_) | Key::Named(NamedKey::Space) => {
                                if let Some(text) = event.text.as_deref() {
                                    self.text(text);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                true
            }
            WindowEvent::Focused(false) | WindowEvent::CursorLeft { .. } | WindowEvent::Resized(_) => {
                self.reset_pointer();
                false
            }
            // Let held gameplay keys retire on release. The overlay already owns wheel input.
            _ => false,
        }
    }

    fn left(&mut self, down: bool) {
        self.pointer.pressed |= down && !self.pointer.down;
        self.pointer.released |= !down && self.pointer.down;
        self.pointer.down = down;
    }

    fn input(&mut self, frame: &Input) -> Input {
        Input {
            pressed: std::mem::take(&mut self.pointer.pressed),
            released: std::mem::take(&mut self.pointer.released),
            down: self.pointer.down,
            ..frame.clone()
        }
    }

    pub(super) fn frame(
        &mut self, overlay: &mut Overlay, input: &Input, [w, h]: [u32; 2], view: Option<(&ChronicleView, u8)>,
        #[cfg(d2r_world_host)] loot: &mut crate::loot::Runtime,
    ) -> (FrameOut, Option<Action>) {
        if !self.is_open() {
            let (menu, selected) = garden_frame_with_mods(
                cfg!(d2r_world_host),
                view.is_some(),
                true,
                || overlay.frame(input, w, h),
            );
            if overlay.screen == Screen::Pause && let Some(action) = selected {
                self.open(action);
            }
            return (menu, None);
        }

        // The HUD runs its own Ui::new. Keep its pointer state separate from the modal.
        let input = self.input(input);
        let mut ui = Ui::new(&overlay.assets, &mut overlay.fonts, &input, &mut self.widgets, w, h);
        let reward = if self.panel.is_open() {
            view.and_then(|(view, class)| {
                self.panel.draw(&mut ui, &view.progress, view.pending, class)
                    .filter(|_| !view.pending)
                    .map(|(kind, enabled)| Action::ChronicleReward { generation: view.generation, kind, enabled })
            })
        } else if self.mods.is_open() {
            self.mods.draw(&mut ui);
            None
        } else {
            #[cfg(d2r_world_host)]
            if self.filter.draw(&mut ui, &mut loot.settings) {
                loot.changed();
            }
            None
        };
        let (list, sounds, _) = ui.finish();
        if !self.is_open() {
            self.reset_pointer();
        }
        (FrameOut { list, sounds, consumed: true }, reward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::pause::garden_frame;

    #[test]
    fn mods_pause_shortcut_and_close_work_independently() {
        let mut window = Window::default();
        assert!(!window.shortcut(Some(u16::from(b'M')), true, false, false));
        assert!(!window.shortcut(Some(u16::from(b'M')), false, true, false));
        assert!(window.shortcut(Some(u16::from(b'M')), false, false, false));
        assert!(window.mods.is_open());
        assert!(window.is_open());
        window.close();
        assert!(!window.mods.is_open());
        assert!(!window.is_open());
        window.open(GardenAction::Mods);
        assert!(window.mods.is_open());
        window.force_close();
        assert!(!window.is_open());
    }

    #[test]
    fn chronicle_pause_shortcut_ignores_modifiers_and_repeats() {
        let c = Some(u16::from(b'C'));
        let mut window = Window::default();
        assert!(!window.shortcut(c, true, false, true));
        assert!(!window.shortcut(c, false, true, true));
        assert!(!window.shortcut(c, false, false, false));
        assert!(window.shortcut(c, false, false, true));
        assert!(window.panel.is_open());
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn loot_filter_shortcuts_do_not_require_chronicle_or_override_bindings() {
        let mut window = Window::default();
        assert!(window.shortcut(Some(u16::from(b'L')), false, false, false));
        window.close_chronicle();
        assert!(window.filter.is_open());
        window.close();
        assert!(!window.is_open());
        // Leaving Pause closes the filter at once (child dialogs: loot_filter tests).
        window.open(GardenAction::LootFilter);
        window.force_close();
        assert!(!window.is_open());
        use crate::ui::skill_keys::{loot_action, LootAction};
        let mut bindings = crate::ui::skill_keys::client_defaults();
        let mut keys = crate::ui::skill_keys::client_keys(Default::default(), &bindings);
        let key = super::super::KeyInput::Key(0xdc);
        assert_eq!(loot_action(&keys, &bindings, key), Some(LootAction::ShowUnfiltered));
        keys.set_by_id(54, [None, Some(key)]);
        assert_eq!(loot_action(&keys, &bindings, key), None);
        bindings.slots[0][0] = Some(key);
        assert_eq!(loot_action(&Default::default(), &bindings, key), None);
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn unfiltered_reaches_fallback_after_client_skill_dispatch() {
        use super::super::{game_keys, KeyInput, KEY_COMMANDS};
        let bindings = crate::ui::skill_keys::client_defaults();
        let keys = crate::ui::skill_keys::client_keys(Default::default(), &bindings);
        let vk = game_keys::vk_for(Some('\\'), "Backslash").unwrap();
        assert_eq!(vk, 0xdc);
        assert_eq!(keys.command_of(KeyInput::Key(vk), &KEY_COMMANDS), None);
        assert_eq!(crate::ui::skill_keys::loot_action(&keys, &bindings, KeyInput::Key(vk)),
            Some(crate::ui::skill_keys::LootAction::ShowUnfiltered));
        assert_eq!(crate::ui::skill_keys::SKILL_KEYS[0], 0x70);
        assert!(bindings.slots.iter().any(|pair| pair.contains(&Some(KeyInput::Key(0x70)))));
        assert!(bindings.slots.iter().any(|pair| pair.contains(&Some(KeyInput::Key(0x31)))));
    }

    #[test]
    fn chronicle_pause_requires_a_confirmed_expansion_view() {
        let mut snapshot = Snapshot::default();
        snapshot.hud.class = Some(7);
        assert!(available(GameMode::Expansion, Screen::Pause, &snapshot).is_none());
        snapshot.chronicle = Some(std::sync::Arc::new(ChronicleView {
            generation: 1, pending: false, progress: Default::default(),
        }));
        assert!(available(GameMode::Classic, Screen::Pause, &snapshot).is_none());
        assert!(available(GameMode::Expansion, Screen::Closed, &snapshot).is_none());
        assert_eq!(available(GameMode::Expansion, Screen::Pause, &snapshot).unwrap().1, 7);
        snapshot.hud.class = None;
        assert!(available(GameMode::Expansion, Screen::Pause, &snapshot).is_none());
    }

    #[test]
    fn chronicle_installed_pause_button_opens_without_activating_another_row() {
        d2r_assets::gamefiles::require();
        let reader = d2r_ui::assets::GameReader::new().expect("installed files");
        let mut overlay = Overlay::new(Box::new(reader), None).unwrap();
        overlay.open(Screen::Pause);
        use d2r_ui::jsonc::{num, rect_of, xy_of};
        let mut input = Input::default();
        let mut widgets = UiState::default();
        let probe = Ui::new(&overlay.assets, &mut overlay.fonts, &input, &mut widgets, 1920, 1080);
        let table = probe.assets.fields("pauselayoutgardenhd.json", "PauseTableExtra");
        let rect = rect_of(table.get("rect"));
        let origin = probe.anchored(xy_of(table.get("anchor")), [rect.x, rect.y]);
        let x = origin[0] + probe.px(num(table.pointer("/columns/0/width")).unwrap()) * 0.5;
        let height = probe.px(num(table.get("rowHeight")).unwrap());
        let (rows, _) = garden_frame(true, true, || d2r_ui::pause::all_rows(&probe));
        let extra: Vec<_> = rows.iter().filter(|row| matches!(row.name.as_str(), "LootFilter" | "Chronicle" | "Bestiary"))
            .map(|row| row.name.as_str()).collect();
        assert_eq!(&extra[..2], &["LootFilter", "Chronicle"]);
        if extra.len() > 2 { assert_eq!(extra[2], "Bestiary"); }
        let base_rows = d2r_ui::pause::all_rows(&probe);
        assert!(!base_rows.iter().any(|row| matches!(row.name.as_str(), "LootFilter" | "Chronicle")));
        assert_eq!(rows.len(), base_rows.len() + 2);
        drop(probe);
        for (chronicle, row, action) in [
            (false, 0., GardenAction::LootFilter),
            (true, 0., GardenAction::LootFilter),
            (true, 1., GardenAction::Chronicle),
        ] {
            input.cursor = [x, origin[1] + height * (row + 0.5)];
            for down in [true, false] {
                input.pressed = down;
                input.down = down;
                input.released = !down;
                let (out, selected) = garden_frame(true, chronicle, || overlay.frame(&input, 1920, 1080));
                assert!(out.consumed);
                assert_eq!(overlay.screen, Screen::Pause);
                assert_eq!(selected, (!down).then_some(action));
            }
        }
        // The last click left keyboard focus on Chronicle. Up + Return must reach Loot Filter.
        input = Input { cursor: [-1., -1.], ..Default::default() };
        for (vk, expected) in [(0x26, GardenAction::LootFilter), (0x28, GardenAction::Chronicle)] {
            overlay.key(vk);
            overlay.key(0x0d);
            let (_, selected) = garden_frame(true, true, || overlay.frame(&input, 1920, 1080));
            assert_eq!(selected, Some(expected));
            assert_eq!(overlay.screen, Screen::Pause);
        }
    }

    #[test]
    fn chronicle_pointer_edges_are_private_and_consumed_once() {
        let mut window = Window::default();
        window.open(GardenAction::Chronicle);
        window.left(true);
        window.left(false);
        let frame = Input { wheel: 2, cursor: [32., 40.], ..Default::default() };
        let click = window.input(&frame);
        assert!(click.pressed && click.released && !click.down);
        assert_eq!((click.cursor, click.wheel), (frame.cursor, 2));
        let next = window.input(&frame);
        assert!(!next.pressed && !next.released);
        window.left(true);
        window.close();
        window.open(GardenAction::Chronicle);
        let next = window.input(&frame);
        assert!(!next.pressed && !next.down && !next.released);
    }
}
