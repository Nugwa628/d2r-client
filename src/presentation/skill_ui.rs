//! Draws the skill tooltips (Skill Tree node, skill bar picker tile), the weapon swap tab hover text and
//! picks the weapon swap cue. The lines come from `super::skill_desc`; this module only lays them out.
//!
//! Host (window, skillui HOOK lines):
//! - [`tree_tip`] for the tree's painted hover target (falls back to the older title / description tooltip only
//!   while the snapshot has no confirmed inputs, e.g. the offline preview);
//! - [`picker_tip`] after the skill picker draw (its `PickResult::hovered_tile`);
//! - [`swap_tip`] for `InventoryPanel::hovered_swap_tab`;
//! - [`SwapCue::frame`] once per frame with the snapshot's confirmed weapon set: its sound name joins the frame's UI
//!   sounds (`crate::ui_sounds`).
//!
//! Unusable skills have red tooltips ([`tip_rows`]). HUD buttons check town restrictions and requirements
//! (`crate::ui::skill_use::Rule::unusable`). The picker checks only requirements
//! (`Rule::requirements_only`). It is unclear whether D2R counts missing mana in the picker.
//!
//! - Centre the shared item description box above the hovered swap tab or picker tile, inside the screen.
//!   Centre the tree tooltip on the hovered icon and extend it downward. Its top is assumed to follow the pointer.
//! - Compose the swap text from keybinds.json `Cfgswapweapons` ("Swap Weapons") and ui.json `minipanelspecial`
//!   (" (%s)") with the bound key name. These keys are tentative because the tabs have no tooltip field.
//! - Swap cue: installed sounds.txt row `cursor_swap_weapon_hd` (`sfx/cursor-ui_hd`,
//!   `cursor\cursor_swap_weapon_hd.flac`); played once when the server-confirmed weapon set changes (never on the
//!   join's first set). The cue and timing are tentative. There is no swap animation mode in plrmode.txt.

use d2r_ui::draw::Rect;
use d2r_ui::inventory::WeaponSet;
use d2r_ui::item_tooltip::{self, Line, Look, Tint};
use d2r_ui::playtest_hud::PickResult;
use d2r_ui::skill_tree_panel::SkillHover;
use d2r_ui::text::Style;
use d2r_ui::ui::Ui;

use super::skill_desc::{SkillDescTable, TipKind, TipLine};
use super::{SkillsView, Snapshot};

pub(super) const SWAP_SOUND: &str = "cursor_swap_weapon_hd";

/// Skill Tree node tooltip. Requires confirmed inputs and an installed description.
pub fn tree_tip(ui: &mut Ui<'_>, table: &SkillDescTable, snapshot: &Snapshot, target: SkillHover) -> Option<Rect> {
    let inputs = snapshot.skills.as_deref()?.desc_inputs.as_ref()?;
    let lines = table.lines(inputs, target.skill_id, TipKind::Tree)?;
    // Extend the box down over the panel and HUD. Assume its top follows the pointer inside the icon
    // and falls back to the icon centre outside it.
    let icon = target.icon;
    let [cx, cy] = ui.input.cursor;
    let inside = cx >= icon.x && cx <= icon.x + icon.w && cy >= icon.y && cy <= icon.y + icon.h;
    let top = if inside { cy } else { icon.y + icon.h * 0.5 };
    draw_lines(ui, icon, Some(top), &lines, false)
}

/// The tooltip kind of a picker tile: an item-owned (charged) skill or a book / scroll quantity skill is an item
/// tooltip, the character's own skill the skill bar tooltip.
pub(super) fn picker_kind(view: &SkillsView, id: u16, source: Option<u32>) -> TipKind {
    match view.selectable.iter().find(|s| s.id == id && s.source == source) {
        Some(s) if s.source.is_some() || s.quantity.is_some() => TipKind::Item { rank: s.charge_rank, quantity: s.quantity },
        _ => TipKind::Bar,
    }
}

/// Picker tile tooltip. A true `red` means the skill cannot be used.
pub fn picker_tip(ui: &mut Ui<'_>, table: &SkillDescTable, snapshot: &Snapshot, pick: &PickResult, red: bool) -> Option<Rect> {
    let ((id, source), anchor) = (pick.hovered?, pick.hovered_tile?);
    let view = snapshot.skills.as_deref()?;
    let kind = picker_kind(view, id, source);
    let fallback = Default::default();
    let inputs = match (view.desc_inputs.as_ref(), kind) {
        (Some(inputs), _) => inputs,
        (None, TipKind::Item { .. }) => &fallback,
        (None, _) => return None,
    };
    let lines = table.lines(inputs, id, kind)?;
    draw_lines(ui, anchor, None, &lines, red)
}

/// Hovering either skill button shows the confirmed skill for that hand (`id` and item source).
/// The tooltip uses the picker tile's lines and sits just above the button. Placement is tentative.
/// A true `red` means the skill cannot be used here.
pub fn button_tip(ui: &mut Ui<'_>, table: &SkillDescTable, snapshot: &Snapshot, id: u16, source: Option<u32>, anchor: Rect, red: bool) -> Option<Rect> {
    let pick = PickResult { hovered: Some((id, source)), hovered_tile: Some(anchor), ..Default::default() };
    picker_tip(ui, table, snapshot, &pick, red)
}

/// Weapon swap tab tooltip. Omit the binding when `key` is absent.
pub fn swap_tip(ui: &mut Ui<'_>, anchor: Rect, key: Option<&str>) -> Option<Rect> {
    let text = swap_text(&|k| ui.assets.strings.get(k).cloned(), key)?;
    let look = Look::from_assets(ui.assets);
    item_tooltip::draw(ui, &look, anchor, &[Line::new(text, Tint::Default)])
}

pub(super) fn swap_text(strings: &dyn Fn(&str) -> Option<String>, key: Option<&str>) -> Option<String> {
    let name = strings("Cfgswapweapons")?;
    Some(match (key.filter(|k| !k.trim().is_empty()), strings("minipanelspecial")) {
        (Some(key), Some(suffix)) => format!("{name}{}", suffix.replacen("%s", key, 1)),
        _ => name,
    })
}

/// The confirmed weapon set of the previous frame, for the swap cue.
#[derive(Debug, Default)]
pub struct SwapCue {
    last: Option<WeaponSet>,
}

impl SwapCue {
    /// The cue of this frame: the sounds.txt name when the confirmed set changed from one known set to the other.
    pub fn frame(&mut self, now: Option<WeaponSet>) -> Option<&'static str> {
        let changed = matches!((self.last, now), (Some(a), Some(b)) if a != b);
        self.last = now;
        changed.then_some(SWAP_SOUND)
    }

    /// The set of the previous frame.
    pub(crate) fn last(&self) -> Option<WeaponSet> {
        self.last
    }
}

/// The rows' text colours: every row red for an unusable skill (module note), else each row's own.
pub(crate) fn tip_rows(lines: &[TipLine], red: bool) -> Vec<TipLine> {
    lines.iter().map(|l| TipLine { tint: if red { Tint::Red } else { l.tint }, ..l.clone() }).collect()
}

fn layout_lines(ui: &Ui<'_>, anchor: Rect, top: Option<f32>, lines: &[TipLine], red: bool) -> Option<(Look, Vec<Line<'static>>, Rect)> {
    let lines = &tip_rows(lines, red)[..];
    let mut look = Look::from_assets(ui.assets);
    let ratio = ui.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT;
    let vp = ui.viewport();
    let pad = look.padding.map(|p| ui.px(p * ratio));
    let width = vp.w - (pad[0] + pad[2]);
    let height = vp.h - (pad[1] + pad[3]);
    if width <= 0. || height <= 0. || lines.is_empty() {
        return None;
    }
    let mut font = look.font;
    font.size *= ratio;
    let longest_word = lines
        .iter()
        .flat_map(|l| l.text.split_whitespace())
        .map(|w| ui.text_width(w, &font))
        .fold(0f32, f32::max);
    if longest_word > width {
        let shrink = width / longest_word;
        look.font.size *= shrink;
        font.size = look.font.size * ratio;
    }
    let mut rows = fit_rows(ui, &font, width, lines);
    let text_height = ui.line_h(&font) * item_tooltip::rows(&rows).len() as f32;
    if text_height > height {
        let shrink = height / text_height;
        look.font.size *= shrink;
        font.size = look.font.size * ratio;
        rows = fit_rows(ui, &font, width, lines);
    }
    let anchor = match top {
        Some(top) => {
            let box_h = ui.line_h(&font) * item_tooltip::rows(&rows).len() as f32 + pad[1] + pad[3];
            let clamped_top = top.clamp(vp.y, (vp.bottom() - box_h).max(vp.y));
            Rect::new(anchor.x, clamped_top + box_h, anchor.w, 0.)
        }
        None => anchor,
    };
    Some((look, rows, anchor))
}

fn draw_lines(ui: &mut Ui<'_>, anchor: Rect, top: Option<f32>, lines: &[TipLine], red: bool) -> Option<Rect> {
    let (look, rows, anchor) = layout_lines(ui, anchor, top, lines, red)?;
    item_tooltip::draw(ui, &look, anchor, &rows)
}

fn fit_rows(ui: &Ui<'_>, style: &Style, width: f32, lines: &[TipLine]) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for line in lines {
        if ui.text_width(&line.text, style) <= width {
            rows.push(Line::new(line.text.clone(), line.tint));
            continue;
        }
        let mut pending = String::new();
        for word in line.text.split_whitespace() {
            let joined = if pending.is_empty() { word.to_owned() } else { format!("{pending} {word}") };
            if !pending.is_empty() && ui.text_width(&joined, style) > width {
                rows.push(Line::new(std::mem::replace(&mut pending, word.to_owned()), line.tint));
            } else {
                pending = joined;
            }
        }
        if !pending.is_empty() {
            rows.push(Line::new(pending, line.tint));
        }
    }
    rows
}

#[cfg(test)]
mod gpu_dump;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn swap_text_matches_ref_24() {
        let strings: HashMap<&str, &str> = [("Cfgswapweapons", "Swap Weapons"), ("minipanelspecial", " (%s)")].into();
        let get = |k: &str| strings.get(k).map(|s| s.to_string());
        assert_eq!(swap_text(&get, Some("Q")).as_deref(), Some("Swap Weapons (Q)"));
        assert_eq!(swap_text(&get, None).as_deref(), Some("Swap Weapons"));
        assert_eq!(swap_text(&|_| None, Some("Q")), None);
    }

    #[test]
    fn swap_cue_plays_on_confirmed_changes_only() {
        let mut cue = SwapCue::default();
        assert_eq!(cue.frame(None), None);
        assert_eq!(cue.frame(Some(WeaponSet::One)), None, "the join's first set is silent");
        assert_eq!(cue.frame(Some(WeaponSet::One)), None);
        assert_eq!(cue.frame(Some(WeaponSet::Two)), Some(SWAP_SOUND));
        assert_eq!(cue.frame(None), None);
        assert_eq!(cue.frame(Some(WeaponSet::One)), None, "a snapshot gap does not count as a change");
    }

    #[test]
    fn picker_kind_by_owner_and_quantity() {
        use super::super::SelectableSkill;
        let view = SkillsView {
            selectable: vec![
                SelectableSkill { id: 59, quantity: None, source: None, charge_rank: None },
                SelectableSkill { id: 218, quantity: Some(2), source: None, charge_rank: None },
                SelectableSkill { id: 54, quantity: Some(30), source: Some(0x44), charge_rank: Some(7) },
            ],
            ..Default::default()
        };
        assert_eq!(picker_kind(&view, 59, None), TipKind::Bar);
        assert_eq!(picker_kind(&view, 218, None), TipKind::Item { rank: None, quantity: Some(2) });
        assert_eq!(picker_kind(&view, 54, Some(0x44)), TipKind::Item { rank: Some(7), quantity: Some(30) });
    }

    fn synthetic_box_font() -> Vec<u8> {
        fn be16(v: &mut Vec<u8>, x: u16) {
            v.extend(x.to_be_bytes());
        }
        fn be32(v: &mut Vec<u8>, x: u32) {
            v.extend(x.to_be_bytes());
        }
        let mut glyf = Vec::new();
        for x in [1u16, 100, 0, 600, 700, 3, 0] {
            be16(&mut glyf, x);
        }
        glyf.extend([1u8; 4]);
        for x in [100i16, 0, 500, 0, 0, 700, 0, -700] {
            be16(&mut glyf, x as u16);
        }
        let mut loca = Vec::new();
        for x in [0u16, 0, (glyf.len() / 2) as u16] {
            be16(&mut loca, x);
        }
        let mut head = Vec::new();
        for x in [0x0001_0000u32, 0, 0, 0x5F0F_3CF5] {
            be32(&mut head, x);
        }
        for x in [0u16, 1000] {
            be16(&mut head, x);
        }
        head.extend([0u8; 16]);
        for x in [100i16, 0, 600, 700] {
            be16(&mut head, x as u16);
        }
        for x in [0u16, 8, 2, 0, 0] {
            be16(&mut head, x);
        }
        let mut hhea = Vec::new();
        be32(&mut hhea, 0x0001_0000);
        for x in [800i16, -200, 0, 700, 0, 0, 600, 1, 0, 0, 0, 0, 0, 0, 0, 2] {
            be16(&mut hhea, x as u16);
        }
        let mut hmtx = Vec::new();
        for x in [700u16, 0, 700, 100] {
            be16(&mut hmtx, x);
        }
        let mut maxp = Vec::new();
        be32(&mut maxp, 0x0001_0000);
        for x in [2u16, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0] {
            be16(&mut maxp, x);
        }
        let mut cmap = Vec::new();
        for x in [0u16, 1, 3, 1] {
            be16(&mut cmap, x);
        }
        be32(&mut cmap, 12);
        for x in [4u16, 222, 0, 4, 4, 1, 0, 0x7E, 0xFFFF, 0, 0x20, 0xFFFF, 0, 1, 4, 0] {
            be16(&mut cmap, x);
        }
        for _ in 0x20..=0x7E {
            be16(&mut cmap, 1);
        }
        let tables: [(&[u8; 4], Vec<u8>); 7] =
            [(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
        let mut out = Vec::new();
        be32(&mut out, 0x0001_0000);
        for x in [7u16, 64, 2, 48] {
            be16(&mut out, x);
        }
        let mut offset = 12 + 16 * tables.len();
        for (tag, data) in &tables {
            out.extend(*tag);
            be32(&mut out, 0);
            be32(&mut out, offset as u32);
            be32(&mut out, data.len() as u32);
            offset += data.len().next_multiple_of(4);
        }
        for (_, data) in &tables {
            out.extend(data);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out
    }

    fn tooltip_assets() -> d2r_ui::assets::Assets {
        use d2r_ui::assets::Assets;
        use d2r_ui::jsonc::{Profile, parse};
        let profile = Profile::from_value(
            parse(
                r#"{
                    "FontColorWhite": { "r": 240, "g": 240, "b": 240, "a": 255 },
                    "FontColorRed": { "r": 255, "g": 64, "b": 64, "a": 255 },
                    "TooltipFontSize": 36,
                    "TooltipStyle": {
                        "fontStyle": { "fontColor": "$FontColorWhite", "pointSize": "$TooltipFontSize", "alignment": { "h": "center", "v": "center" } },
                        "padding": [20, 12, 20, 12],
                        "backgroundColor": [0, 0, 0, 0.75],
                        "DefaultColor": "$FontColorWhite"
                    }
                }"#,
            )
            .expect("profile json"),
        );
        Assets::synthetic(profile, vec![synthetic_box_font()], HashMap::new())
    }

    #[test]
    fn classic_layout_scales_metrics_and_clamps_tree_anchor_inside_viewport() {
        use d2r_ui::assets::UiMode;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};

        let assets = tooltip_assets();
        let mut fonts = Fonts::new(&assets).expect("synthetic font");
        let input = Input::default();
        let mut state = UiState::default();
        let lines = vec![
            TipLine { text: "Attack".into(), tint: Tint::Default },
            TipLine { text: "Normal Attack".into(), tint: Tint::Default },
            TipLine { text: "Current Skill Level: 1".into(), tint: Tint::Default },
        ];

        let hd_ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
        let (hd_look, hd_rows, hd_tree_anchor) =
            layout_lines(&hd_ui, Rect::new(900., 300., 48., 48.), Some(300.), &lines, false).expect("hd layout");

        let vp = Rect::new(240., 0., 1440., 1080.);
        let cl_ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080).with_mode(UiMode::classic(vp, UiMode::CLASSIC_REF_SIZE));
        let (cl_look, cl_rows, cl_tree_anchor) =
            layout_lines(&cl_ui, Rect::new(900., 300., 48., 48.), Some(300.), &lines, false).expect("classic layout");

        assert_eq!(cl_rows.len(), hd_rows.len(), "classic should not falsely wrap short skill lines");
        assert!((cl_look.font.size - hd_look.font.size).abs() < 0.01, "classic should not shrink normal skill tooltip font");
        assert!((cl_tree_anchor.y - hd_tree_anchor.y).abs() <= 1., "classic tree box height should match hd");

        let (_, _, bottom_anchor) =
            layout_lines(&cl_ui, Rect::new(900., 1040., 48., 48.), Some(1060.), &lines, false).expect("bottom layout");
        assert!(bottom_anchor.y <= vp.bottom() + 0.01, "tree tooltip bottom stays inside viewport: {bottom_anchor:?}");

        let low_vp = Rect::new(100., 0., 600., 450.);
        let low_ui = Ui::new(&assets, &mut fonts, &input, &mut state, 800, 450).with_mode(UiMode::classic(low_vp, UiMode::CLASSIC_REF_SIZE));
        let long_lines = vec![
            TipLine { text: "Chain Lightning".into(), tint: Tint::Default },
            TipLine { text: "Creates a bolt of lightning that arcs across multiple nearby enemies in the classic viewport".into(), tint: Tint::Default },
        ];
        let (low_look, low_rows, _) =
            layout_lines(&low_ui, Rect::new(110., 360., 36., 36.), None, &long_lines, false).expect("low layout");
        let ratio = low_ui.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT;
        let mut scaled_font = low_look.font;
        scaled_font.size *= ratio;
        let pad_x = low_ui.px((low_look.padding[0] + low_look.padding[2]) * ratio);
        for row in &low_rows {
            let w = low_ui.text_width(&row.text, &scaled_font);
            assert!(w + pad_x <= low_vp.w + 1., "wrapped row exceeds classic viewport width: {w} + {pad_x} > {}", low_vp.w);
        }
    }

    #[test]
    fn classic_draw_lines_keeps_tooltip_rect_inside_viewport() {
        use d2r_ui::assets::UiMode;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};

        let assets = tooltip_assets();
        let mut fonts = Fonts::new(&assets).expect("synthetic font");
        let input = Input::default();
        let mut state = UiState::default();
        let lines = vec![
            TipLine { text: "Attack".into(), tint: Tint::Default },
            TipLine { text: "Normal Attack".into(), tint: Tint::Default },
            TipLine { text: "Current Skill Level: 1".into(), tint: Tint::Default },
        ];

        let vp = Rect::new(100., 0., 600., 450.);
        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 800, 450).with_mode(UiMode::classic(vp, UiMode::CLASSIC_REF_SIZE));
        for (tag, anchor, top) in [
            ("left picker tile", Rect::new(108., 360., 36., 36.), None),
            ("right picker tile", Rect::new(656., 360., 36., 36.), None),
            ("tree edge node", Rect::new(656., 410., 36., 36.), Some(420.)),
        ] {
            let rect = draw_lines(&mut ui, anchor, top, &lines, false).expect(tag);
            assert!(rect.x >= vp.x - 0.01 && rect.right() <= vp.right() + 0.01, "{tag}: horizontal overflow {rect:?} vs {vp:?}");
            assert!(rect.y >= vp.y - 0.01 && rect.bottom() <= vp.bottom() + 0.01, "{tag}: vertical overflow {rect:?} vs {vp:?}");
        }
    }
}
