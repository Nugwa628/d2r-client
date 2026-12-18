//! Draws the automap NPC names and the stash label
//! (`crate::automap_marks`, `super::automap::Label`) after the automap pass, beneath the HUD and panels.
//!
//! # Installed layout and strings
//!
//! - `data/global/ui/layouts/automaphd.json` (`AutoMap` / `AutoMapPanel` `fields`):
//!   - `unitLabelFont`: `"Chat"` -> Chat Font Size (`d2r_ui::frontend::chat::chat_point_size`,
//!     `globaldatahd.json` `chatFontSizes`);
//!   - `unitLabelOffset`: `80` (2160-line layout units above the unit point);
//!   - `unitLabelBackgroundOpacity`: `0.5` (black fill behind each label).
//! - `data/global/ui/layouts/_profilehd.json`:
//!   - `$FontColorGold` for NPC names (colour 4).
//!   - `$FontColorWhite` for the stash (colour 0).
//! - `data/local/lng/strings/objects.json`: classic string id `3315` (`0xCF3`, key `stash`, `"Stash"`).
//!
//! # UNRESOLVED / HYPOTHESIS
//!
//! - `Face::Formal` is an estimate. `unitLabelFont` specifies the size category.
//! - Centre the text on `at.x` with its baseline at `at.y - unitLabelOffset * scale`. Use the face line height
//!   at `em_px(size, scale)` and four layout units of horizontal padding on each side.
//!   At 2000x1131, `80 * scale` is 41.9 px. Capital letters end 40.5..41.5 px above the cross
//!   centre. The Kashya box measures 92 x 31 px around 88 px of text.
//! - Corner minimap (`Layout::Left` / `Layout::Right`): scales offset and text by `label.scale` (`0.5 * h / 2160`) and
//!   clips to the automap clip rect (HYPOTHESIS; no corner-minimap retail capture with NPC labels supplied).
//!
//! Off: `D2R_AUTOMAP_MARKS=0` (shared with `crate::automap_marks`).
use std::sync::OnceLock;

use d2r_ui::assets::{Assets, Face};
use d2r_ui::draw::{DrawList, Rect};
use d2r_ui::frontend::chat::{chat_font_size, chat_point_size_in};
use d2r_ui::jsonc;
use d2r_ui::overlay::Overlay;
use d2r_ui::style;
use d2r_ui::text::{em_px, Fonts, HAlign, Style, VAlign};
use serde_json::Value;

use super::automap::{Label, LabelText};

/// Installed automap layout file (SOURCE).
pub const LAYOUT: &str = "automaphd.json";
/// Installed object strings table holding the classic stash string (SOURCE).
pub const OBJECT_STRINGS: &str = "data/local/lng/strings/objects.json";
/// Stash object 0x10B uses string id 0xCF3 (3315).
pub const STASH_STRING_ID: u16 = 0x0CF3;
/// Horizontal padding per side in 2160-line layout units.
const PAD_X_LAYOUT: f32 = 4.0;

/// Resolved automap unit-label look from the installed `automaphd.json` and `_profilehd.json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Point size (2160-line layout points; `unitLabelFont` `"Chat"` -> `chatFontSizes`).
    pub point_size: f32,
    /// Vertical offset above the unit point (2160-line layout units; `unitLabelOffset`).
    pub offset: f32,
    /// Background plate opacity (`unitLabelBackgroundOpacity`).
    pub bg_opacity: f32,
    /// NPC label colour (`$FontColorGold`, classic colour 4).
    pub npc_color: [f32; 4],
    /// Stash label colour (`$FontColorWhite`, classic colour 0).
    pub stash_color: [f32; 4],
    /// Allied party member label colour (`$FontColorGreen`, matching `units.sprite` frame 1).
    pub party_color: [f32; 4],
    /// Hostile player label colour (`$FontColorRed`, matching `units.sprite` frame 5).
    pub hostile_color: [f32; 4],
    /// Own corpse label colour (`$FontColorRed`).
    pub corpse_color: [f32; 4],
}

impl Look {
    /// Reads `automaphd.json` `AutoMap` fields and the active profile's font size and colours.
    pub fn from_assets(assets: &Assets) -> Self {
        let layout = assets.layout(LAYOUT);
        let raw_fields = layout.get("fields").unwrap_or(&Value::Null);
        let fields = assets.profile.resolve(raw_fields);
        let font_kind = fields.get("unitLabelFont").and_then(Value::as_str);
        // retail draws automap unit labels at chatFontSizes[0] ($MediumFontSize = 26 pt, cross-matched Charsi width
        // ~1.24x cross width), not chatFontSizes[1] ($XMediumLargeFontSize = 34 pt, 1.57x cross width).
        // D2R_AUTOMAP_LABEL_CHAT_SIZE=1 restores following the gameplay Chat Font Size option (default 1 = 34 pt).
        let chat_idx = if std::env::var_os("D2R_AUTOMAP_LABEL_CHAT_SIZE").is_some_and(|v| v == "1") {
            chat_font_size()
        } else {
            0
        };
        // Retail 2026-12-10 (automap with Large Font Mode on and off): the unit labels keep their size, so the
        // size resolves through the HD profile, not the Large Font one.
        let hd = assets.hd_profile();
        let point_size = match font_kind {
            Some(k) if k.eq_ignore_ascii_case("Chat") => chat_point_size_in(assets, hd, chat_idx),
            _ => None,
        }
        .or_else(|| jsonc::num(Some(&hd.resolve(&Value::String("$MediumFontSize".into())))))
        .unwrap_or(26.0);
        let offset = jsonc::num(fields.get("unitLabelOffset")).unwrap_or(80.0);
        let bg_opacity = jsonc::num(fields.get("unitLabelBackgroundOpacity")).unwrap_or(0.5).clamp(0.0, 1.0);
        let npc_color = style::color(assets, "FontColorGold");
        let stash_color = style::color(assets, "FontColorWhite");
        let party_color = style::color(assets, "FontColorGreen");
        let hostile_color = style::color(assets, "FontColorRed");
        let corpse_color = style::color(assets, "FontColorRed");
        Self { point_size, offset, bg_opacity, npc_color, stash_color, party_color, hostile_color, corpse_color }
    }
}

/// Parses classic string id `id` (`enUS`) from an installed `objects.json` table.
pub fn parse_string_by_id(bytes: &[u8], id: u16) -> Option<String> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let rows = serde_json::from_slice::<Value>(bytes).ok()?;
    for row in rows.as_array()? {
        if row.get("id").and_then(Value::as_u64) == Some(u64::from(id)) {
            if let Some(text) = row.get("enUS").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                return Some(text.to_owned());
            }
        }
    }
    None
}

/// Installed stash string (`objects.json` id 3315 = `0xCF3`, `"Stash"`), loaded once when game files are readable.
pub fn stash_string() -> Option<&'static str> {
    static STASH: OnceLock<Option<String>> = OnceLock::new();
    if let Some(cached) = STASH.get() {
        return cached.as_deref();
    }
    let bytes = if let Some(files) = d2r_assets::gamefiles::active() {
        files.read(OBJECT_STRINGS).ok()
    } else {
        d2r_assets::casc::CascSource::locate().ok().and_then(|mut c| c.read_raw(OBJECT_STRINGS).ok())
    };
    let Some(bytes) = bytes else {
        return None;
    };
    let resolved = parse_string_by_id(&bytes, STASH_STRING_ID);
    STASH.get_or_init(|| resolved).as_deref()
}

/// Computes the label background rectangle (output pixels) for `text` at unit point `at` and automap `scale`.
/// Place the text baseline at `at[1] - look.offset * scale`.
pub fn label_rect(fonts: &Fonts, look: &Look, text: &str, at: [f32; 2], scale: f32) -> Rect {
    let em = em_px(look.point_size, scale);
    let text_w = fonts.measure(Face::Formal, em, 1.0, text);
    let line_h = fonts.line_height(Face::Formal, em);
    let (asc, desc) = fonts.metrics(Face::Formal, em);
    // `Fonts::draw` with `VAlign::Center` places the baseline at `rect.y + (rect.h - (asc - desc)) * 0.5 + asc`.
    let baseline_from_top = (line_h - (asc - desc)) * 0.5 + asc;
    let pad_x = PAD_X_LAYOUT * scale;
    let w = text_w + 2.0 * pad_x;
    let x = at[0] - w * 0.5;
    let y = at[1] - look.offset * scale - baseline_from_top;
    Rect::new(x, y, w, line_h)
}

/// Builds the label quads into `dst` (clipped to `clip` when given). Returns the number of quads added.
pub fn draw_into(
    labels: &[Label],
    clip: Option<[f32; 4]>,
    look: &Look,
    stash_text: Option<&str>,
    fonts: &mut Fonts,
    dst: &mut DrawList,
) -> usize {
    if labels.is_empty() {
        return 0;
    }
    let marks_on = crate::automap_marks::on();
    if !marks_on
        && !labels
            .iter()
            .any(|l| matches!(l.text, LabelText::Party(_) | LabelText::Hostile(_) | LabelText::Corpse(_) | LabelText::Custom { .. }))
    {
        return 0;
    }
    let start = dst.quads.len();
    if let Some([x, y, w, h]) = clip {
        dst.push_clip(Rect::new(x, y, w, h));
    }
    // Deterministic draw order (NPCs, Stash, Party, Hostile, then own Corpse on top; sorted by screen y then x)
    // so overlapping labels never flicker across frames.
    let layer = |text: &LabelText| match text {
        LabelText::Npc(_) => 0u8,
        LabelText::Stash => 1u8,
        LabelText::Party(_) => 2u8,
        LabelText::Hostile(_) => 3u8,
        LabelText::Corpse(_) => 4u8,
        LabelText::Custom { .. } => 5u8,
    };
    let mut order: Vec<usize> = (0..labels.len()).collect();
    order.sort_by(|&a, &b| {
        layer(&labels[a].text)
            .cmp(&layer(&labels[b].text))
            .then_with(|| labels[a].at[1].total_cmp(&labels[b].at[1]))
            .then_with(|| labels[a].at[0].total_cmp(&labels[b].at[0]))
    });
    for idx in order {
        let label = &labels[idx];
        let (text, color) = match &label.text {
            LabelText::Npc(name) if marks_on => (name.as_str(), look.npc_color),
            LabelText::Stash if marks_on => {
                let Some(s) = stash_text else { continue };
                (s, look.stash_color)
            }
            LabelText::Party(name) => (name.as_str(), look.party_color),
            LabelText::Hostile(name) => (name.as_str(), look.hostile_color),
            LabelText::Corpse(name) => (name.as_str(), look.corpse_color),
            LabelText::Custom { text, rgba } => (text.as_str(), *rgba),
            _ => continue,
        };
        if text.trim().is_empty() || !label.scale.is_finite() || label.scale <= 0.0 {
            continue;
        }
        let rect = label_rect(fonts, look, text, label.at, label.scale);
        if look.bg_opacity > 0.0 {
            dst.rect(rect, [0.0, 0.0, 0.0, look.bg_opacity]);
        }
        let st = Style::new(Face::Formal, look.point_size, color).align(HAlign::Center, VAlign::Center);
        fonts.draw(dst, text, &st, rect, label.scale);
    }
    if clip.is_some() {
        dst.pop_clip();
    }
    dst.quads.len() - start
}

/// Draws this frame's automap labels and prepends them to `list` (index 0: over the automap pass, beneath the HUD,
/// panels, tooltips, menus and loading screen). Returns the number of quads prepended.
pub fn prepend(labels: &[Label], clip: Option<[f32; 4]>, overlay: &mut Overlay, list: &mut DrawList) -> usize {
    if labels.is_empty() {
        return 0;
    }
    if !crate::automap_marks::on()
        && !labels
            .iter()
            .any(|l| matches!(l.text, LabelText::Party(_) | LabelText::Hostile(_) | LabelText::Corpse(_) | LabelText::Custom { .. }))
    {
        return 0;
    }
    let look = Look::from_assets(&overlay.assets);
    let stash = stash_string();
    let start = list.quads.len();
    let added = draw_into(labels, clip, &look, stash, &mut overlay.fonts, list);
    if added > 0 && start > 0 {
        list.quads.rotate_right(added);
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::assets::{Assets, GameReader};
    use d2r_ui::draw::Tex;

    #[test]
    fn parses_stash_string_by_classic_id() {
        let sample = br#"[
            { "id": 3314, "Key": "other", "enUS": "Other" },
            { "id": 3315, "Key": "stash", "enUS": "Stash" }
        ]"#;
        assert_eq!(parse_string_by_id(sample, STASH_STRING_ID).as_deref(), Some("Stash"));
        assert_eq!(parse_string_by_id(sample, 9999), None);
    }

    #[test]
    fn installed_automaphd_and_objects_match_source_rules() {
        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).expect("installed UI assets");
        let mut fonts = Fonts::new(&assets).expect("installed UI fonts");
        let look = Look::from_assets(&assets);
        eprintln!("automap_labels installed look: {look:?}");
        assert_eq!(look.offset, 80.0, "automaphd.json unitLabelOffset");
        assert!((look.bg_opacity - 0.5).abs() < 1e-6, "automaphd.json unitLabelBackgroundOpacity");
        assert!(look.point_size >= 22.0 && look.point_size <= 50.0, "Chat Font Size point_size={}", look.point_size);
        let gold = style::color(&assets, "FontColorGold");
        let white = style::color(&assets, "FontColorWhite");
        let green = style::color(&assets, "FontColorGreen");
        let red = style::color(&assets, "FontColorRed");
        assert_eq!(look.npc_color, gold);
        assert_eq!(look.stash_color, white);
        assert_eq!(look.party_color, green);
        assert_eq!(look.hostile_color, red);
        assert_eq!(look.corpse_color, red);

        let stash = stash_string();
        assert_eq!(stash, Some("Stash"), "objects.json id 3315 (0xCF3)");

        // Verify baseline placement and $MediumFontSize (26 pt) at cross-matched scale (54/68 = 0.7941).
        assert_eq!(look.point_size, 26.0, "automap unit labels use chatFontSizes[0] ($MediumFontSize = 26 pt)");
        let ref_scale = 1131.0 / 2160.0;
        let k = label_rect(&fonts, &look, "Kashya", [963.0, 503.5], ref_scale);
        eprintln!("  ref_scale={ref_scale:.4} Kashya rect={k:?} top_above_cy={:.1} bot_above_cy={:.1}", 503.5 - k.y, 503.5 - k.bottom());
        assert!((503.5 - k.bottom() - 37.0).abs() < 4.0, "Kashya box bottom sits above cross centre");
        assert!(k.h > 15.0 && k.h < 28.0, "Kashya box height at 26 pt scale={ref_scale:.4}, got {}", k.h);

        // Drawing produces background + glyph quads in NPC gold and Stash white, and prepending moves them before HUD quads.
        let mut list = DrawList::new();
        list.rect(Rect::new(0.0, 900.0, 1920.0, 180.0), [1.0, 0.0, 0.0, 1.0]); // simulated HUD quad
        let labels = [
            Label { text: LabelText::Npc("Charsi".into()), at: [600.0, 300.0], scale: 0.5 },
            Label { text: LabelText::Stash, at: [700.0, 400.0], scale: 0.5 },
            Label { text: LabelText::Party("Ally".into()), at: [750.0, 450.0], scale: 0.5 },
            Label { text: LabelText::Hostile("Foe".into()), at: [780.0, 470.0], scale: 0.5 },
            Label { text: LabelText::Corpse("Hero".into()), at: [800.0, 500.0], scale: 0.5 },
        ];
        let added = draw_into(&labels, Some([0.0, 0.0, 1920.0, 1080.0]), &look, stash, &mut fonts, &mut list);
        assert!(added > 2, "expected background + glyph quads, got {added}");
        list.quads.rotate_right(added);
        // The simulated HUD quad must now be last (drawn above the automap labels).
        assert_eq!(list.quads.last().unwrap().tint, [1.0, 0.0, 0.0, 1.0]);
        assert!(matches!(list.quads[0].tex, Tex::White) && list.quads[0].tint == [0.0, 0.0, 0.0, look.bg_opacity]);
        assert!(list.quads.iter().any(|q| matches!(q.tex, Tex::Glyphs) && q.tint == gold), "NPC label uses FontColorGold");
        assert!(list.quads.iter().any(|q| matches!(q.tex, Tex::Glyphs) && q.tint == white), "Stash label uses FontColorWhite");
        assert!(list.quads.iter().any(|q| matches!(q.tex, Tex::Glyphs) && q.tint == green), "Party label uses FontColorGreen");
        assert!(list.quads.iter().any(|q| matches!(q.tex, Tex::Glyphs) && q.tint == red), "Corpse/Hostile label uses FontColorRed");

        // Corner minimap clipping: labels inside the upper-right minimap clip strictly to its rect.
        let corner = [1280.0f32, 39.0, 640.0, 360.0];
        let mut corner_list = DrawList::new();
        let corner_labels = [
            Label { text: LabelText::Party("EdgeAlly".into()), at: [1285.0, 80.0], scale: 0.25 },
        ];
        let corner_added = draw_into(&corner_labels, Some(corner), &look, stash, &mut fonts, &mut corner_list);
        assert!(corner_added > 0);
        for q in &corner_list.quads {
            assert!(q.dst[0] >= corner[0] - 1e-4 && q.dst[0] + q.dst[2] <= corner[0] + corner[2] + 1e-4, "x clipped: {:?}", q.dst);
            assert!(q.dst[1] >= corner[1] - 1e-4 && q.dst[1] + q.dst[3] <= corner[1] + corner[3] + 1e-4, "y clipped: {:?}", q.dst);
        }

        // Pillarboxed classic viewport clipping: labels near the viewport edge never bleed into ultrawide side bars.
        let pillarbox = [320.0f32, 0.0, 1920.0, 1080.0];
        let mut pb_list = DrawList::new();
        let pb_labels = [
            Label { text: LabelText::Npc("Charsi".into()), at: [324.0, 400.0], scale: 0.5 },
            Label { text: LabelText::Stash, at: [2236.0, 400.0], scale: 0.5 },
        ];
        let pb_added = draw_into(&pb_labels, Some(pillarbox), &look, stash, &mut fonts, &mut pb_list);
        assert!(pb_added > 0);
        for q in &pb_list.quads {
            assert!(q.dst[0] >= pillarbox[0] - 1e-4 && q.dst[0] + q.dst[2] <= pillarbox[0] + pillarbox[2] + 1e-4, "pillarbox x clipped: {:?}", q.dst);
            assert!(q.dst[1] >= pillarbox[1] - 1e-4 && q.dst[1] + q.dst[3] <= pillarbox[1] + pillarbox[3] + 1e-4, "pillarbox y clipped: {:?}", q.dst);
        }
    }
}
