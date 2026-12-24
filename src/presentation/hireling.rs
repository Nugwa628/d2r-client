//! The hireling (mercenary) panel, presenter side: shows the shared `d2r_ui::hireling_panel` with the game state
//! owner's server-confirmed hireling ([`super::HirelingView`]) and turns its events into local state. It sends
//! nothing.
//!
//! Rules:
//! - **Data.** Only what the snapshot carries. The game state owner publishes a hireling only for a unit the server
//!   assigned to the local player (0xAC `hireling_owner`), and every field it cannot confirm stays None. The panel
//!   then leaves that box empty and never estimates it (`hireling_panel` rule).
//! - **Opening.**
//!   - The installed Mercenary Screen key (key file command 54, MEASURED `asd.key`: O; read by id until
//!     `game_keys` names it) toggles the panel, but only while a hireling is published. Without one, the key does
//!     nothing (traced).
//!   - The HUD mini menu has no hireling button (`MiniMenu` has none).
//!   - The panel closes when the snapshot drops or replaces the displayed hireling.
//! - **Left place.** The panel takes the left panel's place (installed `$LeftPanelRect`, SOURCE in the module
//!   note). Opening it closes the character panel, the quest log, the stash (a local close: the stash rule sends
//!   `CloseStash` once) and the waypoint list, and each of those closes it when it opens (HYPOTHESIS, the same rule
//!   as the other left panels).
//! - **Close.** Esc and the panel's close button close it locally.
//! - **Gold dialog.** The drop gold dialog blocks its input.
//! - **Held events.**
//!   - Advanced Stats: there is no hireling advanced stats panel yet, so it is traced.
//!   - Slot clicks: equipping or taking a hireling item has no traced request (`hireling_panel` UNRESOLVED), so they
//!     are traced and nothing is sent.
//! - **Party frame** (player-companions HOOK): the shared `d2r_ui::hireables_panel` entry of the published
//!   hireling (installed `hireablespanelhd.json`), drawn every frame under the panels while a hireling is published,
//!   whether or not this panel is open. Its bar follows the snapshot's 0x7F `life_percent` and pettype `drawhp`.
//!   It draws the pettype portrait, the installed bar art and the name (retail capture of 2021-10-25; the low-life
//!   bar colour and the tooltips stay UNRESOLVED there).

use std::cell::Cell;

use d2r_ui::assets::Assets;
use d2r_ui::character_panel::Measured;
use d2r_ui::draw::Rect;
use d2r_ui::hireables_panel::{portrait_tint, DrawnEntry, HireablesFrame, HireablesLayout, Slot, FPS_CLEARANCE_X};
use d2r_ui::hireling_panel::{HirelingEvent, HirelingLayout, HirelingPanel, HirelingSheet};
use d2r_ui::inventory::Item;
use d2r_ui::ui::Ui;

use super::{side_panel_input::PanelPress, DeadHirelingStatus, HirelingView};

/// Key file command id of the Mercenary Screen (`Cfghireling`). MEASURED: the host's default-set `asd.key` binds id
/// 54 to O, the public default of "Mercenary Screen". `game_keys` keeps it by id (`GameKeys::by_id`) and names no
/// command for it yet.
pub const HIRELING_COMMAND: u32 = 54;

/// Refuse opening or keeping the Mercenary panel (`O`) open for a dead hireling
/// (`life[0] == Some(0)` or `life_percent == Some(0)`) so pressing `O` when no hireling is hired or alive
/// never draws broken empty widgets or sends bogus `0x61` packets (`D2R_MERC_PANEL_SAFETY=0` disables).
pub fn merc_panel_safety_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MERC_PANEL_SAFETY").map_or(true, |v| v.trim() != "0"))
}

/// True when a published `HirelingView` represents a living hireling.
pub fn hireling_view_alive(view: &HirelingView) -> bool {
    view.life[0] != Some(0) && view.life_percent != Some(0)
}

/// Clear user-facing status line shown when pressing the Mercenary Screen key (`O`) while no living mercenary
/// is available: distinguishes a dead mercenary awaiting town NPC revival from having no mercenary hired.
pub fn unavailable_message(dead: Option<&DeadHirelingStatus>) -> String {
    match dead {
        Some(status) => match (&status.name, status.revive_cost) {
            (Some(name), cost) if !name.is_empty() && cost > 0 => {
                format!("Mercenary {name} is dead — revive at a town mercenary NPC ({cost} gold).")
            }
            (Some(name), _) if !name.is_empty() => {
                format!("Mercenary {name} is dead — revive at a town mercenary NPC.")
            }
            (_, cost) if cost > 0 => {
                format!("Mercenary is dead — revive at a town mercenary NPC ({cost} gold).")
            }
            _ => "Mercenary is dead — revive at a town mercenary NPC.".to_string(),
        },
        None => "No mercenary hired.".to_string(),
    }
}

/// The window's hireling panel state (module note).
#[derive(Default)]
pub struct HirelingPresenter {
    /// None: the installed layout could not be read (logged); the panel stays closed.
    layout: Option<HirelingLayout>,
    panel: HirelingPanel,
    shown_unit: Option<u32>,
    press: PanelPress,
    modal_blocked: bool,
    /// The party frame layout; None: not read (logged), no party frame.
    party: Option<HireablesLayout>,
    /// True while `/fps` is displayed in the top-left corner so the portrait shifts cleanly right of `/fps`.
    fps_overlay: Cell<bool>,
}

/// The pixels the party frame drew: the portrait, the life bar and the name's drawn glyph bounds
/// (`DrawnEntry::name`, `Ui::text_bounds`). Scene around the text stays free.
pub fn party_frame_rects(drawn: &DrawnEntry) -> Vec<Rect> {
    drawn.portrait.into_iter().chain(drawn.bar.map(|b| b.bar)).chain(drawn.name).collect()
}

impl HirelingPresenter {
    pub fn load(assets: &Assets) -> Self {
        let layout = HirelingLayout::load(assets).map_err(|e| eprintln!("d2r-client presentation: hireling layout not read: {e}")).ok();
        if let Some(l) = &layout {
            for b in l.missing_value_boxes() {
                eprintln!("d2r-client presentation: hireling layout has no {b} box");
            }
            for e in &l.errors {
                eprintln!("d2r-client presentation: hireling layout: {e}");
            }
        }
        let party = HireablesLayout::load(assets).map_err(|e| eprintln!("d2r-client presentation: hireling party frame layout not read: {e}")).ok();
        Self { layout, party, ..Self::default() }
    }

    /// Reload Mercenary panel and portrait layouts live when Large Font Mode toggles.
    pub fn reload_layouts(&mut self, assets: &Assets) {
        self.layout = HirelingLayout::load(assets).ok();
        self.party = HireablesLayout::load(assets).ok();
    }

    /// Shifts the top-left hireling portrait clear of the `/fps` readout while `active` is true.
    pub fn set_fps_overlay(&self, active: bool) {
        self.fps_overlay.set(active);
    }

    /// The published hireling's party frame (module note), drawn whether or not the panel is open.
    /// Returns the rectangles it drew this frame ([`party_frame_rects`]), which the world pointer treats as UI
    /// (`window::occlusion`).
    /// Also returns the drawn portrait (the hireling tooltip's hover rect). The hireling is the first entry of the
    /// top row (`Slot::Second(0)`), its bar coloured by life (`HireablesLayout::bar_colors_for_life`).
    pub fn draw_party(&self, u: &mut Ui<'_>, view: Option<&HirelingView>) -> (Vec<Rect>, Option<Rect>) {
        let Some(v) = view.filter(|v| !merc_panel_safety_on() || hireling_view_alive(v)) else {
            return (Vec::new(), None);
        };
        let Some(l) = self.party.as_ref() else { return (Vec::new(), None) };
        let frame = HireablesFrame {
            present: true,
            draw_hp: v.party_draw_hp == Some(true),
            life_percent: v.life_percent,
            icon: v.class_icon.as_deref(),
            name: v.name.as_deref(),
        };
        let shifted;
        let layout = if self.fps_overlay.get() {
            shifted = l.with_second_set_x_shift(FPS_CLEARANCE_X);
            &shifted
        } else {
            l
        };
        let mode = u.mode;
        let drawn = crate::ui::support::hd_layout(u, |u| {
            let drawn = frame.draw_in_tinted(u, layout, layout.bar_colors_for_life(v.life_percent), Slot::Second(0), v.poisoned);
            // The Legacy view shows its own icon in the place of the HD one.
            if mode.is_classic()
                && let (Some(r), Some(icon)) = (drawn.portrait, v.class_icon.as_deref())
                && let Some((sheet, _)) = crate::ui::pets::portrait_art(u, icon, mode)
            {
                u.image_in(&sheet, 0, r, portrait_tint(v.poisoned, layout.opacities()[0]));
            }
            drawn
        });
        (party_frame_rects(&drawn), drawn.portrait)
    }

    /// Marks broken or unmet-requirement merc equipment slots with crimson backdrops.
    pub fn set_red_items(&mut self, ids: Vec<u32>) {
        self.panel.set_red_items(ids);
    }

    /// item-tooltips: the unusable cell fill from the act palette (`inventory::CellFills::unusable`); None draws no
    /// red fill.
    pub fn set_unusable_fill(&mut self, fill: Option<[f32; 4]>) {
        self.panel.set_unusable_fill(fill);
    }

    /// Per-item ethereal translucency and quantity badges for merc equipment this frame.
    pub fn set_item_visuals(&mut self, visuals: d2r_ui::inventory::ItemVisuals) {
        self.panel.set_item_visuals(visuals);
    }

    pub fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    /// The Mercenary Screen key: toggle, only with a published hireling. True when it opened; the caller then closes
    /// the other left panels.
    pub fn toggle(&mut self, view: Option<&HirelingView>, trace: bool) -> bool {
        if self.panel.is_open() {
            self.close();
            return false;
        }
        let Some(view) = view.filter(|v| self.layout.is_some() && (!merc_panel_safety_on() || hireling_view_alive(v))) else {
            if trace {
                eprintln!("d2r-client ui: mercenary screen: no living confirmed hireling (or no layout), nothing opened");
            }
            return false;
        };
        self.shown_unit = Some(view.unit);
        self.press.reset();
        self.panel.set_open(true);
        true
    }

    /// The Mercenary Screen key would open the panel (a published living hireling and a read layout).
    pub fn ready(&self, view: Option<&HirelingView>) -> bool {
        self.layout.is_some()
            && view.is_some_and(|v| !merc_panel_safety_on() || hireling_view_alive(v))
    }

    /// A local close (Esc, another left panel).
    pub fn close(&mut self) {
        self.shown_unit = None;
        self.panel.set_open(false);
    }

    /// Retire the visible sheet if the confirmed owner changes or dies, even without a visible empty frame.
    pub fn follow(&mut self, view: Option<&HirelingView>) {
        let alive_unit = view
            .filter(|v| !merc_panel_safety_on() || hireling_view_alive(v))
            .map(|v| v.unit);
        if self.shown_unit != alive_unit {
            self.close();
        }
    }

    pub fn block_input(&mut self, blocked: bool) {
        self.modal_blocked = blocked;
    }

    /// The equipped item under the cursor (the window's item tooltip).
    pub fn hovered_item(&self) -> Option<u32> {
        self.panel.hovered_item().filter(|_| self.panel.is_open())
    }

    /// Screen footprint of the hovered equipment slot from the last drawn frame.
    pub fn hovered_tooltip_anchor(&self, item_id: u32) -> Option<Rect> {
        self.panel.hovered_tooltip_anchor(item_id).filter(|_| self.panel.is_open())
    }

    /// The open panel's rect, for the belt's pointer pass (None while closed).
    pub fn bounds(&self, u: &Ui<'_>) -> Option<Rect> {
        self.layout.as_ref().filter(|_| self.panel.is_open()).map(|l| HirelingPanel::bounds(u, l))
    }

    /// Draws the open panel with the published hireling. `skill_icon` is the installed `skilldesc.txt`
    /// `HireableIconCel` of a skill id (the presentation tables).
    pub fn draw(&mut self, u: &mut Ui<'_>, view: Option<&HirelingView>, skill_icon: &dyn Fn(u16) -> Option<u32>) -> Option<HirelingEvent> {
        let (Some(l), Some(v)) = (self.layout.as_ref(), view) else { return None };
        if !self.panel.is_open() || self.shown_unit != Some(v.unit) {
            return None;
        }
        self.panel.block_input(self.press.blocks(u.input) || self.modal_blocked);
        let equipment: Vec<Item<'_>> = v.equipment.iter().map(|i| super::model::panel_item_for(i, u.mode)).collect();
        let damage = match v.damage.as_slice() {
            [d] => Measured::One(*d),
            [a, b] => Measured::Two(*a, *b),
            _ => Measured::Missing,
        };
        let sheet = HirelingSheet {
            name: v.name.as_deref(),
            monster_class: v.monster_class,
            level: v.level,
            experience: v.experience,
            level_bounds: v.level_bounds,
            life: v.life,
            strength: v.strength,
            dexterity: v.dexterity,
            damage,
            defense: v.defense,
            resistances: v.resistances,
            skill_icons: std::array::from_fn(|i| v.skills.get(i).and_then(|&s| skill_icon(s))),
            equipment: &equipment,
        };
        self.panel.draw(u, l, &sheet)
    }

    /// The hovered equipped item's socket pictures over the open panel
    /// ([`super::model::socket_pictures`], ui `HirelingPanel::draw_sockets`). Returns the pictures drawn.
    pub fn draw_sockets(&self, u: &mut Ui<'_>, view: Option<&HirelingView>) -> usize {
        let (Some(l), Some(v), Some(id)) = (self.layout.as_ref(), view, self.hovered_item()) else { return 0 };
        let Some(item) = v.equipment.iter().find(|i| i.id == id) else { return 0 };
        let equipment: Vec<Item<'_>> = v.equipment.iter().map(|i| super::model::panel_item_for(i, u.mode)).collect();
        self.panel.draw_sockets(u, l, &equipment, id, &super::model::socket_pictures_for(item, u.mode))
    }

    /// The panel's event after the frame (module note). Nothing is sent.
    pub fn on_event(&mut self, event: HirelingEvent) {
        match event {
            HirelingEvent::Close => self.close(),
            HirelingEvent::ToggleAdvancedStats => eprintln!("d2r-client presentation: hireling advanced stats not available (no panel yet)"),
            HirelingEvent::Slot { body_loc, item_id } => {
                eprintln!("d2r-client presentation: held hireling slot {body_loc} click (item {item_id:?}): no hireling item request")
            }
        }
    }

    /// `(body_loc, centre)` for visible hireling equipment slots.
    pub fn slot_centres(&self, u: &Ui<'_>) -> Vec<(u8, [f32; 2])> {
        let Some(l) = self.layout.as_ref().filter(|_| self.panel.is_open()) else { return Vec::new() };
        let b = HirelingPanel::bounds(u, l);
        let s = u.scale * l.panel_scale;
        l.widgets
            .iter()
            .filter(|w| w.kind == "InventorySlotWidget")
            .filter_map(|w| {
                let loc = w.body_loc()?;
                let r = w.rect;
                Some((loc, [b.x + (r.x + r.w * 0.5) * s, b.y + (r.y + r.h * 0.5) * s]))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::{assets::GameReader, hireling_panel::LAYOUT, jsonc, text::Fonts, ui::{Input, UiState}};

    #[test]
    #[ignore = "requires the installed D2R archives"]
    fn installed_hireling_close_press_does_not_survive_reopen_or_replacement() {
        let assets = Assets::load(Box::new(GameReader::new().expect("installed D2R archives"))).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut p = HirelingPresenter::load(&assets);
        let mut view = HirelingView { unit: 7, ..Default::default() };
        let cursor = {
            let input = Input::default();
            let mut state = UiState::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            let origin = HirelingPanel::origin(&ui, p.layout.as_ref().unwrap());
            let layout = assets.layout(LAYOUT);
            let close = jsonc::fields(&layout, &assets.profile, "CloseButton").expect("installed close button");
            let [x, y] = jsonc::xy_of(close.get("rect"));
            [origin[0] + ui.px(x) + 4., origin[1] + ui.px(y) + 4.]
        };
        let mut state = UiState::default();
        let mut draw = |p: &mut HirelingPresenter, view: &HirelingView, input: Input| {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            p.draw(&mut ui, Some(view), &|_| None)
        };
        let idle = || Input { cursor: [-1., -1.], ..Default::default() };
        let press = || Input { cursor, down: true, pressed: true, ..Default::default() };
        let release = || Input { cursor, released: true, ..Default::default() };
        assert!(p.toggle(Some(&view), false));
        assert_eq!(draw(&mut p, &view, idle()), None);
        assert_eq!(draw(&mut p, &view, press()), None);
        view.life_percent = Some(62);
        p.follow(Some(&view));
        assert!(p.is_open(), "a same-unit data update keeps the sheet open");

        p.close();
        assert!(p.toggle(Some(&view), false));
        assert_eq!(draw(&mut p, &view, release()), None, "the old click must not close the reopened sheet");
        assert!(p.is_open());
        assert_eq!(draw(&mut p, &view, press()), None);

        view.unit = 8;
        p.follow(Some(&view));
        assert!(!p.is_open(), "an observed replacement retires the prior hireling sheet");
        assert!(p.toggle(Some(&view), false));
        assert_eq!(draw(&mut p, &view, release()), None);
        assert!(p.is_open());
        assert_eq!(draw(&mut p, &view, press()), None);
        let close = draw(&mut p, &view, release()).expect("fresh click closes the new sheet");
        assert_eq!(close, HirelingEvent::Close);
        p.on_event(close);
        assert!(!p.is_open());
        assert!(p.toggle(Some(&view), false));
        p.follow(None);
        assert!(!p.is_open(), "removal closes the local sheet");
    }

    #[test]
    fn unavailable_message_distinguishes_dead_revivable_mercenary_from_unhired() {
        assert_eq!(unavailable_message(None), "No mercenary hired.");
        assert_eq!(
            unavailable_message(Some(&DeadHirelingStatus {
                name: Some("Waheed".to_string()),
                revive_cost: 12_500,
            })),
            "Mercenary Waheed is dead — revive at a town mercenary NPC (12500 gold)."
        );
        assert_eq!(
            unavailable_message(Some(&DeadHirelingStatus {
                name: Some("Amplisa".to_string()),
                revive_cost: 0,
            })),
            "Mercenary Amplisa is dead — revive at a town mercenary NPC."
        );
        assert_eq!(
            unavailable_message(Some(&DeadHirelingStatus { name: None, revive_cost: 5_000 })),
            "Mercenary is dead — revive at a town mercenary NPC (5000 gold)."
        );
        assert_eq!(
            unavailable_message(Some(&DeadHirelingStatus { name: None, revive_cost: 0 })),
            "Mercenary is dead — revive at a town mercenary NPC."
        );
    }

    #[test]
    fn dead_hireling_view_never_passes_liveness_or_draws_party_portrait() {
        let presenter = HirelingPresenter::default();
        let dead_hp = HirelingView { unit: 10, life: [Some(0), Some(500)], life_percent: Some(50), ..Default::default() };
        let dead_pct = HirelingView { unit: 10, life: [Some(200), Some(500)], life_percent: Some(0), ..Default::default() };
        let alive = HirelingView { unit: 10, life: [Some(200), Some(500)], life_percent: Some(40), ..Default::default() };
        assert!(!hireling_view_alive(&dead_hp));
        assert!(!hireling_view_alive(&dead_pct));
        assert!(hireling_view_alive(&alive));
        assert!(!presenter.ready(Some(&dead_hp)));
        assert!(!presenter.ready(Some(&dead_pct)));
        presenter.set_fps_overlay(true);
        assert!(presenter.fps_overlay.get());
        presenter.set_fps_overlay(false);
        assert!(!presenter.fps_overlay.get());
    }
}
