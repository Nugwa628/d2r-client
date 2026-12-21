//! Belt pointer and keyboard rules for the presentation window: the HUD's bottom belt row clicks, right-click use on
//! every shown belt cell, Shift for the hireling, the belt keys by physical key, and the show-belt key. The window
//! (`window.rs`, the presenter's file) calls these and maps a [`BeltIntent`] to its `Action`; the product's
//! `BeltGuard` (`d2_gs::belt_commands`) checks every request against the confirmed state before sending.
//!
//! - A left click places (0x23), picks up (0x24) or swaps (0x25) a belt item. Use (0x26) requires an empty cursor.
//!   In Expansion, the hireling flag directs healing, thawing and antidote potions to the hireling. Otherwise
//!   the player uses the item. D2R parity is unconfirmed.
//! - Public documentation (the Arreat Summit hireling page, <https://classic.battle.net/diablo2exp/basics/hirelings.shtml>;
//!   D2R control guides): a belt hotkey or a right-click on a belt potion while Shift is held gives it to the
//!   hireling; the belt keys use the bottom-row item of their column; "Show Belt" defaults to `~`; a left click on a
//!   belt item picks it up, a right click uses it. Community documentation, HYPOTHESIS in its details.
//! - The bottom row is clickable as the HUD draws it: the same cells as `playtest_hud::lower` (installed
//!   `hudpanelhd.json` `Belt`: `cellOffsetInRow` + column x (`cellSize` + `cellPadding`)), computed through
//!   `belt_panel::BeltLayout::cell`. The popped rows' left clicks stay `BeltPanel::draw`'s; right-click use covers the
//!   bottom row always and the popped rows while the belt is open.
//! - Hovering the bottom row opens the available rows (Blizzard's Diablo II manual).
//!   The painted popup keeps that hover while the cursor is inside it. The arrow/key toggle is independent.
//! - Keys: belt keys and "Show Belt" are resolved dynamically through `GameKeys` (defaulting to `1`..`4` and `~`),
//!   with `Shift + <bound belt key>` still reaching the bound belt slot for the hireling.
//! - HOST GUARD (not an original rule): while the inventory panel has a locally carried item the server cursor is
//!   still empty, so a belt click would pick the belt item up and a use would be accepted, unlike the original with
//!   the item on the cursor. A displayed bag birth can target an empty slot through `pointer_with_bag`. The item
//!   owner must first establish server cursor custody and recheck the target before asking for 0x23. Shift + left
//!   click in the inventory sends 0x63 instead (`InventoryPanel::take_to_belt`).
//! - The right press is the window's native press edge (HYPOTHESIS, as the inventory's right-click use). It is taken
//!   (`Ui::consumed`) over a shown belt cell, unless a panel drawn above covers the point (`covered`).
//! - UNRESOLVED: Shift + left click on a belt item; Ctrl / Alt rules on the belt; hover highlight and tooltips;
//!   whether a right-click on a non-useable belt item does anything client-side (the guard refuses it).

use d2r_ui::belt_panel::{BeltEvent, BeltLayout, BeltPanel, BeltState, COLUMNS, HUD_PANEL};
use d2r_ui::bindings::game_keys::{GameCommand, GameKeys};
use d2r_ui::bindings::Input as KeyInput;
use d2r_ui::draw::Rect;
use d2r_ui::ui::{id, Ui};

/// What the window asks the product to do (or, for [`BeltIntent::ToggleBelt`], does locally).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeltIntent {
    /// Left click on a belt cell: pick up, place the cursor item or swap (the guard decides from the cursor).
    Cell { slot: u8, item_id: Option<u32> },
    /// Right click or belt key. Shift sets the 0x26 hireling flag (`on_merc`).
    Use { slot: u8, item_id: u32, on_merc: bool },
    /// The show-belt key (`CfgBeltShow`): `BeltPanel::toggle`, local.
    ToggleBelt,
}

/// The window's per-frame input that the shared ui `Input` does not carry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerInput {
    /// the right mouse button went down this frame
    pub secondary_pressed: bool,
    /// Shift is held (winit `ModifiersChanged`)
    pub shift: bool,
    /// the inventory panel carries an item locally (`InventoryPanel::selected_item` is some): HOST GUARD, module note
    pub carried: bool,
    /// Exact confirmed cursor GUID for a place or swap, if one is held.
    pub cursor_item: Option<u32>,
    /// A modal has the pointer.
    pub blocked: bool,
}

/// Identity of the displayed ordinary bag selection captured by the inventory owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BagSource {
    pub player: u32,
    pub item: u32,
    pub spawn: u32,
    pub cell: [u8; 2],
}

/// Empty displayed slot selected for a stored item. The owner must acquire the item before placing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BagDestination {
    pub source: BagSource,
    pub slot: u8,
}

#[derive(Default)]
pub struct PointerResult {
    pub belt: Option<BeltIntent>,
    pub bag: Option<BagDestination>,
}

/// A belt key of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeltKey {
    /// `CfgBelt1`..`CfgBelt4`: column 0..3 of the bottom row
    Use(u8),
    /// `CfgBeltShow`
    Show,
}

const BELT_USE_COMMANDS: [GameCommand; 4] = [
    GameCommand::Belt(1),
    GameCommand::Belt(2),
    GameCommand::Belt(3),
    GameCommand::Belt(4),
];

const BELT_COMMANDS: [GameCommand; 5] = [
    GameCommand::Belt(1),
    GameCommand::Belt(2),
    GameCommand::Belt(3),
    GameCommand::Belt(4),
    GameCommand::BeltShow,
];

/// Map a resolved belt [`GameCommand`] to its [`BeltKey`].
pub fn belt_key_from_command(command: GameCommand) -> Option<BeltKey> {
    match command {
        GameCommand::Belt(n @ 1..=4) => Some(BeltKey::Use(n - 1)),
        GameCommand::BeltShow => Some(BeltKey::Show),
        _ => None,
    }
}

/// Resolve a keyboard press against belt commands, returning `(belt_key, on_merc)`.
///
/// - Exact `ShiftKey(vk)` (`shift && !ctrl`) or `CtrlKey(vk)` (`ctrl && !shift`) drinks for self (`on_merc = false`).
/// - `Shift + <CtrlKey-bound belt>` (`ctrl && shift`) feeds the hireling (`on_merc = true`).
/// - Plain `Key(vk)` (`!ctrl`) drinks for self when `!shift` and feeds the hireling when `shift` (use slots only).
pub fn belt_key_for_press(keys: &GameKeys, vk: u16, shift: bool, ctrl: bool) -> Option<(BeltKey, bool)> {
    let is_ctrl = d2r_ui::bindings::VK_CTRLS.contains(&vk);
    let is_shift = d2r_ui::bindings::VK_SHIFTS.contains(&vk);
    if ctrl && shift && !is_ctrl && !is_shift {
        let command = keys.command_of(KeyInput::CtrlKey(vk), &BELT_USE_COMMANDS)?;
        return belt_key_from_command(command).map(|k| (k, true));
    }
    if ctrl && !is_ctrl {
        let command = keys.command_of(KeyInput::CtrlKey(vk), &BELT_COMMANDS)?;
        return belt_key_from_command(command).map(|k| (k, false));
    }
    if shift && !is_shift {
        if let Some(command) = keys.command_of(KeyInput::ShiftKey(vk), &BELT_COMMANDS) {
            return belt_key_from_command(command).map(|k| (k, false));
        }
        let command = keys.command_of(KeyInput::Key(vk), &BELT_USE_COMMANDS)?;
        return belt_key_from_command(command).map(|k| (k, true));
    }
    let command = keys.command_of(KeyInput::Key(vk), &BELT_COMMANDS)?;
    belt_key_from_command(command).map(|k| (k, false))
}

/// A belt key press: the use of the bottom-row item of that column (open or closed belt), Shift for the hireling,
/// or the show-belt toggle. Nothing while an item is carried (HOST GUARD).
pub fn key_intent(panel: &BeltPanel, state: &BeltState<'_>, key: BeltKey, input: PointerInput) -> Option<BeltIntent> {
    match key {
        BeltKey::Show => Some(BeltIntent::ToggleBelt),
        BeltKey::Use(_) if input.carried => None,
        BeltKey::Use(column) => match panel.hotkey(state, column)? {
            BeltEvent::Use { slot, item_id } => Some(BeltIntent::Use { slot, item_id, on_merc: input.shift }),
            BeltEvent::Cell { .. } => None,
        },
    }
}

/// The installed belt geometry; `None` without `HUDPanel` / `Belt` or a resolved cell size.
pub fn layout(ui: &Ui<'_>) -> Option<BeltLayout> {
    BeltLayout::cached_from_assets(ui.assets)
}

/// A left press on one slot of the currently published belt.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SlotPress {
    slot: u8,
    item_id: Option<u32>,
    boxes: Option<u8>,
    cursor_item: Option<u32>,
    bag: Option<BagSource>,
}

impl SlotPress {
    fn of(state: &BeltState<'_>, slot: u8, cursor_item: Option<u32>) -> Self {
        Self { slot, item_id: state.item(slot).map(|item| item.id), boxes: state.boxes, cursor_item, bag: None }
    }
}

/// Belt hover-collapse & resize reset polish (`D2R_BELT_UX_POLISH=0` disables).
pub fn belt_ux_polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BELT_UX_POLISH").map_or(true, |v| v.trim() != "0"))
}

/// Retains a belt slot's identity between press and release.
#[derive(Default)]
pub struct BeltPointer {
    pressed: Option<SlotPress>,
    hover_open: bool,
}

impl BeltPointer {
    /// The one panel state used for this frame's paint, world occlusion, pointer input and tooltip.
    pub fn panel(&self, pinned: BeltPanel) -> BeltPanel {
        BeltPanel { open: pinned.open || self.hover_open }
    }

    /// Start at the HUD row, and keep the popup open when moving up through its available rows.
    pub fn track_hover(
        &mut self, ui: &Ui<'_>, pinned: BeltPanel, state: &BeltState<'_>, covered: &[Rect], blocked: bool,
    ) -> BeltPanel {
        let cursor = ui.input.cursor;
        self.hover_open = state.rows() > 1
            && !blocked && !ui.pointer_blocked()
            && ui.list.clip().is_none_or(|clip| clip.contains(cursor))
            && !covered.iter().any(|r| r.contains(cursor))
            && (layout(ui).is_some_and(|l| {
                let first = l.cell_rect(ui, 0);
                let last = l.cell_rect(ui, COLUMNS - 1);
                // Include the row frame and the space between cells, so crossing to an upper row is continuous.
                let top = first.y - ui.px(l.cell_offset[1]);
                Rect::new(first.x, top, last.right() - first.x, ui.px(l.row_pitch())).contains(cursor)
            }) || (self.hover_open
                && BeltPanel { open: true }.bounds(ui, state).is_some_and(|r| r.contains(cursor))));
        self.panel(pinned)
    }

    pub fn has_press(&self) -> bool {
        self.pressed.is_some()
    }

    pub fn clear(&mut self) {
        self.pressed = None;
    }

    /// Clear both active slot press and transient hover-open popup state
    /// (used when collapsing belt via `~` or resizing the window so no stale hover state survives).
    /// `D2R_BELT_UX_POLISH=0` keeps legacy press-only clear.
    pub fn reset_hover(&mut self) {
        self.pressed = None;
        if belt_ux_polish_on() {
            self.hover_open = false;
        }
    }

    /// Current transient hover-open state (tests).
    #[cfg(test)]
    pub fn hover_open(&self) -> bool {
        self.hover_open
    }

    /// Retire an old press as soon as its published slot or confirmed cursor changes.
    pub fn follow(&mut self, state: &BeltState<'_>, belt_open: bool, cursor_item: Option<u32>) {
        let slots = if belt_open { state.rows() * COLUMNS } else { COLUMNS };
        if self.pressed.is_some_and(|p| {
            let current = SlotPress::of(state, p.slot, cursor_item);
            p.slot >= slots || p != (SlotPress { bag: p.bag, ..current })
        }) {
            self.clear();
        }
    }

    /// Draw-time pointer pass after the popped rows. Bottom and popped clicks share the same press validation.
    pub fn pointer(
        &mut self, ui: &mut Ui<'_>, belt_open: bool, state: &BeltState<'_>, input: PointerInput,
        covered: &[Rect], popped: Option<BeltEvent>,
    ) -> Option<BeltIntent> {
        self.pointer_with_bag(ui, belt_open, state, input, covered, popped, None).belt
    }

    /// The normal pointer path, with an optional bag selection tied to its displayed item birth.
    pub fn pointer_with_bag(
        &mut self, ui: &mut Ui<'_>, belt_open: bool, state: &BeltState<'_>, input: PointerInput,
        covered: &[Rect], popped: Option<BeltEvent>, bag: Option<BagSource>,
    ) -> PointerResult {
        let Some(layout) = layout(ui) else {
            self.clear();
            return PointerResult::default();
        };
        let cursor = ui.input.cursor;
        let slots = if belt_open { state.rows() * COLUMNS } else { COLUMNS };
        let blocked = input.blocked || ui.pointer_blocked();
        let unobstructed = !blocked && ui.list.clip().is_none_or(|clip| clip.contains(cursor))
            && !covered.iter().any(|rect| rect.contains(cursor));
        let hit = (0..slots).find(|&slot| layout.cell_rect(ui, slot).contains(cursor));
        let bag = bag.filter(|_| input.carried && input.cursor_item.is_none());

        self.follow(state, belt_open, input.cursor_item);
        if self.pressed.is_some_and(|press| press.bag != bag) {
            self.clear();
        }
        if blocked || (input.carried && bag.is_none()) {
            self.clear();
        } else if ui.input.pressed {
            self.pressed = hit.filter(|_| unobstructed).and_then(|slot| {
                let press = SlotPress::of(state, slot, input.cursor_item);
                (bag.is_none() || press.item_id.is_none()).then_some(SlotPress { bag, ..press })
            });
        }

        let mut clicked = match popped {
            Some(BeltEvent::Cell { slot, .. }) => Some(slot),
            _ => None,
        };
        for slot in 0..COLUMNS {
            let area = layout.cell_rect(ui, slot);
            let key = slot.to_string();
            if ui.interact(id(&["belt_input", "bottom", key.as_str()]), area, unobstructed).clicked {
                clicked = Some(slot);
            }
        }
        let mut result = PointerResult::default();
        if ui.input.released
            && let Some(press) = self.pressed.take()
            && unobstructed && clicked == Some(press.slot)
        {
            if let Some(source) = press.bag {
                result.bag = Some(BagDestination { source, slot: press.slot });
            } else {
                result.belt = Some(BeltIntent::Cell { slot: press.slot, item_id: press.item_id });
            }
        }

        // A right press uses the item in any shown, unobstructed slot. Shift retains the hireling binding.
        if input.secondary_pressed && unobstructed
            && let Some(slot) = hit
        {
            ui.consumed = true;
            if let Some(item) = state.item(slot).filter(|_| !input.carried) {
                result.belt = Some(BeltIntent::Use { slot, item_id: item.id, on_merc: input.shift });
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::belt_panel::BeltItem;

    const ITEMS: [BeltItem<'static>; 2] = [
        BeltItem { id: 7, slot: 1, icon: None, label: "Minor Healing Potion" },
        BeltItem { id: 8, slot: 5, icon: None, label: "Minor Mana Potion" },
    ];

    #[test]
    fn installed_belt_hover_paints_and_hits_the_same_slots_as_the_tooltip() {
        use crate::presentation::{BeltItemView, BeltView};
        use crate::ui::belt_tip;
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};
        use super::super::{model::BeltParts, tables::Tables};

        let reader = GameReader::new().expect("the installed game files");
        let tables = Tables::load(&reader);
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut ui_state = UiState::default();
        let cells = {
            let input = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
            let layout = layout(&ui).expect("installed Belt layout");
            [0, 4, 8, 12].map(|slot| layout.cell_rect(&ui, slot))
        };
        let mut belt_view = BeltView {
            items: [0, 4, 8, 12].map(|slot| BeltItemView {
                id: u32::from(slot) + 1, slot, label: "Potion".to_owned(), art: None, classic_art: None,
            }).to_vec(),
            ..Default::default()
        };
        let mut pointer = BeltPointer::default();
        let closed = BeltPanel::default();
        let pinned = BeltPanel { open: true };
        let mut frame = |pointer: &mut BeltPointer, view: &BeltView, at, manual, covered: &[Rect], blocked, right| {
            let parts = BeltParts::new(Some(view), &tables);
            let state = parts.state();
            let input = Input { cursor: at, ..Default::default() };
            let mut u = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
            let mut visible = pointer.track_hover(&u, manual, &state, covered, blocked);
            let event = visible.draw(&mut u, &state);
            let tooltip = belt_tip::hovered_in(&layout(&u).unwrap(), &u, visible.open, &state, covered);
            let intent = pointer.pointer(&mut u, visible.open, &state,
                PointerInput { blocked, secondary_pressed: right, ..Default::default() }, covered, event);
            (u.list.quads.len(), tooltip.map(|h| h.slot), intent)
        };

        let bottom = cells[0].center();
        let elsewhere = [-1., -1.];
        assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &[], false, false), (0, Some(0), None));
        assert_eq!(tables.belt_boxes(None), Some(4));
        for (code, rows, label) in [
            ("lbl", 2, "Belt Size: +4 Slots"),
            ("mbl", 3, "Belt Size: +8 Slots"),
            ("hbl", 4, "Belt Size: +12 Slots"),
        ] {
            belt_view.equipped = Some(code.to_owned());
            let slots = tables.belt_boxes(Some(code)).unwrap();
            let extra = tables.belt_bonus_slots(code).unwrap();
            assert_eq!(slots, 4 + extra);
            assert_eq!(belt_tip::storage_line(extra, &assets.strings).unwrap().text, label);
            let top = cells[rows - 1].center();
            let top_slot = (rows as u8 - 1) * COLUMNS;
            assert_eq!(frame(&mut pointer, &belt_view, top, closed, &[], false, false), (0, None, None));
            assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &[], false, false), (rows, Some(0), None));
            assert_eq!(frame(&mut pointer, &belt_view, top, closed, &[], false, true), (rows, Some(top_slot),
                Some(BeltIntent::Use { slot: top_slot, item_id: u32::from(top_slot) + 1, on_merc: false })));
            assert_eq!(frame(&mut pointer, &belt_view, elsewhere, closed, &[], false, false), (0, None, None));
        }

        // A confirmed shrink while the pointer is over the now-unavailable top row closes the transient view.
        let old_top = cells[3].center();
        assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &[], false, false).0, 4);
        assert_eq!(frame(&mut pointer, &belt_view, old_top, closed, &[], false, false).1, Some(12));
        belt_view.equipped = Some("mbl".into());
        assert_eq!(frame(&mut pointer, &belt_view, old_top, closed, &[], false, true), (0, None, None));
        assert_eq!(frame(&mut pointer, &belt_view, old_top, pinned, &[], false, true), (3, None, None));
        assert_eq!(frame(&mut pointer, &belt_view, elsewhere, pinned, &[], false, false), (3, None, None));
        assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &cells, false, false), (0, None, None));
        assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &[], true, false).0, 0);
        belt_view.equipped = None;
        assert_eq!(frame(&mut pointer, &belt_view, bottom, closed, &[], false, false), (0, Some(0), None));
        belt_view.equipped = Some("unknown".into());
        assert_eq!(frame(&mut pointer, &belt_view, old_top, closed, &[], false, true), (0, None, None));
    }

    #[test]
    fn belt_keys_follow_game_keys_and_shift_gives_the_potion_to_the_hireling() {
        let defaults = GameKeys::defaults();
        assert_eq!(belt_key_from_command(GameCommand::Belt(1)), Some(BeltKey::Use(0)));
        assert_eq!(belt_key_from_command(GameCommand::Belt(4)), Some(BeltKey::Use(3)));
        assert_eq!(belt_key_from_command(GameCommand::BeltShow), Some(BeltKey::Show));
        assert_eq!(belt_key_from_command(GameCommand::Belt(5)), None);
        assert_eq!(belt_key_from_command(GameCommand::Skill(1)), None);

        let digits = [0x31u16, 0x32, 0x33, 0x34, 0x35].map(|vk| belt_key_for_press(&defaults, vk, false, false));
        assert_eq!(
            digits,
            [Some((BeltKey::Use(0), false)), Some((BeltKey::Use(1), false)), Some((BeltKey::Use(2), false)), Some((BeltKey::Use(3), false)), None],
        );
        assert_eq!(belt_key_for_press(&defaults, 0x32, true, false), Some((BeltKey::Use(1), true)));
        assert_eq!(belt_key_for_press(&defaults, 0x32, false, true), None, "unbound Ctrl+digit must not fire belt");
        assert_eq!(belt_key_for_press(&defaults, 0xC0, false, false), Some((BeltKey::Show, false)));
        assert_eq!(belt_key_for_press(&defaults, 0xC0, true, false), None, "Shift fallback is for belt use slots only");
        assert_eq!(belt_key_for_press(&defaults, 0x61, false, false), None);

        let sash = BeltState { boxes: Some(8), items: &ITEMS };
        let panel = BeltPanel::default();
        let plain = PointerInput::default();
        let shift = PointerInput { shift: true, ..plain };
        assert_eq!(key_intent(&panel, &sash, BeltKey::Use(1), plain), Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: false }));
        assert_eq!(key_intent(&panel, &sash, BeltKey::Use(1), shift), Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: true }));
        assert_eq!(key_intent(&panel, &sash, BeltKey::Use(0), plain), None, "empty bottom slot");
        assert_eq!(key_intent(&panel, &sash, BeltKey::Use(5), plain), None, "slot 5 is not a hotkey slot");
        assert_eq!(key_intent(&panel, &sash, BeltKey::Use(1), PointerInput { carried: true, ..shift }), None, "HOST GUARD");
        assert_eq!(key_intent(&panel, &sash, BeltKey::Show, PointerInput { carried: true, ..plain }), Some(BeltIntent::ToggleBelt));
    }

    #[test]
    fn rebound_belt_keys_trigger_custom_slots_and_drop_old_digits() {
        let mut keys = GameKeys::defaults();
        let custom = [0x51u16, 0x57, 0x45, 0x52]; // Q W E R
        for (i, vk) in custom.into_iter().enumerate() {
            keys.set_inputs(GameCommand::Belt((i + 1) as u8), [Some(KeyInput::Key(vk)), None]);
        }
        keys.set_inputs(GameCommand::BeltShow, [Some(KeyInput::Key(0x46)), None]); // F

        for (i, vk) in custom.into_iter().enumerate() {
            assert_eq!(belt_key_for_press(&keys, vk, false, false), Some((BeltKey::Use(i as u8), false)));
            assert_eq!(belt_key_for_press(&keys, vk, true, false), Some((BeltKey::Use(i as u8), true)));
        }
        assert_eq!(belt_key_for_press(&keys, 0x46, false, false), Some((BeltKey::Show, false)));
        for old_vk in [0x31u16, 0x32, 0x33, 0x34, 0xC0] {
            assert_eq!(belt_key_for_press(&keys, old_vk, false, false), None);
            assert_eq!(belt_key_for_press(&keys, old_vk, true, false), None);
        }

        let sash = BeltState { boxes: Some(8), items: &ITEMS };
        let panel = BeltPanel::default();
        let (key_w, merc_plain) = belt_key_for_press(&keys, 0x57, false, false).expect("rebound Belt 2");
        let (shift_w, merc_shift) = belt_key_for_press(&keys, 0x57, true, false).expect("Shift + rebound Belt 2");
        assert_eq!(key_intent(&panel, &sash, key_w, PointerInput { shift: merc_plain, ..Default::default() }), Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: false }));
        assert_eq!(key_intent(&panel, &sash, shift_w, PointerInput { shift: merc_shift, ..Default::default() }), Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: true }));

        // Chorded belt bindings: Shift+Z drinks for self (on_merc=false); Ctrl+X drinks for self and Shift+Ctrl+X feeds merc.
        keys.set_inputs(GameCommand::Belt(2), [Some(KeyInput::ShiftKey(0x5A)), None]);
        keys.set_inputs(GameCommand::Belt(3), [Some(KeyInput::CtrlKey(0x58)), None]);
        assert_eq!(belt_key_for_press(&keys, 0x5A, false, false), None);
        assert_eq!(belt_key_for_press(&keys, 0x5A, true, false), Some((BeltKey::Use(1), false)));
        assert_eq!(belt_key_for_press(&keys, 0x58, false, false), None);
        assert_eq!(belt_key_for_press(&keys, 0x58, false, true), Some((BeltKey::Use(2), false)));
        assert_eq!(belt_key_for_press(&keys, 0x58, true, true), Some((BeltKey::Use(2), true)));
    }

    #[test]
    fn installed_belt_press_keeps_slot_item_capacity_and_confirmed_cursor() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::inventory::{InventoryLayout, Variant, panel_rect};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};

        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let changed_items = [
            BeltItem { id: 9, ..ITEMS[0] },
            BeltItem { id: 10, ..ITEMS[1] },
        ];
        let sash = BeltState { boxes: Some(8), items: &ITEMS };
        let replaced = BeltState { items: &changed_items, ..sash };
        let small = BeltState { boxes: Some(4), ..sash };
        let held = PointerInput { cursor_item: Some(40), ..Default::default() };
        let plain = PointerInput::default();
        let size = (1920, 1080);

        for variant in [Variant::Classic, Variant::Expansion] {
            let inventory = InventoryLayout::load(&assets, variant).unwrap();
            let mut state = UiState::default();
            let input = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut state, size.0, size.1);
            let belt_layout = layout(&ui).expect("installed Belt layout");
            let covering_panel = [panel_rect(&ui, &inventory)];
            let at = |slot| belt_layout.cell_rect(&ui, slot).center();
            let (bottom, popped, empty) = (at(1), at(5), at(0));
            assert!(covering_panel.iter().all(|rect| !rect.contains(bottom) && !rect.contains(popped)));
            drop(ui);

            let press = |cursor| Input { cursor, pressed: true, down: true, ..Default::default() };
            let hold = |cursor| Input { cursor, down: true, ..Default::default() };
            let release = |cursor| Input { cursor, released: true, ..Default::default() };
            let mut panel = BeltPanel { open: true };
            let mut pointer = BeltPointer::default();
            let mut frame = |pointer: &mut BeltPointer, belt: BeltState<'_>, input: Input, flags| {
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, size.0, size.1);
                let event = panel.draw(&mut ui, &belt);
                pointer.pointer(&mut ui, panel.open, &belt, flags, &covering_panel, event)
            };

            for (slot, position, old_id, new_id) in [(1, bottom, 7, 9), (5, popped, 8, 10)] {
                assert_eq!(frame(&mut pointer, sash, press(position), plain), None);
                assert_eq!(frame(&mut pointer, sash, release(position), plain), Some(BeltIntent::Cell { slot, item_id: Some(old_id) }));
                assert_eq!(frame(&mut pointer, sash, press(position), plain), None);
                assert_eq!(frame(&mut pointer, replaced, release(position), plain), None, "{variant:?}: replacement item");
                assert_eq!(frame(&mut pointer, replaced, press(position), plain), None);
                assert_eq!(frame(&mut pointer, replaced, release(position), plain), Some(BeltIntent::Cell { slot, item_id: Some(new_id) }));
            }

            // The shrunk belt (or a latest-only redraw) can hide and then restore the same widget ID.
            assert_eq!(frame(&mut pointer, sash, press(popped), plain), None);
            assert_eq!(frame(&mut pointer, small, hold(popped), plain), None);
            assert_eq!(frame(&mut pointer, sash, release(popped), plain), None);
            assert_eq!(frame(&mut pointer, sash, press(bottom), plain), None);
            pointer.follow(&small, true, None);
            pointer.follow(&sash, true, None);
            assert_eq!(frame(&mut pointer, sash, release(bottom), plain), None, "size change between draws");

            assert_eq!(frame(&mut pointer, sash, press(empty), held), None);
            let new_cursor = PointerInput { cursor_item: Some(41), ..held };
            assert_eq!(frame(&mut pointer, sash, release(empty), new_cursor), None);
            assert_eq!(frame(&mut pointer, sash, press(empty), new_cursor), None);
            assert_eq!(frame(&mut pointer, sash, release(empty), new_cursor), Some(BeltIntent::Cell { slot: 0, item_id: None }));

            assert_eq!(frame(&mut pointer, sash, press(bottom), plain), None);
            let modal = PointerInput { blocked: true, ..plain };
            assert_eq!(frame(&mut pointer, sash, hold(bottom), modal), None);
            assert_eq!(frame(&mut pointer, sash, release(bottom), plain), None);

            let hireling = PointerInput { secondary_pressed: true, shift: true, ..plain };
            let right_press = Input { cursor: popped, ..Default::default() };
            assert_eq!(frame(&mut pointer, small, right_press.clone(), hireling), None);
            assert_eq!(frame(&mut pointer, sash, right_press, hireling), Some(BeltIntent::Use { slot: 5, item_id: 8, on_merc: true }));
        }
    }

    #[test]
    fn installed_empty_belt_accepts_only_the_same_displayed_bag_birth() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::inventory::{InventoryLayout, Variant, panel_rect};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};

        let assets = Assets::load(Box::new(GameReader::new().expect("installed game archives"))).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut ui_state = UiState::default();
        let sash = BeltState { boxes: Some(8), items: &ITEMS };
        let source = BagSource { player: 1, item: 49, spawn: 7, cell: [2, 1] };
        let changed = BagSource { spawn: 8, ..source };
        let carried = PointerInput { carried: true, ..Default::default() };
        let held = PointerInput { cursor_item: Some(49), ..Default::default() };
        let (empty, occupied, upper, cover) = {
            let input = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
            let belt = layout(&ui).unwrap();
            let expansion = InventoryLayout::load(&assets, Variant::Expansion).unwrap();
            let cover = panel_rect(&ui, &expansion);
            (belt.cell_rect(&ui, 0), belt.cell_rect(&ui, 1), belt.cell_rect(&ui, 4), cover)
        };
        let mut pointer = BeltPointer::default();
        let mut frame = |area: Rect, down, flags, bag, covered: &[Rect]| {
            let input = Input { cursor: area.center(), pressed: down, down, released: !down, ..Default::default() };
            let mut u = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
            let event = BeltPanel { open: true }.draw(&mut u, &sash);
            let result = pointer.pointer_with_bag(&mut u, true, &sash, flags, covered, event, bag);
            (result.belt, result.bag)
        };

        for (area, slot) in [(empty, 0), (upper, 4)] {
            assert_eq!(frame(area, true, carried, None, &[cover]), (None, None));
            assert_eq!(frame(area, false, carried, None, &[cover]), (None, None));
            assert_eq!(frame(area, true, carried, Some(source), &[cover]), (None, None));
            assert_eq!(frame(area, false, carried, Some(changed), &[cover]), (None, None));
            assert_eq!(frame(area, true, carried, Some(source), &[cover]), (None, None));
            assert_eq!(frame(area, false, carried, Some(source), &[cover]), (None, Some(BagDestination { source, slot })));
            assert_eq!(frame(area, true, carried, Some(source), &[cover]), (None, None));
            assert_eq!(frame(area, false, held, Some(source), &[cover]), (None, None));
            assert_eq!(frame(area, true, held, None, &[cover]), (None, None));
            assert_eq!(frame(area, false, held, None, &[cover]), (Some(BeltIntent::Cell { slot, item_id: None }), None));
        }
        assert_eq!(frame(occupied, true, carried, Some(source), &[cover]), (None, None));
        assert_eq!(frame(occupied, false, carried, Some(source), &[cover]), (None, None));
        assert_eq!(frame(empty, true, carried, Some(source), &[empty]), (None, None));
        assert_eq!(frame(empty, false, carried, Some(source), &[empty]), (None, None));
    }

    /// Installed files (skipped without them): the bottom row cells are the lower HUD's, and clicks over the real
    /// rects at 1920x1080 give the original pick / use / hireling intents.
    #[test]
    fn installed_bottom_row_click_right_click_use_and_shift() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};
        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut st = UiState::default();
        let sash = BeltState { boxes: Some(8), items: &ITEMS };
        let (w, h) = (1920, 1080);
        let (rects, l) = {
            let input = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut st, w, h);
            let l = layout(&ui).expect("installed Belt layout");
            ((0..8).map(|s| l.cell_rect(&ui, s)).collect::<Vec<_>>(), l)
        };
        let mut belt_pointer = BeltPointer::default();
        // One left click (press frame, release frame) or one right press frame.
        let mut run = |cursor: [f32; 2], right: bool, open: bool, input: PointerInput, covered: &[Rect]| {
            let input = PointerInput { secondary_pressed: right, ..input };
            let frames = if right {
                vec![Input { cursor, ..Default::default() }]
            } else {
                vec![Input { cursor, down: true, pressed: true, ..Default::default() }, Input { cursor, released: true, ..Default::default() }]
            };
            let (mut out, mut consumed) = (None, false);
            for f in frames {
                let mut ui = Ui::new(&assets, &mut fonts, &f, &mut st, w, h);
                out = belt_pointer.pointer(&mut ui, open, &sash, input, covered, None).or(out);
                consumed |= ui.consumed;
            }
            (out, consumed)
        };
        // The bottom row is the lower HUD's: Belt (1704, 278) + cellOffsetInRow (12, 6), 98 cells, 27 apart.
        assert_eq!((l.cell(0), l.cell(1)[0]), ([1716., 284., 98., 98.], 1716. + 125.));
        let centre = |r: Rect| [r.x + r.w * 0.5, r.y + r.h * 0.5];
        let plain = PointerInput::default();
        let shift = PointerInput { shift: true, ..plain };
        assert_eq!(run(centre(rects[1]), false, false, plain, &[]), (Some(BeltIntent::Cell { slot: 1, item_id: Some(7) }), true));
        assert_eq!(run(centre(rects[2]), false, false, plain, &[]), (Some(BeltIntent::Cell { slot: 2, item_id: None }), true), "the guard decides an empty cell");
        assert_eq!(run(centre(rects[1]), true, false, plain, &[]), (Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: false }), true));
        assert_eq!(run(centre(rects[1]), true, false, shift, &[]), (Some(BeltIntent::Use { slot: 1, item_id: 7, on_merc: true }), true));
        assert_eq!(run(centre(rects[2]), true, false, plain, &[]), (None, true), "an empty cell takes the press");
        // A popped row: right-click use only while the belt is open (its left clicks are BeltPanel::draw's).
        assert_eq!(run(centre(rects[5]), true, false, plain, &[]), (None, false));
        assert_eq!(run(centre(rects[5]), true, true, shift, &[]), (Some(BeltIntent::Use { slot: 5, item_id: 8, on_merc: true }), true));
        assert_eq!(run(centre(rects[5]), false, true, plain, &[]).0, None);
        // A panel drawn above keeps its right press; a carried inventory item sends nothing (HOST GUARD).
        assert_eq!(run(centre(rects[1]), true, false, plain, &[rects[1]]), (None, false));
        let carried = PointerInput { carried: true, ..plain };
        assert_eq!(run(centre(rects[1]), false, false, carried, &[]), (None, true));
        assert_eq!(run(centre(rects[1]), true, false, carried, &[]), (None, true));
        // Between cells (the 27 unit padding) nothing is hit.
        let gap = [rects[1].x + rects[1].w + 2., rects[1].y + 10.];
        assert_eq!(run(gap, true, false, plain, &[]), (None, false));
        assert_eq!(run(gap, false, false, plain, &[]), (None, false));
    }

    #[test]
    fn belt_pointer_reset_hover_clears_transient_popup_and_press() {
        assert!(belt_ux_polish_on());
        let mut ptr = BeltPointer::default();
        ptr.hover_open = true;
        ptr.pressed = Some(SlotPress { slot: 0, item_id: Some(7), boxes: Some(16), cursor_item: None, bag: None });
        assert!(ptr.hover_open());
        assert!(ptr.has_press());
        ptr.reset_hover();
        assert!(!ptr.hover_open(), "reset_hover clears stale hover_open on collapse/resize");
        assert!(!ptr.has_press(), "reset_hover clears stale slot press");
    }
}
