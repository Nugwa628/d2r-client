//! The theorycrafter mod in the game window: its editor panel, hotkey and damage numbers.
use std::collections::HashMap;
use std::time::Instant;

use d2r_ui::inventory::{InventoryLayout, panel_rect};
use d2r_ui::overlay::FrameOut;
use d2r_ui::text::{HAlign, VAlign};
use d2r_ui::ui::UiState;

use super::super::world_view::{FrameBounds, actor_of_supplier};
use super::clanker::{Pointer, Scene, panel_key, side_button};
use super::{ElementState, Input, MouseButton, Overlay, Snapshot, Ui, WindowEvent};
use d2r_ui::draw::Rect;
use crate::mods::devtools::link::Session;
use crate::mods::kit::{self, style};
use crate::mods::theorycrafter::damage::{FLOAT_TIME, UNIT_PLAYER};
use crate::mods::theorycrafter::hub::{Game, hub};
use crate::mods::theorycrafter::panel::{self, Panel, Wish, element_color, thousands};
use crate::mods::theorycrafter::view;

#[derive(Default)]
pub(super) struct Window {
    /// The game that this window shows. Its last frames can come when the next game of the same hero runs already.
    game: Option<(Game<'static>, Session<'static>)>,
    panel: Panel,
    pointer: Pointer,
    widgets: UiState,
    /// The button beside the open inventory, in pixels.
    button: Option<Rect>,
    /// Where each hit unit was drawn last: a killed one is not drawn any more.
    seen: HashMap<u32, [f32; 2]>,
}

impl Window {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    /// Forgets everything but the game: a window never shows a second one.
    pub(super) fn reset(&mut self) {
        let game = self.game;
        *self = Self { game, ..Self::default() };
        if let Some(game) = game {
            self.panel.play(game.0, game.1);
        }
    }

    fn reset_pointer(&mut self) {
        self.pointer = Pointer::default();
        self.widgets.clear_overlay_interaction();
    }

    /// Opens a tab for the unattended test run, or closes the editor when the tab is shown already.
    pub(super) fn show_tab(&mut self, index: usize, snapshot: &Snapshot) {
        let tab = panel::TABS[index].0;
        if self.panel.is_open() && self.panel.tab() == tab {
            self.panel.close();
            return;
        }
        match crate::mods::theorycrafter::view::items(snapshot).first().filter(|_| tab == panel::Tab::Items) {
            Some(item) => self.panel.open_item(item),
            None => self.panel.show(tab),
        }
    }

    pub(super) fn toggle(&mut self) {
        self.panel.toggle();
        self.reset_pointer();
    }

    pub(super) fn open_item(&mut self, item: &view::Item) {
        self.panel.open_item(item);
        self.reset_pointer();
    }

    /// Takes an event before the game sees it.
    pub(super) fn capture(&mut self, event: &WindowEvent, scene: &Scene<'_>) -> bool {
        if !hub().enabled() {
            return false;
        }
        if !scene.playing {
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
                if !self.is_open() {
                    return false;
                }
                let panel = std::cell::RefCell::new(&mut self.panel);
                panel_key(event, scene, |key| panel.borrow_mut().key(key), |text| panel.borrow_mut().typed(text));
                true
            }
            WindowEvent::MouseInput { button, state, .. } => {
                let down = *state == ElementState::Pressed;
                if self.is_open() {
                    self.pointer.button(*button, down);
                    // A button held since before the panel opened must still be released in the game.
                    return down;
                }
                if !down {
                    return false;
                }
                if *button == MouseButton::Left && self.button.is_some_and(|r| r.contains(scene.cursor)) {
                    self.toggle();
                    return true;
                }
                false
            }
            WindowEvent::Focused(false) => {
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

    /// Gives the tools what the game shows. `commands` are those of the same game.
    pub(super) fn publish(&mut self, snapshot: &Snapshot, commands: Session<'static>, now: Instant) {
        if self.game.is_none() && !snapshot.hud.character_name.is_empty() {
            // One look for both: what the window shows and what the panel asks for belong to the same game.
            let game = (hub().game(), commands);
            self.game = Some(game);
            self.panel.play(game.0, game.1);
        }
        if let Some((game, _)) = self.game.filter(|_| hub().enabled()) {
            game.publish(snapshot, now);
        }
    }

    /// The lower end of the button beside the inventory, in pixels.
    pub(super) fn button_end(&self) -> Option<f32> {
        self.button.map(|r| r.bottom())
    }

    /// Draws the numbers, the meter and the panel, which stays hidden while another window `covers` it. True in the
    /// second place: save and leave the game.
    pub(super) fn frame(
        &mut self, overlay: &mut Overlay, input: &Input, [w, h]: [u32; 2], snapshot: &Snapshot, bounds: Option<&FrameBounds>,
        inventory: Option<&InventoryLayout>, covers: bool, now: Instant,
    ) -> Option<(FrameOut, bool)> {
        if !hub().enabled() {
            return None;
        }
        let input = self.pointer.take(input);
        let shown = self.panel.is_open() && !covers;
        let mut ui = Ui::new(&overlay.assets, &mut overlay.fonts, &input, &mut self.widgets, w, h);
        let scale = ui.px(1.0);
        let settings = hub().settings();
        let log = self.game.map(|(game, _)| game.log(|log| {
            log.tick(now);
            (if settings.numbers { log.floaters.clone() } else { Default::default() }, settings.meter.then(|| log.fight.clone()))
        }));
        let (floaters, fight) = log.and_then(Result::ok).unwrap_or_default();
        let of_monster = |id: u32| floaters.iter().any(|f| f.victim == id && f.victim_kind != UNIT_PLAYER);
        self.seen.retain(|id, _| of_monster(*id));
        // The name anchor lies above the head. The box of a unit holds all its poses and reaches much higher.
        for (key, at) in bounds.map_or(&[][..], |b| b.name_anchors.as_slice()) {
            if let Some(actor) = actor_of_supplier(*key).filter(|a| of_monster(a.id.0)) {
                self.seen.insert(actor.id.0, *at);
            }
        }
        for f in &floaters {
            let at = if f.victim_kind == UNIT_PLAYER {
                // The camera follows the hero.
                [w as f32 * 0.5, h as f32 * 0.38]
            } else if let Some(at) = self.seen.get(&f.victim) {
                *at
            } else {
                continue;
            };
            let age = now.saturating_duration_since(f.born).as_secs_f32() / FLOAT_TIME.as_secs_f32();
            let mut color = if f.victim_kind == UNIT_PLAYER { kit::BAD } else { element_color(f.element) };
            color[3] = ((1.0 - age) * 2.5).clamp(0.0, 1.0);
            // Hits close together go side by side.
            let side = (f.amount as f32 * 0.37).sin() * 60.0 * scale;
            let r = Rect::new(at[0] - 200.0 * scale + side, at[1] - (70.0 + 130.0 * age) * scale, 400.0 * scale, 60.0 * scale);
            let text = thousands(f.amount);
            let shadow = Rect::new(r.x + 3.0 * scale, r.y + 3.0 * scale, r.w, r.h);
            let size = if f.victim_kind == UNIT_PLAYER { 38.0 } else { 46.0 };
            ui.text(&text, &style(size, [0.0, 0.0, 0.0, color[3]]).align(HAlign::Center, VAlign::Center), shadow);
            ui.text(&text, &style(size, color).align(HAlign::Center, VAlign::Center), r);
        }
        if let Some(fight) = fight.filter(|f| f.hits > 0) && !self.panel.is_open() {
            let text = format!("{} per second, {} damage", thousands(fight.dps().round() as i64), thousands(fight.total.round() as i64));
            let r = Rect::new(40.0 * scale, h as f32 * 0.30, 900.0 * scale, 50.0 * scale);
            ui.text(&text, &style(34.0, kit::LIGHT).align(HAlign::Left, VAlign::Center), r);
        }
        self.button = None;
        if let Some(layout) = inventory && !self.panel.is_open() && hub().hosted().is_some() {
            let beside = panel_rect(&ui, layout);
            let size = [170.0 * scale, 60.0 * scale];
            let r = Rect::new(beside.x - size[0] - 6.0 * scale, beside.y + 12.0 * scale, size[0], size[1]);
            side_button(&mut ui, r, "EDIT", "theorycrafter/edit", input.cursor);
            self.button = Some(r);
        }
        let wish = shown.then(|| self.panel.draw(&mut ui, [w, h], &input, snapshot)).flatten();
        let (list, sounds, _) = ui.finish();
        if !self.panel.is_open() {
            self.pointer = Pointer::default();
        }
        let leave = wish == Some(Wish::LeaveGame);
        if leave {
            self.panel.close();
        }
        Some((FrameOut { list, sounds, consumed: self.panel.is_open() }, leave))
    }

    /// Something of it moves.
    pub(super) fn animates(&self) -> bool {
        hub().enabled() && (self.is_open() || self.game.is_some_and(|(game, _)| game.log(|log| !log.floaters.is_empty()).unwrap_or(false)))
    }
}
