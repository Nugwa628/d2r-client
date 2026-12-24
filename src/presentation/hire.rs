//! The hire list, drawn with the installed `hiremenupanelhd.json` from the offers of the server's
//! 0x4E rows (`crate::wire::npc_services::HireOffer`) and the hire dialog state
//! (`crate::wire::hire_list::HireState`). Its clicks queue [`super::Action::Wire`] hire commands; the list,
//! the replace confirmation and the wait change only in the wire state.
//!
//! - **Shown** while `HireState::open` names an NPC (the NPC menu's Hire row; the NPC menu is hidden meanwhile).
//! - **Root** `HireMenuPanel`: `$LeftPanelRect` at `$LeftPanelAnchor`, the left panel's place.
//! - **Drawn:** `LeftBorderImage`, `BackgroundImage`, `LeftHinge`, the `Title`, `GoldIcon` + `GoldText`, the rows of
//!   `ListContainer` (`OptionTemplate`: `DialogBackground`, `HireName`, `HireLevel`, `Skill0..2`, `CostImage` +
//!   `HireCost`), `Selection` on the selected row, `NoHiresAlert` for an empty list, `CloseButton` and `Overlay`.
//! - **HYPOTHESIS.**
//!   - The `Title` names no text: the panel shows the NPC menu's `@NPCMenuHire` (as the trade panel's title is
//!     `@NPCMenuTrade`).
//!   - `GoldText` shows the carried gold (classic 0xD24 "Your Gold: %d", from `STAT_GOLD`).
//!   - `HireLevel` is its text (`@strchrlvl `) followed by the offer's level; `HireCost` groups thousands with a
//!     comma (the layout's `99,999` template).
//!   - The rows follow each other at the template's height from the container's top-left corner; rows below the
//!     container's height are clipped (the `ScrollBar` is not drawn).
//!   - `Selection` is centred on the selected row (its rect is the list's default place).
//!   - One click on a row activates it (`DialogMessage:HireMenuSelection`).
//!   - The replace confirmation is the installed `confirmationmodalhd.json` with the classic prompt 0xD18 and the
//!     transaction labels; the wait text 0xD19 shows in the same frame without buttons. Both block the list.
//! - **Tooltips.** The two `FocusableWidget`s `YourGoldTooltipWidget` (panel) and `GoldCostTooltipWidget` (each
//!   row's `CostContainer`) name no `tooltipString`; they show the installed strings
//!   `@HireMenuPanelYourGoldIconTooltip` / `@HireMenuPanelMercenaryGoldCostTooltip` (HYPOTHESIS: the widget names
//!   pair with these keys; a key the installed strings lack shows nothing). `CloseButton` shows its `@strClose`.
//!   Style: `TooltipStyle` (`options::tip_style`, no `tooltipStyle` override, so no delay). Not while a modal shows.
//! - **Esc** queues `CloseHireList` and leaves other panels open. During confirmation it chooses No (tentative),
//!   and while waiting it has no effect.
//! - **List size.** The server offers at most ten hirelings. Ten rows of 102 units fit in the 1021-unit
//!   `ListContainer`. The installed `ScrollBar` has a zero rect. Longer lists are clipped.
//! - **Description.** The installed `OptionTemplate` uses `Skill0..2` icons for the hireling's abilities.
//! - **Selection.** Mouse and keyboard share `HirePresenter::selected`. Moving within the list selects the row
//!   under the cursor or clears the selection over empty space. Up and Down move one row and play `cursor_pass`.
//!   Without a selection only Down selects the first row. Enter activates the selection like a click. Neither
//!   activation plays a sound. Left and Right are consumed with no effect (tentative). Confirmation and waiting
//!   dialogs block list controls. The confirmation dialog's own key handling remains unresolved.
//! - **UNRESOLVED.** The controller layout.

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::jsonc::{LRect, num, rect_of, xy_of};
use d2r_ui::style::style_of;
use d2r_ui::text::{HAlign, Style, VAlign};
use d2r_ui::ui::{Frames, Ui, id};
use d2r_ui::vendor_panel::transaction::ConfirmLayout;
use serde_json::Value;

use crate::wire::commands::WireCommand;
use crate::wire::hire_list::{HireState, text as hire_text};
use crate::wire::npc_services::HireOffer;
use crate::wire::strings::ClassicStrings;

pub(super) const LAYOUT: &str = "hiremenupanelhd.json";
/// The title (module HYPOTHESIS).
const TITLE: &str = "@NPCMenuHire";
/// `NoHiresAlert` text: "There are no Mercenaries left to hire." (classic 0xD25).
const NO_HIRES_FALLBACK: &str = "There are no Mercenaries left to hire.";

struct Label {
    rect: LRect,
    style: Style,
    text: String,
}

struct Image {
    at: [f32; 2],
    sheet: String,
}

pub(super) struct HireLayout {
    anchor: [f32; 2],
    rect: LRect,
    scale: f32,
    border: Option<Image>,
    images: Vec<Image>,
    title: Option<(LRect, Style)>,
    gold_icon: Option<Image>,
    gold_text: Label,
    no_hires: Label,
    list: LRect,
    row: LRect,
    slot: Option<Image>,
    name: Label,
    level: Label,
    skills: Vec<([f32; 2], f32, String)>,
    cost_box: [f32; 2],
    cost_image: Option<Image>,
    cost: Label,
    selection: Option<String>,
    close: (LRect, String, Frames, Option<String>),
    /// `@strClose` (the close button's `tooltipString`).
    close_tip: String,
    /// `YourGoldTooltipWidget` (panel coordinates) and `GoldCostTooltipWidget` (`CostContainer` coordinates).
    gold_tip: Option<LRect>,
    cost_tip: Option<LRect>,
    overlay: Option<Image>,
    confirm: Option<ConfirmLayout>,
}

fn label(a: &Assets, name: &str) -> Result<Label, String> {
    let f = a.fields(LAYOUT, name);
    let style = f
        .get("style")
        .filter(|s| s.is_object())
        .ok_or(format!("{LAYOUT}: {name} style"))?;
    Ok(Label {
        rect: rect_of(f.get("rect")),
        style: style_of(style),
        text: f
            .get("text")
            .and_then(Value::as_str)
            .map(|t| layout_text(a, t))
            .unwrap_or_default(),
    })
}

/// A layout text. A `@Key` with trailing spaces (`HireLevel`'s `@strchrlvl `) is resolved without them and keeps
/// them (HYPOTHESIS: the installed strings have no key with the space).
fn layout_text(a: &Assets, t: &str) -> String {
    let key = t.trim_end_matches(' ');
    format!("{}{}", a.text(key), &t[key.len()..])
}

fn image(a: &Assets, name: &str) -> Option<Image> {
    let f = a.fields(LAYOUT, name);
    Some(Image {
        at: xy_of(f.get("rect")),
        sheet: f.get("filename").and_then(Value::as_str)?.to_string(),
    })
}

impl HireLayout {
    pub(super) fn load(a: &Assets) -> Result<Self, String> {
        let root = a.fields(LAYOUT, "HireMenuPanel");
        if root.is_null() {
            return Err(format!("{LAYOUT}: HireMenuPanel not read"));
        }
        let rect = root.get("rect");
        let images = ["BackgroundImage", "LeftHinge"]
            .iter()
            .filter_map(|n| image(a, n))
            .collect();
        let title = a.fields(LAYOUT, "Title");
        let title = title
            .get("style")
            .filter(|s| s.is_object())
            .map(|s| (rect_of(title.get("rect")), style_of(s)));
        let skills = ["Skill0", "Skill1", "Skill2"]
            .iter()
            .filter_map(|n| {
                let f = a.fields(LAYOUT, n);
                let scale = num(f.get("rect").and_then(|r| r.get("scale"))).unwrap_or(1.);
                Some((
                    xy_of(f.get("rect")),
                    scale,
                    f.get("skillIconFilename").and_then(Value::as_str)?.to_string(),
                ))
            })
            .collect();
        let close = a.fields(LAYOUT, "CloseButton");
        let close_tip = close
            .get("tooltipString")
            .and_then(Value::as_str)
            .and_then(|k| installed_text(a, k))
            .unwrap_or_default();
        let focus = |n: &str| {
            let f = a.fields(LAYOUT, n);
            f.get("rect").filter(|r| r.is_object()).map(|r| rect_of(Some(r)))
        };
        let d = Frames::default();
        let frame = |k: &str, v: u32| num(close.get(k)).map_or(v, |n| n as u32);
        let close = (
            rect_of(close.get("rect")),
            close
                .get("filename")
                .and_then(Value::as_str)
                .ok_or(format!("{LAYOUT}: CloseButton filename"))?
                .to_string(),
            Frames {
                normal: frame("normalFrame", d.normal),
                pressed: frame("pressedFrame", d.pressed),
                disabled: frame("disabledFrame", d.disabled),
                hovered: frame("hoveredFrame", d.hovered),
            },
            close.get("sound").and_then(Value::as_str).map(str::to_string),
        );
        let confirm = ConfirmLayout::load(a)
            .map_err(|e| eprintln!("d2r-client presentation: hire confirmation: {e}"))
            .ok();
        Ok(HireLayout {
            anchor: xy_of(root.get("anchor")),
            rect: rect_of(rect),
            scale: num(rect.and_then(|r| r.get("scale"))).filter(|s| *s > 0.).unwrap_or(1.),
            border: image(a, "LeftBorderImage"),
            images,
            title,
            gold_icon: image(a, "GoldIcon"),
            gold_text: label(a, "GoldText")?,
            no_hires: label(a, "NoHiresAlert")?,
            list: rect_of(a.fields(LAYOUT, "ListContainer").get("rect")),
            row: rect_of(a.fields(LAYOUT, "OptionTemplate").get("rect")),
            slot: image(a, "DialogBackground"),
            name: label(a, "HireName")?,
            level: label(a, "HireLevel")?,
            skills,
            cost_box: xy_of(a.fields(LAYOUT, "CostContainer").get("rect")),
            cost_image: image(a, "CostImage"),
            cost: label(a, "HireCost")?,
            selection: image(a, "Selection").map(|i| i.sheet),
            close,
            close_tip,
            gold_tip: focus("YourGoldTooltipWidget"),
            cost_tip: focus("GoldCostTooltipWidget"),
            overlay: image(a, "Overlay"),
            confirm,
        })
    }
}

/// The installed string of a `@Key`, or None when the strings lack it.
fn installed_text(a: &Assets, key: &str) -> Option<String> {
    let t = a.text(key);
    (!t.is_empty() && t != key && !t.starts_with('@')).then_some(t)
}

const GOLD_TIP: &str = "@HireMenuPanelYourGoldIconTooltip";
const COST_TIP: &str = "@HireMenuPanelMercenaryGoldCostTooltip";

/// Thousands grouped with a comma (module HYPOTHESIS).
fn grouped(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// An installed classic string by id, or the fallback.
fn classic(id: u16, fallback: &str) -> String {
    ClassicStrings::installed().get(id).unwrap_or(fallback).to_string()
}

/// A key the open list takes (module note "Keys").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HireKey {
    Enter,
    Up,
    Down,
    /// Left or Right (taken without effect).
    Side,
}

/// Sound played when the selection changes.
const PASS_SOUND: &str = "cursor_pass";

pub struct HirePresenter {
    /// None: the installed layout could not be read (logged); the list is not drawn.
    layout: Option<HireLayout>,
    /// The Legacy view draws its own side border: the HD one would cover its life globe.
    pub legacy_border: bool,
    requests: Vec<super::Action>,
    /// The list box's selected row, shared by the mouse and the keys (module note "Keys").
    selected: Option<usize>,
    /// The cursor of the last drawn frame (a move inside the list re-selects).
    cursor: Option<[f32; 2]>,
    /// The name ids of the last drawn offers, in row order (the keys' activation).
    offer_ids: Vec<u16>,
    offer_request: Option<u64>,
    /// Sounds of the keys since the last frame, for its `sounds`.
    sounds: Vec<&'static str>,
}

impl HirePresenter {
    pub fn load(a: &Assets) -> Self {
        let layout = HireLayout::load(a)
            .map_err(|e| eprintln!("d2r-client presentation: hire list: {e}"))
            .ok();
        HirePresenter {
            layout,
            legacy_border: false,
            requests: Vec::new(),
            selected: None,
            cursor: None,
            offer_ids: Vec::new(),
            offer_request: None,
            sounds: Vec::new(),
        }
    }

    /// Enter or an arrow key while the list is open (module note "Keys"); returns true (the key is taken), false
    /// while the list is closed.
    pub fn key(&mut self, key: HireKey, state: &HireState) -> bool {
        if state.open.is_none() {
            return false;
        }
        if state.confirming.is_some() || state.waiting.is_some() {
            return true;
        }
        let n = self.offer_ids.len();
        match key {
            HireKey::Up => {
                if let Some(s) = self.selected.filter(|s| *s > 0 && *s <= n) {
                    self.selected = Some(s - 1);
                    self.sounds.push(PASS_SOUND);
                }
            }
            HireKey::Down => {
                let next = self.selected.map_or(0, |s| s + 1);
                if next < n {
                    self.selected = Some(next);
                    self.sounds.push(PASS_SOUND);
                }
            }
            HireKey::Enter => {
                if state.request == self.offer_request
                    && let Some(&name_id) = self.selected.and_then(|s| self.offer_ids.get(s))
                {
                    self.requests.push(super::Action::Wire(hire_command(name_id, self.offer_request, false)));
                }
            }
            HireKey::Side => {}
        }
        true
    }

    pub fn take_requests(&mut self) -> Vec<super::Action> {
        std::mem::take(&mut self.requests)
    }

    /// Esc while the list is open (module note): queues the classic dialog callback's command and returns true (the
    /// key is taken); false while the list is closed.
    pub fn escape(&mut self, state: &HireState) -> bool {
        if state.open.is_none() {
            return false;
        }
        if state.confirming.is_some() {
            self.requests.push(super::Action::Wire(WireCommand::HireCancel));
        } else if state.waiting.is_none() {
            self.requests.push(super::Action::Wire(WireCommand::CloseHireList));
        }
        true
    }

    /// Draws the list while it is open; returns its screen rect (the world click path skips it), or None.
    /// `skill_icon`: the `HrSkillIcon` frame of a skill id (`Tables::hireling_icon`).
    pub fn draw(
        &mut self,
        u: &mut Ui<'_>,
        state: &HireState,
        offers: &[HireOffer],
        gold: Option<u32>,
        skill_icon: &dyn Fn(u16) -> Option<u32>,
    ) -> Option<Rect> {
        let l = self.layout.as_ref()?;
        if state.open.is_none() {
            self.selected = None;
            self.cursor = None;
            self.offer_ids.clear();
            return None;
        }
        u.sounds.extend(self.sounds.drain(..).map(str::to_string));
        if self.offer_request != state.request {
            self.selected = None;
        }
        self.offer_request = state.request;
        self.offer_ids = offers.iter().map(|o| o.name_id).collect();
        if self.selected.is_some_and(|s| s >= offers.len()) {
            self.selected = None;
        }
        let moved = self.cursor != Some(u.input.cursor);
        self.cursor = Some(u.input.cursor);
        let o = u.anchored(l.anchor, [l.rect.x, l.rect.y]);
        let output_scale = u.scale;
        let s = output_scale * l.scale;
        u.scale = s;
        let at = |r: LRect| Rect::new(o[0] + r.x * s, o[1] + r.y * s, r.w * s, r.h * s);
        let pt = |p: [f32; 2]| [o[0] + p[0] * s, o[1] + p[1] * s];
        let bounds = Rect::new(o[0], o[1], l.rect.w * s, l.rect.h * s);
        // A modal (confirmation or wait) takes the input; the list under it is drawn without clicks.
        let modal = state.confirming.is_some() || state.waiting.is_some();
        u.interact(id(&["hire", "click_catcher"]), bounds, true);
        for i in l.border.iter().filter(|_| !self.legacy_border).chain(&l.images) {
            u.image(&i.sheet, 0, pt(i.at), [1.; 4]);
        }
        if let Some((r, style)) = &l.title {
            let title = u.assets.text(TITLE);
            u.text(&title, style, at(*r));
        }
        if let Some(i) = &l.gold_icon {
            u.image(&i.sheet, 0, pt(i.at), [1.; 4]);
        }
        u.text(
            &gold.map(|g| grouped(g.into())).unwrap_or_default(),
            &l.gold_text.style,
            at(l.gold_text.rect),
        );
        if offers.is_empty() {
            u.text(
                &classic(hire_text::NO_HIRES, NO_HIRES_FALLBACK),
                &l.no_hires.style,
                at(l.no_hires.rect),
            );
        }
        let list = at(l.list);
        u.push_clip(list);
        let mut hovered = None;
        let mut selected_row = None;
        let mut cost_tip = None;
        for (i, offer) in offers.iter().enumerate() {
            let row = Rect::new(
                list.x + l.row.x * s,
                list.y + (l.row.y + i as f32 * l.row.h) * s,
                l.row.w * s,
                l.row.h * s,
            );
            if row.y >= list.bottom() {
                break;
            }
            let rel = |r: LRect| Rect::new(row.x + r.x * s, row.y + r.y * s, r.w * s, r.h * s);
            if let Some(slot) = &l.slot {
                u.image(
                    &slot.sheet,
                    0,
                    [row.x + slot.at[0] * s, row.y + slot.at[1] * s],
                    [1.; 4],
                );
            }
            u.text(offer.name.as_deref().unwrap_or(""), &l.name.style, rel(l.name.rect));
            if let Some(m) = &offer.stats {
                u.text(
                    &format!("{}{}", l.level.text, m.level),
                    &l.level.style,
                    rel(l.level.rect),
                );
                for ((p, scale, sheet), skill) in l.skills.iter().zip(&m.skills) {
                    if let (Some(frame), Some(sh)) = (skill_icon(*skill), u.sheet(sheet)) {
                        let dst = Rect::new(
                            row.x + p[0] * s,
                            row.y + p[1] * s,
                            u.px(sh.frame_w as f32 * scale),
                            u.px(sh.h as f32 * scale),
                        );
                        u.image_in(&sh, frame, dst, [1.; 4]);
                    }
                }
                let cost_origin = [row.x + l.cost_box[0] * s, row.y + l.cost_box[1] * s];
                if let Some(c) = &l.cost_image {
                    u.image(
                        &c.sheet,
                        0,
                        [cost_origin[0] + c.at[0] * s, cost_origin[1] + c.at[1] * s],
                        [1.; 4],
                    );
                }
                let r = l.cost.rect;
                u.text(
                    &grouped(m.cost.into()),
                    &l.cost.style,
                    Rect::new(cost_origin[0] + r.x * s, cost_origin[1] + r.y * s, r.w * s, r.h * s),
                );
                if let Some(r) = l.cost_tip {
                    let area = Rect::new(cost_origin[0] + r.x * s, cost_origin[1] + r.y * s, r.w * s, r.h * s);
                    if area.contains(u.input.cursor) && list.contains(u.input.cursor) {
                        cost_tip = Some((i, area));
                    }
                }
            }
            if !modal && u.interact(id(&["hire", "row", &i.to_string()]), row, true).clicked {
                self.requests
                    .push(super::Action::Wire(hire_command(offer.name_id, state.request, false)));
            }
            if row.contains(u.input.cursor) {
                hovered = Some(i);
            }
            if self.selected == Some(i) {
                selected_row = Some(row);
            }
        }
        // Moving within the list selects the hovered row or clears the selection over empty space.
        if moved && !modal && list.contains(u.input.cursor) && hovered != self.selected {
            self.selected = hovered;
            selected_row = hovered.map(|i| {
                Rect::new(list.x + l.row.x * s, list.y + (l.row.y + i as f32 * l.row.h) * s, l.row.w * s, l.row.h * s)
            });
        }
        if let (Some(row), Some(sel), false) = (selected_row, &l.selection, modal) {
            let size = u.sheet_px(sel);
            u.image(
                sel,
                0,
                [row.x + (row.w - size[0]) * 0.5, row.y + (row.h - size[1]) * 0.5],
                [1.; 4],
            );
        }
        u.pop_clip();
        if let Some(ov) = &l.overlay {
            u.image(&ov.sheet, 0, pt(ov.at), [1.; 4]);
        }
        // The tooltips (module note), drawn on the top layer; none while a modal shows.
        if !modal {
            let tip = d2r_ui::options::tip_style(u, &Value::Null);
            if let (Some(r), Some(text)) = (l.gold_tip, installed_text(u.assets, GOLD_TIP)) {
                u.tooltip(id(&["hire", "gold_tip"]), at(r), &text, &tip);
            }
            if let (Some((i, area)), Some(text)) = (cost_tip, installed_text(u.assets, COST_TIP)) {
                u.tooltip(id(&["hire", "cost_tip", &i.to_string()]), area, &text, &tip);
            }
            let (r, sheet, ..) = &l.close;
            let size = u.sheet_px(sheet);
            let c = at(*r);
            u.tooltip(id(&["hire", "close_tip"]), Rect::new(c.x, c.y, size[0], size[1]), &l.close_tip, &tip);
        }
        let (r, sheet, frames, sound) = &l.close;
        let c = at(*r);
        let plain = Style {
            h: HAlign::Center,
            ..l.name.style
        };
        if u.button(
            "hire_close",
            sheet,
            *frames,
            [c.x, c.y],
            "",
            &plain,
            !modal,
            false,
            sound.as_deref(),
        )
        .clicked
        {
            self.requests.push(super::Action::Wire(WireCommand::CloseHireList));
        }
        u.scale = output_scale;
        if let Some(cl) = &l.confirm {
            if let Some(name_id) = state.confirming {
                draw_modal(
                    &mut self.requests,
                    u,
                    cl,
                    &classic(hire_text::REPLACE, "This Mercenary will replace your current one."),
                    Some((name_id, state.request)),
                );
            } else if state.waiting.is_some() {
                draw_modal(
                    &mut self.requests,
                    u,
                    cl,
                    &classic(hire_text::WAITING, "Waiting for confirmation of transaction..."),
                    None,
                );
            }
        }
        Some(bounds)
    }
}

fn hire_command(name_id: u16, request: Option<u64>, confirmed: bool) -> WireCommand {
    match (request, confirmed) {
        (Some(request), confirmed) => WireCommand::HireFromList { name_id, request, confirmed },
        (None, true) => WireCommand::HireConfirmed { name_id },
        (None, false) => WireCommand::Hire { name_id },
    }
}

/// The installed confirmation frame with the prompt; Yes / No when `confirm` names the offer.
fn draw_modal(
    requests: &mut Vec<super::Action>,
    u: &mut Ui<'_>,
    layout: &ConfirmLayout,
    prompt: &str,
    confirm: Option<(u16, Option<u64>)>,
) {
    let origin = u.anchored(layout.anchor, layout.frame.at);
    let size = u.sheet_px(&layout.frame.sheet);
    u.interact(
        id(&["hire", "modal"]),
        Rect::new(origin[0], origin[1], size[0], size[1]),
        true,
    );
    u.image(&layout.frame.sheet, layout.frame.frame, origin, [1.; 4]);
    layout.draw_prompt(u, origin, prompt);
    let Some((name_id, request)) = confirm else { return };
    for (b, wid, yes) in [
        (&layout.confirm, "hire/confirm", true),
        (&layout.dismiss, "hire/dismiss", false),
    ] {
        let at = [origin[0] + u.px(b.at[0]), origin[1] + u.px(b.at[1])];
        let label = u.assets.text(&b.text);
        let style = b.style.clone().align(HAlign::Center, VAlign::Center);
        if u.button(wid, &b.sheet, b.frames, at, &label, &style, true, false, None)
            .clicked
        {
            let command = if yes {
                hire_command(name_id, request, true)
            } else {
                WireCommand::HireCancel
            };
            requests.push(super::Action::Wire(command));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::hire_list::RolledMerc;

    #[test]
    fn wire_hire_cost_groups_thousands() {
        assert_eq!(
            (
                grouped(0),
                grouped(999),
                grouped(1000),
                grouped(99_999),
                grouped(1_234_567)
            ),
            (
                "0".into(),
                "999".into(),
                "1,000".into(),
                "99,999".into(),
                "1,234,567".into()
            )
        );
    }

    pub(in super::super) fn offers() -> Vec<HireOffer> {
        let merc = |level, cost, skills: Vec<u16>| RolledMerc {
            row: 1,
            class: 271,
            level,
            hp: 873,
            strength: 150,
            dexterity: 229,
            defense: 751,
            cost,
            experience: 0,
            damage_min: 1,
            damage_max: 3,
            hire_desc: "strhirespecial2".into(),
            skills,
        };
        vec![
            HireOffer {
                name_id: 0x0D59,
                seed: 0x66DF8539,
                name: Some("Kyoko".into()),
                stats: Some(merc(95, 31_200, vec![8, 11])),
            },
            HireOffer {
                name_id: 0x0D5A,
                seed: 1,
                name: Some("Liene".into()),
                stats: Some(merc(93, 30_000, vec![10])),
            },
        ]
    }

    /// Needs the installed game files; skipped without them.
    #[test]
    fn wire_hire_panel_draws_the_installed_layout() {
        use d2r_ui::assets::GameReader;
        use d2r_ui::options::store::{MemBackend, Store};
        let reader = GameReader::new().expect("the installed game files");
        let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::load(
            Box::new(MemBackend::default()),
            |_| None,
        )));
        let mut overlay = super::super::window::configured_overlay(Box::new(reader), settings).expect("overlay");
        let mut p = HirePresenter::load(&overlay.assets);
        let l = p.layout.as_ref().expect("installed hiremenupanelhd.json");
        assert_eq!((l.list.x, l.list.y, l.row.h, l.close.0.x), (155., 167., 102., 1075.));
        assert_eq!(l.skills.len(), 3);
        assert!(l.confirm.is_some(), "installed confirmationmodalhd.json");
        assert_eq!(l.level.text, "Level ");
        let (layout_w, layout_h) = (l.rect.w, l.rect.h);
        let offers = offers();
        let open = HireState {
            open: Some(9),
            ..Default::default()
        };
        let (w, h) = (1920u32, 1080u32);
        let icon = |s: u16| Some(u32::from(s % 4));
        let mut bounds = None;
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            bounds = p.draw(u, &open, &offers, Some(123_456), &icon)
        });
        let bounds = bounds.expect("drawn while open");
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
        let inked = rgba.chunks(4).filter(|p| p[3] > 0).count();
        assert!(inked > 100_000, "the panel background is drawn ({inked} pixels)");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("hire_panel_1920x1080.rgba");
            std::fs::write(&path, &rgba).expect("dump");
            eprintln!("wire_hire_panel: wrote {}", path.display());
        }
        let (kx, ky) = (bounds.w / layout_w, bounds.h / layout_h);
        let click =
            |overlay: &mut d2r_ui::overlay::Overlay, p: &mut HirePresenter, state: &HireState, x: f32, y: f32| {
                for (pressed, released) in [(true, false), (false, true)] {
                    let input = d2r_ui::ui::Input {
                        cursor: [bounds.x + x * kx, bounds.y + y * ky],
                        down: pressed,
                        pressed,
                        released,
                        ..Default::default()
                    };
                    let _ = overlay.custom(&input, w, h, |u| {
                        p.draw(u, state, &offers, Some(123_456), &icon);
                    });
                }
                p.take_requests()
            };
        // The second row (list top 167 + 102 + half a row) activates its offer; Close closes the list.
        assert_eq!(
            click(&mut overlay, &mut p, &open, 600., 167. + 102. + 51.),
            vec![super::super::Action::Wire(WireCommand::Hire { name_id: 0x0D5A })]
        );
        assert_eq!(
            click(&mut overlay, &mut p, &open, 1075. + 20., 9. + 20.),
            vec![super::super::Action::Wire(WireCommand::CloseHireList)]
        );
        // While the replace confirmation is open the rows take no clicks.
        let confirming = HireState {
            open: Some(9),
            confirming: Some(0x0D59),
            ..Default::default()
        };
        assert_eq!(click(&mut overlay, &mut p, &confirming, 600., 167. + 51.), vec![]);
        // Esc: the list closes (classic dialog callback); with the confirmation open it takes its No; during the
        // wait it is only taken; closed, it is not taken.
        assert!(p.escape(&open));
        assert!(p.escape(&confirming));
        let waiting = HireState { open: Some(9), waiting: Some((0x0D59, 0)), ..Default::default() };
        assert!(p.escape(&waiting));
        assert!(!p.escape(&HireState::default()));
        assert_eq!(
            p.take_requests(),
            vec![
                super::super::Action::Wire(WireCommand::CloseHireList),
                super::super::Action::Wire(WireCommand::HireCancel)
            ]
        );
        // The tooltips: the installed keys resolve, and hovering each area draws one top-layer box.
        let l = p.layout.as_ref().unwrap();
        assert_eq!(l.close_tip, overlay.assets.text("@strClose"));
        let (gold_tip, cost_tip) = (l.gold_tip.expect("YourGoldTooltipWidget"), l.cost_tip.expect("GoldCostTooltipWidget"));
        assert_eq!((gold_tip.x, gold_tip.y, gold_tip.w, gold_tip.h), (422., 1281., 322., 57.));
        assert_eq!((cost_tip.x, cost_tip.y, cost_tip.w, cost_tip.h), (4., 5., 180., 51.));
        for key in [GOLD_TIP, COST_TIP] {
            assert!(installed_text(&overlay.assets, key).is_some(), "{key} in the installed strings");
        }
        let cost_box = l.cost_box;
        let boxes = |overlay: &mut d2r_ui::overlay::Overlay, p: &mut HirePresenter, x: f32, y: f32| {
            let input = d2r_ui::ui::Input { cursor: [bounds.x + x * kx, bounds.y + y * ky], ..Default::default() };
            let mut white = 0;
            let _ = overlay.custom(&input, w, h, |u| {
                p.draw(u, &open, &offers, Some(123_456), &icon);
                white = u.top.quads.iter().filter(|q| matches!(q.tex, d2r_ui::draw::Tex::White)).count();
            });
            white
        };
        assert_eq!(boxes(&mut overlay, &mut p, 422. + 100., 1281. + 20.), 1, "your gold");
        assert_eq!(
            boxes(&mut overlay, &mut p, 155. + cost_box[0] + 4. + 60., 167. + cost_box[1] + 5. + 20.),
            1,
            "the first row's cost"
        );
        assert_eq!(boxes(&mut overlay, &mut p, 1075. + 20., 9. + 20.), 1, "close");
        assert_eq!(boxes(&mut overlay, &mut p, 600., 900.), 0, "no tooltip area");
        let _ = p.take_requests();
        // Keys (module note "Keys"): Down from no selection selects the first row, Up stops at the first row, Enter
        // activates the selected row; a mouse move over a row selects it; modal and closed states.
        let still = |overlay: &mut d2r_ui::overlay::Overlay, p: &mut HirePresenter, state: &HireState| {
            let input = d2r_ui::ui::Input { cursor: [bounds.x + 600. * kx, bounds.y + 900. * ky], ..Default::default() };
            let mut sounds = Vec::new();
            let _ = overlay.custom(&input, w, h, |u| {
                p.draw(u, state, &offers, Some(123_456), &icon);
                sounds = u.sounds.clone();
            });
            sounds
        };
        // The cursor leaves the rows (inside the list box): no selection.
        let _ = still(&mut overlay, &mut p, &open);
        assert_eq!(p.selected, None);
        assert!(p.key(HireKey::Up, &open));
        assert_eq!(p.selected, None, "Up without a selection");
        assert!(p.key(HireKey::Down, &open) && p.key(HireKey::Down, &open));
        assert_eq!(p.selected, Some(1));
        assert!(p.key(HireKey::Down, &open));
        assert_eq!(p.selected, Some(1), "the last row");
        assert!(p.key(HireKey::Up, &open) && p.key(HireKey::Up, &open));
        assert_eq!(p.selected, Some(0), "the first row");
        // The cursor did not move: the frame keeps the key selection and carries the three moves' pass sounds.
        assert_eq!(still(&mut overlay, &mut p, &open), vec![PASS_SOUND.to_string(); 3]);
        assert_eq!(p.selected, Some(0));
        assert!(p.key(HireKey::Side, &open) && p.key(HireKey::Enter, &open));
        assert_eq!(p.take_requests(), vec![super::super::Action::Wire(WireCommand::Hire { name_id: offers[0].name_id })]);
        // A mouse move onto the second row selects it; Enter activates it.
        let _ = boxes(&mut overlay, &mut p, 600., 167. + 102. + 51.);
        assert_eq!(p.selected, Some(1));
        assert!(p.key(HireKey::Enter, &open));
        assert_eq!(p.take_requests(), vec![super::super::Action::Wire(WireCommand::Hire { name_id: 0x0D5A })]);
        // The confirmation and the wait take the keys without effect; a closed list does not take them.
        assert!(p.key(HireKey::Enter, &confirming) && p.key(HireKey::Down, &waiting));
        assert!(p.take_requests().is_empty() && p.selected == Some(1));
        assert!(!p.key(HireKey::Enter, &HireState::default()));
        // Closed: nothing is drawn.
        let mut shown = None;
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            shown = p.draw(u, &HireState::default(), &offers, None, &icon)
        });
        assert!(shown.is_none() && out.list.quads.is_empty());
    }
}
