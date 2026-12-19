//! Client bridge converting existing `d2r-client` gameplay HUD state into
//! [`d2r_ui::legacy_hud`] / [`d2r_ui::legacy_cursor`] draws and translating
//! [`LegacyHudHit`] interactions back into existing client [`HudEvents`],
//! [`BeltIntent`], and [`PickResult`] actions.
//!
//! Stateless per-frame conversion plus minimal classic-only transient UI flags
//! (`mini_panel_open`, `belt_hover_open`) and a lazy HD-to-classic item icon
//! resolver (`LegacyItemIconMap`). Sprite and bitmap-font atlases live on the
//! shared `ui.assets.legacy()` cache so HUD, panels, overlays, and cursor share
//! one set of GPU textures.

use std::time::Instant;

use d2r_ui::belt_panel::BeltState;
use d2r_ui::draw::Rect;
use d2r_ui::hud::{DurabilityBand, DurabilityPart};
use d2r_ui::legacy_assets::{LegacyUiRect, LegacyUiSpace};
use d2r_ui::legacy_cursor::{draw_legacy_cursor, LegacyCursorInput};
use d2r_ui::legacy_hud::{
    draw_legacy_hud, legacy_skill_icon_path, LegacyBeltSlotInput, LegacyHudHit, LegacyHudInput,
    LegacyHudLayout, LegacyItemIconMap, LegacySkillChoice, LegacySkillIconRef,
    LegacySkillSlotInput,
};
use d2r_ui::playtest_hud::{Choice, HudEvents, LowerHud, PickResult, Side, SkillSelect};
use d2r_ui::ui::Ui;

use super::belt_input::BeltIntent;
use super::model;
use super::{CursorItemView, Snapshot};
use crate::ui::cursor::HandCursor;

/// Minimal classic-only transient state owned by the window alongside HD widgets.
#[derive(Default)]
pub struct LegacyHudBridge {
    /// Whether the expandable classic mini-panel tray above the center arrow is open.
    pub mini_panel_open: bool,
    /// Whether hovering the bottom belt row currently keeps the popped rows open.
    pub belt_hover_open: bool,
    /// Lazy HD sprite -> classic `invfile` mapper backed by installed `items.json` + item tables.
    pub item_icons: LegacyItemIconMap,
}

impl LegacyHudBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggles the classic mini-panel tray open/closed.
    pub fn toggle_mini_panel(&mut self) {
        self.mini_panel_open = !self.mini_panel_open;
    }

    /// Clears transient hover state (e.g. on mode leave, window resize, or disconnect).
    pub fn reset_transient(&mut self) {
        self.belt_hover_open = false;
    }
}

/// Borrowed frame inputs from `window.rs` for one classic Legacy 2D HUD pass.
pub struct LegacyHudFrameContext<'a> {
    pub space: LegacyUiSpace,
    pub snapshot: &'a Snapshot,
    pub lower: &'a LowerHud<'a>,
    pub belt_state: &'a BeltState<'a>,
    pub belt_pinned: bool,
    pub skill_select: &'a SkillSelect,
    pub skill_choices: &'a [Choice<'a>],
    pub skill_selected: Option<(u16, Option<u32>)>,
    pub durability_parts: &'a [(DurabilityPart, DurabilityBand)],
    pub top_right_lines: usize,
    pub multiplayer: bool,
    pub secondary_pressed: bool,
    pub shift_held: bool,
    pub pointer_blocked: bool,
    pub covered_panels: &'a [Rect],
    pub time_sec: f64,
}

/// Frame outputs from [`draw_and_step`] ready to feed directly into existing `window.rs` handlers.
#[derive(Clone, Debug)]
pub struct LegacyHudStepResult {
    /// Standard HUD button clicks (`MiniMenu`, run toggle, skill buttons, stat/skill/quest `+`, globe pin).
    pub hud_events: HudEvents,
    /// Belt left-click cell or right-click potion use intent.
    pub belt_intent: Option<BeltIntent>,
    /// Skill Speedbar / Skill Select flyout pick & hover result.
    pub pick: PickResult,
    /// True when the classic Mini-Panel's Message Log button was clicked.
    pub toggle_message_log: bool,
    /// Raw classic hit target under the cursor this frame.
    pub hovered: Option<LegacyHudHit>,
    /// True when the pointer lies over any opaque classic HUD widget (for world occlusion).
    pub over_hud: bool,
    /// Effective belt popup open state this frame (pinned or hovered).
    pub belt_open: bool,
    /// Resolved classic HUD geometry for occlusion and tooltip anchoring.
    pub layout: LegacyHudLayout,
}

/// Converts existing client HUD/game state into [`LegacyHudInput`], draws the authentic
/// classic bottom HUD into `ui.list`, updates transient mini-panel / belt-hover state,
/// and translates hits back into [`HudEvents`], [`BeltIntent`], and [`PickResult`].
pub fn draw_and_step(
    bridge: &mut LegacyHudBridge,
    ui: &mut Ui<'_>,
    ctx: &LegacyHudFrameContext<'_>,
) -> LegacyHudStepResult {
    let files = ui.assets.files();
    if let Some(world) = ctx.snapshot.world_identity {
        // WorldIdentity::act is 0-based (`0..=4`); LegacyUiAssets expects 1-based Act `1..=5`.
        ui.assets.set_legacy_act(world.act.saturating_add(1).clamp(1, 5));
    }

    let cursor = ui.input.cursor;
    let covered_by_panel = ctx.pointer_blocked
        || ui.pointer_blocked()
        || ctx.covered_panels.iter().any(|r| r.contains(cursor));

    let belt_rows = ctx.belt_state.rows().clamp(1, 4);
    let (stat_pts_opt, skill_pts_opt) = model::level_up_points(ctx.snapshot);
    let stat_points = stat_pts_opt.unwrap_or(u32::from(ctx.lower.stat_points));
    let skill_points = skill_pts_opt.unwrap_or(u32::from(ctx.lower.skill_points));

    // Resolve classic item invfiles for every item currently in the belt.
    let resolved_invfiles: Vec<Option<String>> = ctx
        .belt_state
        .items
        .iter()
        .map(|item| {
            item.icon
                .and_then(|art| bridge.item_icons.resolve_invfile(files, art))
        })
        .collect();
    let belt_items: Vec<LegacyBeltSlotInput<'_>> = ctx
        .belt_state
        .items
        .iter()
        .zip(&resolved_invfiles)
        .map(|(item, inv)| LegacyBeltSlotInput {
            slot: item.slot,
            item_id: item.id,
            icon_invfile: inv.as_deref(),
            label: item.label,
        })
        .collect();

    // Resolve classic skill choices for the open Skill Speedbar flyout.
    let skill_choices: Vec<LegacySkillChoice<'_>> = ctx
        .skill_choices
        .iter()
        .map(|c| LegacySkillChoice {
            id: c.id,
            source: c.source,
            icon: LegacySkillIconRef {
                path: legacy_skill_icon_path(c.icon.sheet),
                frame: c.icon.frame as usize,
            },
            category: c.category,
            hotkey: c.hotkey,
            quantity: c.quantity,
            unusable: c.unusable,
        })
        .collect();

    let left_skill = LegacySkillSlotInput {
        skill_id: ctx.snapshot.hud.left_skill,
        source: ctx.snapshot.hud.left_skill_source,
        icon: ctx.lower.left_skill.icon.map(|i| LegacySkillIconRef {
            path: legacy_skill_icon_path(i.sheet),
            frame: i.frame as usize,
        }),
        hotkey: ctx.lower.left_skill.hotkey,
        quantity: ctx.lower.left_skill.quantity,
        unusable: ctx.lower.left_skill.unusable,
        pressed: false,
    };
    let right_skill = LegacySkillSlotInput {
        skill_id: ctx.snapshot.hud.right_skill,
        source: ctx.snapshot.hud.right_skill_source,
        icon: ctx.lower.right_skill.icon.map(|i| LegacySkillIconRef {
            path: legacy_skill_icon_path(i.sheet),
            frame: i.frame as usize,
        }),
        hotkey: ctx.lower.right_skill.hotkey,
        quantity: ctx.lower.right_skill.quantity,
        unusable: ctx.lower.right_skill.unusable,
        pressed: false,
    };

    // Track classic hover-open belt before computing final frame layout.
    let probe_input = LegacyHudInput {
        belt_rows,
        belt_open: ctx.belt_pinned || bridge.belt_hover_open,
        ..Default::default()
    };
    let probe_layout = LegacyHudLayout::compute(&ctx.space, &probe_input);
    bridge.belt_hover_open = belt_rows > 1
        && !covered_by_panel
        && ctx.space.point_to_legacy(cursor).is_some_and(|p| {
            probe_layout.belt_bottom_row_rect().contains(p)
                || (bridge.belt_hover_open && probe_layout.belt_visible_bounds().contains(p))
        });
    let belt_open = ctx.belt_pinned || bridge.belt_hover_open;

    let effective_cursor = if covered_by_panel {
        [-1.0, -1.0]
    } else {
        cursor
    };

    let hud_input = LegacyHudInput {
        life_cur: ctx.lower.life.current,
        life_max: ctx.lower.life.maximum.map(|m| m.get()),
        life_preview_frac: ctx.lower.life_preview,
        poisoned: ctx.lower.poisoned,
        always_show_life: ctx.lower.always_show_values || ctx.lower.always_show_life_value,

        mana_cur: ctx.lower.mana.current,
        mana_max: ctx.lower.mana.maximum.map(|m| m.get()),
        mana_preview_frac: ctx.lower.mana_preview,
        mana_drained: false,
        always_show_mana: ctx.lower.always_show_values || ctx.lower.always_show_mana_value,

        stamina_cur: ctx.lower.stamina.current,
        stamina_max: ctx.lower.stamina.maximum.map(|m| m.get()),
        stamina_fill: ctx.lower.stamina_fill,
        stamina_potion: ctx.lower.stamina_potion,

        running: ctx.lower.running,
        run_pressed: false,

        exp_frac: ctx.lower.experience,
        exp_points: ctx.lower.experience_points,

        stat_points,
        skill_points,
        new_quest: ctx.lower.new_quest,

        left_panel_open: ctx.lower.left_panel_open,
        right_panel_open: ctx.lower.right_panel_open,

        left_skill,
        right_skill,

        skill_select_open: ctx.skill_select.open,
        skill_select_choices: &skill_choices,
        skill_select_selected: ctx.skill_selected,

        belt_rows,
        belt_open,
        belt_items: &belt_items,
        belt_hotkeys: ctx.lower.belt_hotkeys,
        belt_column_counts: ctx.lower.belt_counts,

        mini_panel_open: bridge.mini_panel_open,
        multiplayer: ctx.multiplayer,
        mini_panel_pressed: None,

        durability_parts: ctx.durability_parts,
        top_right_lines: ctx.top_right_lines,

        cursor_screen: effective_cursor,
        mouse_down: !covered_by_panel && ui.input.down,
        mouse_pressed: !covered_by_panel && ui.input.pressed,
        mouse_released: !covered_by_panel && ui.input.released,
        right_pressed: !covered_by_panel && ctx.secondary_pressed,
        time_sec: ctx.time_sec,
    };

    let frame = draw_legacy_hud(&mut ui.list, &ctx.space, ui.assets.legacy(), files, &hud_input);

    let left_skill_rect = ctx.space.rect_to_screen(frame.layout.left_skill);
    let right_skill_rect = ctx.space.rect_to_screen(frame.layout.right_skill);

    let mut hud_events = HudEvents::default();
    let mut belt_intent = None;
    let mut pick = PickResult::default();
    let mut toggle_message_log = false;

    // Hover state for skill button tooltip and skill select flyout tooltip.
    match frame.hovered {
        Some(LegacyHudHit::LeftSkill) => {
            hud_events.skill_hover = Some((Side::Left, left_skill_rect));
        }
        Some(LegacyHudHit::RightSkill) => {
            hud_events.skill_hover = Some((Side::Right, right_skill_rect));
        }
        Some(LegacyHudHit::SkillSelectTile {
            skill_id, source, ..
        }) => {
            pick.hovered = Some((skill_id, source));
            pick.hovered_tile = frame
                .layout
                .skill_select_tiles
                .iter()
                .find(|t| t.skill_id == skill_id && t.source == source)
                .map(|t| ctx.space.rect_to_screen(t.rect));
        }
        _ => {}
    }

    // Left-click actions (on release, matching HD Ui::interact button semantics).
    if let Some(hit) = frame.clicked {
        ui.consumed = true;
        match hit {
            LegacyHudHit::MiniMenuToggle => {
                bridge.toggle_mini_panel();
            }
            LegacyHudHit::BeltSlot { slot, .. } => {
                let item_id = ctx.belt_state.item(slot).map(|i| i.id);
                belt_intent = Some(BeltIntent::Cell { slot, item_id });
            }
            LegacyHudHit::SkillSelectTile {
                side,
                skill_id,
                source,
            } => {
                pick.selected = Some((side, skill_id, source));
                pick.took_click = true;
            }
            other => {
                let (ev, msg_log) =
                    translate_hit_to_hud_events(other, left_skill_rect, right_skill_rect);
                hud_events.menu = ev.menu;
                hud_events.run_toggle |= ev.run_toggle;
                hud_events.left_skill |= ev.left_skill;
                hud_events.right_skill |= ev.right_skill;
                hud_events.stat_up |= ev.stat_up;
                hud_events.skill_up |= ev.skill_up;
                hud_events.quest_alert |= ev.quest_alert;
                hud_events.globe_toggle |= ev.globe_toggle;
                hud_events.life_globe_toggle |= ev.life_globe_toggle;
                hud_events.mana_globe_toggle |= ev.mana_globe_toggle;
                toggle_message_log |= msg_log;
            }
        }
    } else if frame.pressed.is_some() {
        ui.consumed = true;
        if matches!(frame.pressed, Some(LegacyHudHit::SkillSelectTile { .. })) {
            pick.took_click = true;
        }
    } else if ctx.skill_select.open.is_some() && !covered_by_panel && ui.input.pressed {
        // Clicking anywhere outside an open Skill Speedbar closes it.
        pick.closed = true;
    }

    // Right-click potion use on any visible belt slot (Shift feeds hireling).
    if let Some(LegacyHudHit::BeltSlot { slot, .. }) = frame.right_clicked {
        ui.consumed = true;
        if let Some(item) = ctx.belt_state.item(slot) {
            belt_intent = Some(BeltIntent::Use {
                slot,
                item_id: item.id,
                on_merc: ctx.shift_held,
            });
        }
    }

    LegacyHudStepResult {
        hud_events,
        belt_intent,
        pick,
        toggle_message_log,
        hovered: frame.hovered,
        over_hud: frame.covers_cursor,
        belt_open,
        layout: frame.layout,
    }
}

/// Pure translation from a clicked [`LegacyHudHit`] into `(HudEvents, toggle_message_log)`.
pub fn translate_hit_to_hud_events(
    hit: LegacyHudHit,
    left_skill_rect: Rect,
    right_skill_rect: Rect,
) -> (HudEvents, bool) {
    let mut ev = HudEvents::default();
    let mut toggle_message_log = false;
    match hit {
        LegacyHudHit::LifeGlobe => {
            ev.globe_toggle = true;
            ev.life_globe_toggle = true;
        }
        LegacyHudHit::ManaGlobe => {
            ev.globe_toggle = true;
            ev.mana_globe_toggle = true;
        }
        LegacyHudHit::LeftSkill => {
            ev.left_skill = true;
            ev.skill_hover = Some((Side::Left, left_skill_rect));
        }
        LegacyHudHit::RightSkill => {
            ev.right_skill = true;
            ev.skill_hover = Some((Side::Right, right_skill_rect));
        }
        LegacyHudHit::RunToggle => {
            ev.run_toggle = true;
        }
        LegacyHudHit::StatUp => {
            ev.stat_up = true;
        }
        LegacyHudHit::SkillUp => {
            ev.skill_up = true;
        }
        LegacyHudHit::QuestAlert => {
            ev.quest_alert = true;
        }
        LegacyHudHit::MiniMenuButton(btn) => {
            if let Some(menu) = btn.to_mini_menu() {
                ev.menu = Some(menu);
            } else {
                toggle_message_log = true;
            }
        }
        LegacyHudHit::SkillSelectTile { .. }
        | LegacyHudHit::StaminaBar
        | LegacyHudHit::ExpBar
        | LegacyHudHit::MiniMenuToggle
        | LegacyHudHit::MiniMenuBackground
        | LegacyHudHit::BeltSlot { .. }
        | LegacyHudHit::BottomBarBackground => {}
    }
    (ev, toggle_message_log)
}

/// Draws the classic `.dc6` gauntlet / `buysell.dc6` / carried item cursor onto `ui.top`
/// using `Tex::SheetNearest` whenever Legacy mode is active.
pub fn draw_cursor(
    bridge: &LegacyHudBridge,
    ui: &mut Ui<'_>,
    space: &LegacyUiSpace,
    cursor: &HandCursor,
    now: Instant,
    carried_item: Option<&CursorItemView>,
) -> Option<LegacyUiRect> {
    let files = ui.assets.files();
    let carried_invfile = carried_item
        .and_then(|item| item.art.as_deref())
        .and_then(|art| bridge.item_icons.resolve_invfile(files, art));
    let input = LegacyCursorInput {
        mode: cursor.mode(),
        cursor_screen: ui.input.cursor,
        hand_pose: cursor.hand_pose_now(now),
        use_static_gauntlet: false,
        carried_item_invfile: carried_invfile.as_deref(),
        carried_item_ethereal: carried_item.is_some_and(|i| i.ethereal),
    };
    draw_legacy_cursor(&mut ui.top, space, ui.assets.legacy(), files, &input)
}

/// Returns `true` when `cursor_screen` lies over any opaque part of `layout`.
#[inline]
pub fn hud_covers_screen(
    layout: &LegacyHudLayout,
    space: &LegacyUiSpace,
    cursor_screen: [f32; 2],
) -> bool {
    layout.covers_screen(space, cursor_screen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::legacy_hud::LegacyMiniMenuButton;
    use d2r_ui::playtest_hud::MiniMenu;

    #[test]
    fn translate_hit_maps_classic_targets_to_existing_hud_events() {
        let l = Rect::new(10.0, 20.0, 48.0, 48.0);
        let r = Rect::new(500.0, 20.0, 48.0, 48.0);

        let (ev, msg) = translate_hit_to_hud_events(LegacyHudHit::LeftSkill, l, r);
        assert!(ev.left_skill && !ev.right_skill && !msg);
        assert_eq!(ev.skill_hover, Some((Side::Left, l)));

        let (ev, msg) = translate_hit_to_hud_events(LegacyHudHit::RightSkill, l, r);
        assert!(ev.right_skill && !ev.left_skill && !msg);
        assert_eq!(ev.skill_hover, Some((Side::Right, r)));

        let (ev, _) = translate_hit_to_hud_events(LegacyHudHit::RunToggle, l, r);
        assert!(ev.run_toggle);

        let (ev, _) = translate_hit_to_hud_events(LegacyHudHit::StatUp, l, r);
        assert!(ev.stat_up);

        let (ev, _) = translate_hit_to_hud_events(LegacyHudHit::SkillUp, l, r);
        assert!(ev.skill_up);

        let (ev, _) = translate_hit_to_hud_events(LegacyHudHit::LifeGlobe, l, r);
        assert!(ev.globe_toggle && ev.life_globe_toggle && !ev.mana_globe_toggle);

        let (ev, _) = translate_hit_to_hud_events(LegacyHudHit::ManaGlobe, l, r);
        assert!(ev.globe_toggle && ev.mana_globe_toggle && !ev.life_globe_toggle);

        let (ev, msg) =
            translate_hit_to_hud_events(LegacyHudHit::MiniMenuButton(LegacyMiniMenuButton::Inventory), l, r);
        assert_eq!(ev.menu, Some(MiniMenu::Inventory));
        assert!(!msg);

        let (ev, msg) =
            translate_hit_to_hud_events(LegacyHudHit::MiniMenuButton(LegacyMiniMenuButton::MessageLog), l, r);
        assert_eq!(ev.menu, None);
        assert!(msg);
    }

    #[test]
    fn bridge_toggles_mini_panel_and_clears_transient_hover() {
        let mut bridge = LegacyHudBridge::new();
        assert!(!bridge.mini_panel_open);
        bridge.toggle_mini_panel();
        assert!(bridge.mini_panel_open);
        bridge.belt_hover_open = true;
        bridge.reset_transient();
        assert!(!bridge.belt_hover_open);
        assert!(bridge.mini_panel_open);
    }
}

