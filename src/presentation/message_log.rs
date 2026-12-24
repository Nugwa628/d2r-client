//! The game message lines (0x5A event text, 0x26 chat; `crate::wire::chat_view`) drawn with
//! the installed `hudmessagepanelhd.json`.
//!
//! - Place: `GlobalChatListContainer` rect in layout units from the top left (the panel has no anchor),
//!   `growsBottomUp`: the newest line sits at the bottom of the rect and older lines stack above it.
//! - One wrapped line per `ChatEntryTemplate` height (50 layout units), indented by its x (10) and wrapped at its
//!   width (1100). HYPOTHESIS: a wrapped message takes one entry height per wrapped line.
//! - Font: `MessageText` `text/style` (BlizzardGlobal, `$MediumFontSize`, white, left / centre).
//! - Colour: the line's base colour index and its `ÿc` codes through the installed `TooltipStyle` colours
//!   (`d2r_ui::item_tooltip::code_tint`, HYPOTHESIS there). An index without a known colour keeps the font colour
//!   and is reported once. PvPGN / WarCraft III `|cAARRGGBB` and `|r` codes colour the text too
//!   (`d2r_ui::item_tooltip::chat_runs`, realm-color-codes); no code is drawn.
//! - Each line lasts 10 seconds from first display. The rect fits 15 entries. D2R timing and whether it keeps
//!   the classic six-line limit remain unconfirmed.
//! - `MessageBackground` (0.7 black) has no rect in the installed layout: its placement is UNRESOLVED, not drawn.
//! - The scroll bar has a zero rect and is not drawn; there is no scrolling here.
use std::collections::BTreeMap;
use std::time::Instant;

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::item_tooltip::{chat_runs, code_tint, Look};
use d2r_ui::jsonc::{rect_of, LRect};
use d2r_ui::style::style_of;
use d2r_ui::text::{HAlign, Style, VAlign};
use d2r_ui::ui::Ui;
use serde_json::Value;

use crate::wire::chat_view::{MessageLine, Overhead, OVERHEAD_LIFT_PX, OVERHEAD_LINE_PX, OVERHEAD_WRAP_PX};

pub(super) const LAYOUT: &str = "hudmessagepanelhd.json";
/// The classic line expiry (module note).
pub(super) const SHOW_MS: u64 = 10_000;
/// Smooth fade-out tail (ms) before a collapsed chat line expires.
pub(super) const FADE_TAIL_MS: u64 = 1_500;
/// Base sequence number for local client notices (disjoint from server `seq` starting at 1).
const LOCAL_SEQ_BASE: u64 = 1u64 << 62;
const MAX_LOCAL_LINES: usize = 32;

/// Alpha multiplier (`0.0..=1.0`) for a collapsed message line aged `age_ms`.
pub(super) fn line_fade_alpha(age_ms: u64, expanded: bool) -> f32 {
    if expanded || !crate::wire::chat_input::chat_commands_on() {
        return 1.0;
    }
    if age_ms >= SHOW_MS {
        return 0.0;
    }
    let fade_start = SHOW_MS.saturating_sub(FADE_TAIL_MS);
    if age_ms <= fade_start {
        1.0
    } else {
        ((SHOW_MS - age_ms) as f32 / FADE_TAIL_MS as f32).clamp(0.0, 1.0)
    }
}

pub(super) struct MessageLogLayout {
    list: LRect,
    entry: LRect,
    style: Style,
    look: Look,
}

pub struct MessageLogPresenter {
    /// None: the installed layout could not be read (logged); nothing is drawn.
    layout: Option<MessageLogLayout>,
    start: Instant,
    /// When (ms since `start`) the window first saw each line number.
    first_seen: BTreeMap<u64, u64>,
    reported: Vec<u8>,
    /// `M` key toggles the persistent message log history (shows expired lines over a backdrop).
    expanded: bool,
    /// Scrollback row offset while expanded (`M`), 0 = newest at bottom.
    scroll_offset: usize,
    /// Immediate local HUD notices (`/fps`, `/nopickup`, `/help`, `/r`, whisper usage).
    local_lines: Vec<MessageLine>,
    local_seq: u64,
}

impl MessageLogLayout {
    pub(super) fn load(a: &Assets) -> Result<Self, String> {
        let list = a.fields(LAYOUT, "GlobalChatListContainer");
        let entry = a.fields(LAYOUT, "ChatEntryTemplate");
        let text = a.fields(LAYOUT, "MessageText");
        if list.is_null() || entry.is_null() || text.is_null() {
            return Err(format!("{LAYOUT}: GlobalChatListContainer / ChatEntryTemplate / MessageText not read"));
        }
        if list.get("growsBottomUp").and_then(Value::as_bool) != Some(true) {
            return Err(format!("{LAYOUT}: growsBottomUp is not true (this presenter draws bottom up only)"));
        }
        let (list, entry) = (rect_of(list.get("rect")), rect_of(entry.get("rect")));
        if list.h <= 0. || entry.h <= 0. || entry.w <= 0. {
            return Err(format!("{LAYOUT}: empty list or entry rect"));
        }
        let style = style_of(text.get("text/style").unwrap_or(&Value::Null));
        Ok(MessageLogLayout { list, entry, style, look: Look::from_assets(a) })
    }
}

impl MessageLogPresenter {
    pub fn load(a: &Assets) -> Self {
        let layout = MessageLogLayout::load(a).map_err(|e| eprintln!("d2r-client presentation: message log: {e}")).ok();
        MessageLogPresenter {
            layout,
            start: Instant::now(),
            first_seen: BTreeMap::new(),
            reported: Vec::new(),
            expanded: false,
            scroll_offset: 0,
            local_lines: Vec::new(),
            local_seq: 0,
        }
    }

    /// Reload message log font/layout live when Large Font Mode toggles.
    pub fn reload_layout(&mut self, a: &Assets) {
        self.layout = MessageLogLayout::load(a).ok();
    }

    /// Append an immediate local client feedback line (e.g. `/fps`, `/nopickup`, `/help`).
    pub fn push_local(&mut self, text: impl Into<String>, color: u8) {
        let now_ms = self.start.elapsed().as_millis() as u64;
        self.local_seq = self.local_seq.wrapping_add(1);
        let seq = LOCAL_SEQ_BASE | self.local_seq;
        if self.local_lines.len() >= MAX_LOCAL_LINES {
            self.local_lines.remove(0);
        }
        self.local_lines.push(MessageLine {
            text: text.into(),
            color,
            kind: crate::wire::chat_view::LineKind::Event,
            at_ms: now_ms,
            seq,
        });
        self.first_seen.insert(seq, now_ms);
    }

    /// Mouse-wheel scrollback while expanded (`notches > 0` scrolls up to older lines).
    pub fn scroll_wheel(&mut self, notches: i32) {
        if !self.expanded || notches == 0 {
            return;
        }
        if notches > 0 {
            self.scroll_offset = self.scroll_offset.saturating_add(notches as usize * 2);
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub((-notches) as usize * 2);
        }
    }

    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
        if !self.expanded {
            self.scroll_offset = 0;
        }
    }

    pub fn set_expanded(&mut self, open: bool) {
        self.expanded = open;
        if !open {
            self.scroll_offset = 0;
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// True while any collapsed line is inside its smooth fade-out tail (requests redraw).
    pub fn has_fading_lines(&self) -> bool {
        if self.expanded || !crate::wire::chat_input::chat_commands_on() {
            return false;
        }
        let now_ms = self.start.elapsed().as_millis() as u64;
        let fade_start = SHOW_MS.saturating_sub(FADE_TAIL_MS);
        self.first_seen.values().any(|&seen| {
            let age = now_ms.saturating_sub(seen);
            age >= fade_start && age < SHOW_MS
        })
    }

    /// Classic world-text placement in the copied world frame, using the installed chat font and palette.
    pub fn draw_overheads<'a>(&self, u: &mut Ui<'_>, labels: impl IntoIterator<Item = (&'a Overhead, [f32; 2])>, size: [f32; 2]) {
        let Some(layout) = self.layout.as_ref() else { return };
        // The layout style is authored for the HD scale, which the classic UI mode replaces.
        let ui_scale = std::mem::replace(&mut u.scale, size[1] / d2r_ui::ui::LAYOUT_HEIGHT);
        let style = layout.style.align(HAlign::Left, VAlign::Center);
        let scale = size[1] / 600.;
        let pitch = (OVERHEAD_LINE_PX as f32 * scale).max(u.line_h(&style));
        let frame = Rect::new(0., 0., size[0], size[1]);
        u.push_clip(frame);
        for (entry, point) in labels {
            let colored = chat_runs(&entry.text, style.color, &layout.look, &mut Vec::new());
            let rows = overhead_rows(u, &colored, &style, OVERHEAD_WRAP_PX as f32 * scale);
            let count = rows.len().min(10);
            let visible_rows = &rows[..count];
            let width = visible_rows
                .iter()
                .map(|row| row.iter().map(|(s, _)| u.text_width(s, &style)).sum::<f32>())
                .fold(0., f32::max);
            let Some(rect) = overhead_rect(point, size, entry.unit_type, width, pitch, count) else { continue };
            // Classic transparent black text box, represented with the UI's alpha-blended fill.
            u.fill(Rect::new(rect.x, rect.y + 4. * scale, rect.w, rect.h - 5. * scale), [0., 0., 0., 0.5]);
            for (row, pieces) in visible_rows.iter().enumerate() {
                let y = rect.y + 3. * scale + pitch * row as f32;
                let mut x = rect.x + 10. * scale;
                for (text, color) in pieces {
                    let width = u.text_width(text, &style);
                    u.text(text, &Style { color: *color, ..style }, Rect::new(x, y, width + 1., pitch));
                    x += width;
                }
            }
        }
        u.pop_clip();
        u.scale = ui_scale;
    }

    /// Draws the lines of this frame (oldest first) that are still shown.
    pub(super) fn draw(&mut self, u: &mut Ui<'_>, lines: Option<&[MessageLine]>) {
        let now = self.start.elapsed().as_millis() as u64;
        self.draw_at(u, lines.unwrap_or(&[]), now);
    }

    pub(super) fn draw_at(&mut self, u: &mut Ui<'_>, lines: &[MessageLine], now_ms: u64) {
        let local_lines = &self.local_lines;
        self.first_seen.retain(|seq, _| {
            lines.iter().any(|l| l.seq == *seq) || local_lines.iter().any(|l| l.seq == *seq)
        });
        for l in lines.iter().chain(local_lines.iter()) {
            self.first_seen.entry(l.seq).or_insert(now_ms);
        }
        let Some(layout) = &self.layout else { return };
        let mut combined: Vec<(&MessageLine, u64)> = lines
            .iter()
            .chain(local_lines.iter())
            .filter_map(|l| {
                let seen = *self.first_seen.get(&l.seq)?;
                let age = now_ms.saturating_sub(seen);
                if self.expanded || age < SHOW_MS {
                    Some((l, seen))
                } else {
                    None
                }
            })
            .collect();
        combined.sort_by_key(|(l, seen)| (*seen, l.seq));
        if combined.is_empty() {
            return;
        }
        let style = layout.style.align(HAlign::Left, VAlign::Center);
        let wrap_w = u.px(layout.entry.w);
        let entry_h = u.px(layout.entry.h);
        let capacity = (layout.list.h / layout.entry.h).floor().max(0.) as usize;
        // Wrapped rows with per-row fade alpha, newest message last.
        let mut rows: Vec<(Vec<(String, [f32; 4])>, f32)> = Vec::new();
        let mut unresolved = Vec::new();
        for (l, seen) in &combined {
            let alpha = line_fade_alpha(now_ms.saturating_sub(*seen), self.expanded);
            if alpha <= 0.0 {
                continue;
            }
            let base = match char::from_digit(u32::from(l.color), 10).and_then(code_tint) {
                Some(t) => layout.look.color(t),
                None => {
                    if !self.reported.contains(&l.color) {
                        self.reported.push(l.color);
                        eprintln!("d2r-client presentation: message log: colour index {} unresolved, font colour kept", l.color);
                    }
                    style.color
                }
            };
            let coloured = chat_runs(&l.text, base, &layout.look, &mut unresolved);
            for r in wrap(u, &coloured, &style, wrap_w) {
                rows.push((r, alpha));
            }
        }
        let max_scroll = rows.len().saturating_sub(capacity);
        let scroll = if self.expanded {
            self.scroll_offset = self.scroll_offset.min(max_scroll);
            self.scroll_offset
        } else {
            0
        };
        let end = rows.len().saturating_sub(scroll);
        let skip = end.saturating_sub(capacity);
        let origin = u.anchored([0., 0.], [layout.list.x, layout.list.y]);
        let (list_w, list_h) = (u.px(layout.list.w), u.px(layout.list.h));
        let x0 = origin[0] + u.px(layout.entry.x);
        u.push_clip(Rect::new(origin[0], origin[1], list_w, list_h));
        let visible = &rows[skip..end];
        if self.expanded && !visible.is_empty() {
            let block_h = entry_h * visible.len() as f32 + u.px(12.);
            let block_y = (origin[1] + list_h - block_h).max(origin[1]);
            u.fill(Rect::new(origin[0], block_y, list_w, (origin[1] + list_h) - block_y), [0., 0., 0., 0.62]);
        }
        for (i, (row, alpha)) in visible.iter().enumerate() {
            let from_bottom = (visible.len() - 1 - i) as f32;
            let y = origin[1] + list_h - entry_h * (from_bottom + 1.);
            let mut x = x0;
            for (text, color) in row {
                let w = u.text_width(text, &style);
                let mut c = *color;
                c[3] *= *alpha;
                u.text(text, &Style { color: c, ..style }, Rect::new(x, y, w + 1., entry_h));
                x += w;
            }
        }
        u.pop_clip();
    }
}

/// Width is measured in the resolved face. Explicit line breaks keep the active color across paragraphs.
fn overhead_rows(u: &Ui<'_>, runs: &[(String, [f32; 4])], style: &Style, width: f32) -> Vec<Vec<(String, [f32; 4])>> {
    let mut rows = Vec::new();
    let mut paragraph = Vec::new();
    for (text, color) in runs {
        for (i, part) in text.split('\n').enumerate() {
            if i != 0 {
                let mut wrapped = wrap(u, &paragraph, style, width);
                if wrapped.is_empty() {
                    wrapped.push(Vec::new());
                }
                rows.extend(wrapped);
                paragraph.clear();
            }
            if !part.is_empty() {
                paragraph.push((part.to_owned(), *color));
            }
        }
    }
    rows.extend(wrap(u, &paragraph, style, width));
    rows
}

/// The classic text-box offsets, scaled by output height into the same pixel space as the projected root.
fn overhead_rect([x, y]: [f32; 2], [w, h]: [f32; 2], unit_type: u8, text_width: f32, pitch: f32, rows: usize) -> Option<Rect> {
    let scale = h / 600.;
    // The classic player and monster hash-table callbacks give the shared text box different initial lifts.
    let lift = match unit_type {
        0 => 30.,
        d2_gs::monsters::UNIT_MONSTER => 10.,
        // Lift the object's text by 10 classic pixels.
        2 if crate::wire::unit_overlay_visual::object_overhead_on() => 10.,
        _ => return None,
    };
    let y = y - lift * scale;
    let guard = 100. * scale;
    if rows == 0 || text_width <= 0. || !(y > 0. && y < h && x > -guard && x < w + guard) {
        return None;
    }
    let width = text_width + 20. * scale;
    let height = pitch * rows as f32 + 6. * scale;
    let top = y - (OVERHEAD_LIFT_PX as f32 + 3.) * scale - pitch * rows as f32;
    let left = (x - width * 0.5).clamp(0., (w - width).max(0.));
    let rect = Rect::new(left, top, width, height);
    (rect.y >= 0. && rect.bottom() < h).then_some(rect)
}

/// Greedy word wrap of coloured runs at `width` pixels; unbroken words wider than `width` wrap
/// cleanly on character boundaries so a single long token cannot stretch a bubble across the screen.
fn wrap(u: &Ui<'_>, runs: &[(String, [f32; 4])], style: &Style, width: f32) -> Vec<Vec<(String, [f32; 4])>> {
    // Words with their colour pieces; a space ends a word.
    let mut words: Vec<Vec<(String, [f32; 4])>> = vec![Vec::new()];
    for (text, color) in runs {
        for (i, part) in text.split(' ').enumerate() {
            if i > 0 {
                words.push(Vec::new());
            }
            if !part.is_empty() {
                words.last_mut().expect("one word").push((part.to_string(), *color));
            }
        }
    }
    let width_of = |pieces: &[(String, [f32; 4])]| pieces.iter().map(|(t, _)| u.text_width(t, style)).sum::<f32>();
    let space = u.text_width(" ", style);
    let mut rows: Vec<Vec<(String, [f32; 4])>> = Vec::new();
    let mut row_w = 0.;
    for word in words.into_iter().filter(|w| !w.is_empty()) {
        let w = width_of(&word);
        if w > width && width > 0. {
            // Split an oversized unbroken word at character boundaries across rows.
            let mut cur: Vec<(String, [f32; 4])> = Vec::new();
            let mut cur_w = 0.;
            for (piece, color) in word {
                for ch in piece.chars() {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    let cw = u.text_width(s, style);
                    if !cur.is_empty() && cur_w + cw > width {
                        rows.push(std::mem::take(&mut cur));
                        cur_w = 0.;
                    }
                    match cur.last_mut() {
                        Some((t, c)) if *c == color => t.push(ch),
                        _ => cur.push((s.to_string(), color)),
                    }
                    cur_w += cw;
                }
            }
            if !cur.is_empty() {
                rows.push(cur);
                row_w = cur_w;
            }
            continue;
        }
        match rows.last_mut() {
            Some(row) if row_w + space + w <= width => {
                let color = word[0].1;
                row.push((" ".to_string(), color));
                row.extend(word);
                row_w += space + w;
            }
            _ => {
                rows.push(word);
                row_w = w;
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::chat_view::LineKind;

    #[test]
    fn wire_world_label_rect_uses_measured_text_and_frame_pixels() {
        let rect = overhead_rect([400., 300.], [800., 600.], 0, 48., 15., 2).unwrap();
        assert_eq!(rect, Rect::new(366., 187., 68., 36.));
        let npc = overhead_rect([400., 300.], [800., 600.], 1, 48., 15., 2).unwrap();
        assert_eq!(npc, Rect::new(366., 207., 68., 36.));
        let resized = overhead_rect([800., 600.], [1600., 1200.], 0, 96., 30., 2).unwrap();
        assert_eq!(resized, Rect::new(732., 374., 136., 72.));
        assert!(overhead_rect([400., 50.], [800., 600.], 0, 48., 15., 2).is_none());
        assert!(overhead_rect([-100., 300.], [800., 600.], 0, 48., 15., 2).is_none());
        assert!(overhead_rect([400., 300.], [800., 600.], 0, 0., 15., 0).is_none());
        // Horizontal clamping keeps edge bubbles inside the viewport without shifting interior ones.
        let left_edge = overhead_rect([10., 300.], [800., 600.], 0, 120., 15., 1).unwrap();
        assert_eq!(left_edge.x, 0.);
        let right_edge = overhead_rect([790., 300.], [800., 600.], 0, 120., 15., 1).unwrap();
        assert_eq!(right_edge.right(), 800.);
    }

    fn line(seq: u64, text: &str, color: u8) -> MessageLine {
        MessageLine { text: text.to_string(), color, kind: LineKind::Event, at_ms: 0, seq }
    }

    fn check_sent_whisper(ui: &mut Ui<'_>) {
        use crate::wire::{Facts, Wire};
        use d2r_ui::draw::{DrawList, Tex};

        // Type 6 strips classic codes after formatting the installed 0xE4A, including
        // codes in the name and body. Retaining pipe colours is current client behaviour.
        let world = crate::world::ClientWorld::new("Wren");
        let mut wire = Wire::new();
        let mut frame = vec![0x26, 6, 0, 2, 0, 0, 0, 0, 3, 0];
        frame.extend_from_slice("ÿc4Ivy\0ÿc1Hot |C0036A9C4ice|R mist\0".as_bytes());
        wire.on_frame(&frame, &Facts { world: &world, now_ms: 50 });
        assert_eq!(wire.refused, 0);
        let view = wire.publish();
        assert_eq!(view.lines.len(), 1);
        let line = &view.lines[0];
        assert_eq!((line.kind, line.color), (LineKind::Whisper, 2));
        assert_eq!(line.text, "You whispered to Ivy: Hot |C0036A9C4ice|R mist");
        let mut log = MessageLogPresenter::load(ui.assets);
        log.draw_at(ui, &view.lines, 50);

        // Compare the ordered atlas rectangles and tints to plain text, independent of chat_runs.
        let style = log.layout.as_ref().unwrap().style;
        let set = [0., 252. / 255., 0., 1.];
        let ice = [54. / 255., 169. / 255., 196. / 255., 1.];
        let mut expected = DrawList::new();
        for (text, tint) in [("You whispered to Ivy: Hot ", set), ("ice", ice), (" mist", set)] {
            let before = expected.quads.len();
            ui.fonts.draw(&mut expected, text, &style.color(tint), Rect::new(0., 0., ui.w, ui.h), ui.scale);
            assert!(expected.quads.len() > before, "no reference glyphs for {text:?}");
        }
        assert_eq!(ui.list.quads.len(), expected.quads.len(), "missing or extra glyphs in type 6 whisper");
        for (i, (actual, reference)) in ui.list.quads.iter().zip(&expected.quads).enumerate() {
            assert!(matches!(actual.tex, Tex::Glyphs));
            assert_eq!((actual.src, actual.tint), (reference.src, reference.tint), "type 6 glyph {i}");
        }
    }

    /// Needs D2R_GAME_FILES for the installed chat strings and panel.
    #[test]
    fn wire_message_log_draws_the_installed_panel() {
        use d2r_ui::assets::GameReader;
        d2r_assets::gamefiles::require();
        let reader = GameReader::new().expect("the installed game files");
        use d2r_ui::options::store::{MemBackend, Store};
        let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        let mut overlay = match super::super::window::configured_overlay(Box::new(reader), settings) {
            Ok(o) => o,
            Err(e) => panic!("overlay: {e}"),
        };
        let mut log = MessageLogPresenter::load(&overlay.assets);
        let layout = log.layout.as_ref().expect("installed hudmessagepanelhd.json");
        assert_eq!((layout.list.x, layout.list.y, layout.list.w, layout.list.h), (40., 910., 1200., 770.));
        assert_eq!((layout.entry.x, layout.entry.w, layout.entry.h), (10., 1100., 50.));
        let long = "Sorceress was slain by Greater Hell Spawn while the long message wraps at the entry width of the \
                    installed template so the second row starts on the next entry";
        let lines = vec![
            line(1, "old line that has expired", 0),
            line(2, "Player joined our world. Diablo's minions grow stronger.", 4),
            line(3, long, 0),
            line(4, "ÿc1red part ÿc0and white part", 0),
        ];
        let (w, h) = (1920u32, 1080u32);
        let input = d2r_ui::ui::Input::default();
        overlay.custom(&input, w, h, check_sent_whisper);
        // Line 1 was first seen in an earlier frame 11 s ago; the others now.
        let _ = overlay.custom(&input, w, h, |u| log.draw_at(u, &lines[..1], 0));
        let out = overlay.custom(&input, w, h, |u| log.draw_at(u, &lines, 11_000));
        assert!(!out.list.quads.is_empty(), "lines drawn");
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
        // Ink only inside the list rect (40, 910, 1200, 770 at 1080 / 2160).
        let s = h as f32 / 2160.;
        let (rx0, ry0, rx1, ry1) = ((40. * s) as u32, (910. * s) as u32, ((40. + 1200.) * s).ceil() as u32, ((910. + 770.) * s).ceil() as u32);
        let mut inked_rows = std::collections::BTreeSet::new();
        for y in 0..h {
            for x in 0..w {
                let a = rgba[((y * w + x) * 4 + 3) as usize];
                if a > 0 {
                    assert!(x >= rx0 && x <= rx1 && y >= ry0 && y <= ry1, "ink outside the list rect at {x},{y}");
                    inked_rows.insert((y as f32 / (50. * s)) as u32);
                }
            }
        }
        // Lines 2..4 with the long one wrapped: at least four entry rows.
        assert!(inked_rows.len() >= 4, "{inked_rows:?}");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("message_log_1920x1080.rgba");
            std::fs::write(&path, &rgba).expect("dump");
            eprintln!("wire_message_log: wrote {}", path.display());
        }
        // After the 10 s the remaining lines expire.
        let out = overlay.custom(&input, w, h, |u| log.draw_at(u, &lines, 11_000 + SHOW_MS));
        assert!(out.list.quads.is_empty(), "expired lines are not drawn");
        // Toggling expanded Message Log (`M`) reveals expired lines over a backdrop.
        log.toggle();
        assert!(log.is_expanded());
        let out = overlay.custom(&input, w, h, |u| log.draw_at(u, &lines, 11_000 + SHOW_MS));
        assert!(!out.list.quads.is_empty(), "expanded message log draws expired lines");
        log.set_expanded(false);
        let out = overlay.custom(&input, w, h, |u| log.draw_at(u, &lines, 11_000 + SHOW_MS));
        assert!(out.list.quads.is_empty(), "collapsed message log hides expired lines again");
    }

    #[test]
    fn message_log_fade_curve_scrollback_and_local_notice() {
        assert_eq!(line_fade_alpha(0, false), 1.0);
        assert_eq!(line_fade_alpha(SHOW_MS - FADE_TAIL_MS, false), 1.0);
        let mid = line_fade_alpha(SHOW_MS - FADE_TAIL_MS / 2, false);
        assert!(mid > 0.45 && mid < 0.55, "mid fade alpha={mid}");
        assert_eq!(line_fade_alpha(SHOW_MS, false), 0.0);
        assert_eq!(line_fade_alpha(SHOW_MS + 5_000, true), 1.0, "expanded never fades");

        let mut log = MessageLogPresenter {
            layout: None,
            start: Instant::now(),
            first_seen: BTreeMap::new(),
            reported: Vec::new(),
            expanded: false,
            scroll_offset: 0,
            local_lines: Vec::new(),
            local_seq: 0,
        };
        log.push_local("FPS display enabled.", 4);
        assert_eq!(log.local_lines.len(), 1);
        assert!(log.local_lines[0].seq >= LOCAL_SEQ_BASE);
        // Wheel scroll works only while expanded and resets cleanly on collapse.
        log.scroll_wheel(3);
        assert_eq!(log.scroll_offset, 0);
        log.toggle();
        log.scroll_wheel(2);
        assert_eq!(log.scroll_offset, 4);
        log.scroll_wheel(-1);
        assert_eq!(log.scroll_offset, 2);
        log.toggle();
        assert_eq!(log.scroll_offset, 0);
    }
}
