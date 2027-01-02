//! The Clanker mod in the game window: its panel, hotkeys, voice key, chat lines and the buttons of mods' prompts.
use std::collections::HashMap;

use d2r_ui::draw::Rect;
use d2r_ui::inventory::{InventoryLayout, panel_rect};
use d2r_ui::overlay::FrameOut;
use d2r_ui::text::{HAlign, VAlign};
use d2r_ui::ui::{UiState, id};

use super::super::{chat_window::ChatWindow, message_log::MessageLogPresenter};
use super::{ElementState, Input, Key, MouseButton, NamedKey, Overlay, Snapshot, Ui, WindowEvent};
use crate::loot::store::clipboard_text;
use crate::mods::clanker::ai::clanker;
use crate::mods::clanker::chat::{Speaker, chat};
use crate::mods::clanker::extensions::{Prompt, extensions};
use crate::mods::clanker::launch;
use crate::mods::clanker::panel::{self, Panel};
use crate::mods::clanker::speech::{Phase, voice};
use crate::mods::clanker::voice::Recording;
use crate::mods::kit::{self, style};
use crate::mods::theorycrafter::view;
use winit::event::KeyEvent;

const KEY_V: u16 = 0x56;

/// What the window knows when an event arrives.
pub(super) struct Scene<'a> {
    pub snapshot: &'a Snapshot,
    /// No menu covers the game.
    pub playing: bool,
    /// A chat line or another text field takes the keys.
    pub typing: bool,
    pub cursor: [f32; 2],
    pub vk: Option<u16>,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// The item that was drawn under the cursor in a panel or the belt, while nothing is carried, traded or sold.
    pub item: Option<&'a view::Item>,
    /// Shift and a right click show the next worn item to compare with.
    pub compares: bool,
}

/// The left button for a mod's window, which takes it before the game does.
#[derive(Default)]
pub(super) struct Pointer {
    pressed: bool,
    released: bool,
    down: bool,
}

impl Pointer {
    pub(super) fn button(&mut self, button: MouseButton, down: bool) {
        if button == MouseButton::Left {
            self.pressed |= down && !self.down;
            self.released |= !down && self.down;
            self.down = down;
        }
    }

    /// The input of one frame.
    pub(super) fn take(&mut self, input: &Input) -> Input {
        Input { pressed: std::mem::take(&mut self.pressed), released: std::mem::take(&mut self.released), down: self.down, ..input.clone() }
    }
}

/// Gives a pressed key to a mod's window.
pub(super) fn panel_key(event: &KeyEvent, scene: &Scene<'_>, key: impl Fn(kit::Key), typed: impl Fn(&str)) {
    match event.logical_key.as_ref() {
        _ if scene.ctrl && !scene.alt && scene.vk == Some(KEY_V) => typed(&clipboard_text().unwrap_or_default()),
        Key::Named(NamedKey::Escape) if !event.repeat => key(kit::Key::Escape),
        Key::Named(NamedKey::Enter) if !event.repeat => key(kit::Key::Enter),
        Key::Named(NamedKey::Backspace) => key(kit::Key::Backspace { word: scene.ctrl }),
        // AltGr is Ctrl and Alt together and types characters.
        Key::Character(_) | Key::Named(NamedKey::Space) if scene.ctrl == scene.alt => typed(event.text.as_deref().unwrap_or("")),
        _ => {}
    }
}

/// A mod's button outside its window.
pub(super) fn side_button(ui: &mut Ui<'_>, r: Rect, label: &str, name: &str, cursor: [f32; 2]) {
    let (hovered, edge) = (r.contains(cursor), 3.0 * ui.px(1.0));
    ui.fill(r, if hovered { kit::SELECTED_BORDER } else { kit::BORDER });
    ui.fill(Rect::new(r.x + edge, r.y + edge, r.w - 2.0 * edge, r.h - 2.0 * edge), if hovered { kit::HOVER } else { kit::HEADER });
    ui.text(label, &style(34.0, kit::GOLD).align(HAlign::Center, VAlign::Center), r);
    let _ = ui.interact(id(&["mod-button", name]), r, true);
}

/// Where the buttons of prompts can go in this frame.
pub(super) struct Places<'a> {
    pub inventory: Option<&'a InventoryLayout>,
    /// The lower end of another mod's button beside the inventory.
    pub below: Option<f32>,
    /// Nothing covers the game screen.
    pub screen: bool,
}

#[derive(Default)]
pub(super) struct Window {
    panel: Panel,
    pointer: Pointer,
    widgets: UiState,
    /// The buttons of prompts that were drawn, with mod and prompt.
    buttons: Vec<(Rect, String, String)>,
    /// The recording that the held voice key started.
    talking: Option<u64>,
    /// A recording in place of the microphone, for test drivers.
    playing: bool,
}

impl Window {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    fn reset_pointer(&mut self) {
        self.pointer = Pointer::default();
        self.widgets.clear_overlay_interaction();
    }

    /// Opens a tab for the unattended test run, or closes the window when the tab is shown already.
    pub(super) fn show_tab(&mut self, index: usize) {
        let tab = panel::TABS[index].0;
        if self.panel.is_open() && self.panel.tab() == tab { self.panel.close() } else { self.panel.show(tab) }
    }

    /// It takes the keys that type.
    pub(super) fn takes_keys(&self) -> bool {
        chat().enabled() && (self.is_open() || voice().phase() == Phase::Check)
    }

    pub(super) fn toggle(&mut self) {
        self.panel.toggle();
        self.reset_pointer();
    }

    pub(super) fn close(&mut self) {
        self.panel.close();
        self.reset_pointer();
    }

    /// The voice key went down or up.
    pub(super) fn talk(&mut self, on: bool) {
        if on {
            // One that was cancelled meanwhile makes way for the next.
            if !self.talking.is_some_and(|n| voice().records(n)) {
                self.talking = voice().begin(Recording::start, self.tries_voice());
            }
        } else if let Some(number) = self.talking.take() {
            self.playing = false;
            voice().end(number);
        }
    }

    /// The Voice tab shows what was understood and sends nothing.
    fn tries_voice(&self) -> bool {
        self.panel.is_open() && self.panel.tab() == panel::Tab::Voice
    }

    /// Speaks a sound file with the voice key held until its end.
    pub(super) fn speak(&mut self, file: std::path::PathBuf) {
        self.talking = voice().begin(|| Recording::play(file), self.tries_voice());
        self.playing = self.talking.is_some();
    }

    /// The keys that edit the words before they are sent.
    fn check_key(event: &KeyEvent, scene: &Scene<'_>) {
        let key = |key| match key {
            kit::Key::Escape => voice().decide(false),
            kit::Key::Enter => voice().decide(true),
            kit::Key::Backspace { word } => voice().backspace(word),
        };
        panel_key(event, scene, key, |text| voice().typed(text));
    }

    pub(super) fn start(mod_id: &str, prompt: &str) {
        if let Err(e) = launch(mod_id, prompt, &HashMap::new()) {
            chat().line(Speaker::Problem, e);
        }
    }

    /// Takes an event before the game sees it.
    pub(super) fn capture(&mut self, event: &WindowEvent, scene: &Scene<'_>) -> bool {
        if !chat().enabled() {
            // The mod can be switched off while the key is held or the window is open.
            self.talk(false);
            self.panel.close();
            return false;
        }
        if !scene.playing {
            self.talk(false);
            self.panel.close();
            return false;
        }
        match event {
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                if event.state == ElementState::Released {
                    return false;
                }
                if *is_synthetic {
                    return self.is_open();
                }
                if !scene.typing && voice().phase() == Phase::Check {
                    Self::check_key(event, scene);
                    return true;
                }
                if self.is_open() {
                    let panel = std::cell::RefCell::new(&mut self.panel);
                    panel_key(event, scene, |key| panel.borrow_mut().key(key), |text| panel.borrow_mut().typed(text));
                    return true;
                }
                false
            }
            WindowEvent::MouseInput { button, state, .. } => {
                let down = *state == ElementState::Pressed;
                if self.is_open() {
                    self.pointer.button(*button, down);
                    // A button held since before the panel opened must still be released in the game.
                    return down;
                }
                if down && *button == MouseButton::Left && let Some((_, mod_id, prompt)) = self.buttons.iter().find(|b| b.0.contains(scene.cursor)) {
                    Self::start(mod_id, prompt);
                    return true;
                }
                false
            }
            WindowEvent::Focused(false) => {
                self.talk(false);
                self.reset_pointer();
                false
            }
            WindowEvent::CursorLeft { .. } | WindowEvent::Resized(_) => {
                self.reset_pointer();
                false
            }
            _ => false,
        }
    }

    fn install_draft(&mut self, draft: &str) {
        self.reset_pointer();
        self.panel.draft(draft);
    }

    /// Opens the window for a started conversation and shows new lines in the game's chat.
    pub(super) fn exchange(&mut self, log: &mut MessageLogPresenter, window: &mut ChatWindow) {
        if !chat().enabled() {
            return;
        }
        if let Some(draft) = crate::mods::clanker::take_draft() {
            self.install_draft(&draft);
        }
        for line in chat().take_fresh() {
            let (text, color) = match line.speaker {
                Speaker::Player => (format!("You: {}", line.text), kit::LIGHT),
                Speaker::Clanker => (line.text, [0.55, 0.80, 1.0, 1.0]),
                Speaker::Notice => (line.text, kit::GOOD),
                Speaker::Problem => (line.text, kit::BAD),
                Speaker::Heard => (format!("Heard: {}", line.text), kit::MUTED),
                Speaker::Tool => continue,
            };
            for part in text.lines().filter(|l| !l.trim().is_empty()) {
                log.push_local(part, 4);
                window.push_local(part, color);
            }
        }
    }

    /// Draws the buttons of prompts, the spoken words and the panel.
    pub(super) fn frame(&mut self, overlay: &mut Overlay, input: &Input, [w, h]: [u32; 2], places: &Places<'_>) -> Option<FrameOut> {
        if !chat().enabled() {
            return None;
        }
        let input = self.pointer.take(input);
        if self.playing && voice().run_out() {
            self.talk(false);
        }
        let mut ui = Ui::new(&overlay.assets, &mut overlay.fonts, &input, &mut self.widgets, w, h);
        let scale = ui.px(1.0);
        if clanker().busy() && places.screen && !self.panel.is_open() && voice().phase() == Phase::Idle {
            let r = Rect::new(w as f32 * 0.5 - 500.0 * scale, h as f32 * 0.70, 1000.0 * scale, 50.0 * scale);
            ui.text("Clanker is thinking...", &style(38.0, kit::MUTED).align(HAlign::Center, VAlign::Center), r);
        }
        self.buttons.clear();
        if !self.panel.is_open() {
            let (height, step) = (60.0 * scale, 66.0 * scale);
            let beside = places.inventory.map(|layout| panel_rect(&ui, layout));
            let mut inventory_y = beside.map_or(0.0, |b| places.below.map_or(b.y + 12.0 * scale, |y| y + 6.0 * scale));
            let mut screen_y = h as f32 * 0.36;
            for (mod_id, prompt) in prompts() {
                let width = ui.text_width(&prompt.title, &style(34.0, kit::GOLD)).ceil() + 40.0 * scale;
                let mut places_of: Vec<Rect> = Vec::new();
                if prompt.inventory && let Some(beside) = beside {
                    places_of.push(Rect::new(beside.x - width - 6.0 * scale, inventory_y, width, height));
                    inventory_y += step;
                }
                if prompt.screen && places.screen {
                    places_of.push(Rect::new(40.0 * scale, screen_y, width, height));
                    screen_y += step;
                }
                for r in places_of {
                    side_button(&mut ui, r, &prompt.title, &format!("{mod_id}/{}", prompt.id), input.cursor);
                    self.buttons.push((r, mod_id.clone(), prompt.id.clone()));
                }
            }
        }
        if self.panel.is_open() {
            self.panel.draw(&mut ui, [w, h], &input);
        }
        panel::words_box(&mut ui, [w, h]);
        let (list, sounds, _) = ui.finish();
        if !self.panel.is_open() {
            self.pointer = Pointer::default();
        }
        Some(FrameOut { list, sounds, consumed: self.panel.is_open() })
    }

    /// Something of it moves.
    pub(super) fn animates(&self) -> bool {
        chat().enabled() && (self.is_open() || self.talking.is_some() || voice().phase() != Phase::Idle || clanker().busy())
    }
}

#[test]
fn a_draft_discards_buffered_clicks_and_active_send() {
    for buffered_press in [true, false] {
        let mut window = Window::default();
        window.pointer.button(MouseButton::Left, true);
        if !buffered_press {
            window.pointer.take(&Input::default());
        }
        window.widgets.active = Some(id(&["mods", "ask/send"]));
        window.pointer.button(MouseButton::Left, false);
        window.install_draft("New");
        let input = window.pointer.take(&Input::default());
        assert!(!input.pressed && !input.released && !input.down);
        assert!(window.widgets.active.is_none() && window.panel.is_open());
        window.pointer.button(MouseButton::Left, true);
        assert!(window.pointer.take(&Input::default()).pressed);
    }
}

fn prompts() -> Vec<(String, Prompt)> {
    extensions().prompts().into_iter().flat_map(|(id, _, prompts)| prompts.into_iter().map(move |p| (id.clone(), p))).collect()
}
