//! Small widgets for the windows of mods, in layout units relative to the panel.

use std::collections::HashMap;

use d2r_ui::assets::Face;
use d2r_ui::draw::Rect;
use d2r_ui::text::{HAlign, Style, VAlign};
use d2r_ui::ui::{ScrollParts, Ui, id};

pub type Color = [f32; 4];
pub const PANE: Color = [0.055, 0.045, 0.038, 0.94];
pub const HEADER: Color = [0.10, 0.082, 0.058, 0.97];
pub const BORDER: Color = [0.46, 0.36, 0.20, 0.88];
pub const ROWS: [Color; 2] = [[0.068, 0.056, 0.048, 0.80], [0.092, 0.077, 0.064, 0.80]];
pub const HOVER: Color = [0.165, 0.132, 0.082, 0.92];
pub const SELECTED: Color = [0.235, 0.178, 0.088, 0.95];
pub const SELECTED_BORDER: Color = [0.84, 0.67, 0.33, 0.96];
pub const GOLD: Color = [0.89, 0.76, 0.49, 1.0];
pub const LIGHT: Color = [0.98, 0.92, 0.78, 1.0];
pub const TEXT: Color = [0.86, 0.82, 0.74, 1.0];
pub const MUTED: Color = [0.64, 0.59, 0.52, 1.0];
pub const GOOD: Color = [0.45, 0.85, 0.40, 1.0];
pub const BAD: Color = [0.95, 0.42, 0.36, 1.0];

pub const SIZE: f32 = 34.0;
pub const LINE: f32 = 50.0;
const MARGIN: f32 = 14.0;

/// What text fields and lists keep between frames.
#[derive(Default)]
pub struct Widgets {
    pub focus: Option<String>,
    pub fields: HashMap<String, String>,
    /// The field Enter was pressed in.
    pub submitted: Option<String>,
    to_end: Option<String>,
}

impl Widgets {
    pub fn value(&self, field: &str) -> &str {
        self.fields.get(field).map_or("", String::as_str)
    }

    pub fn set(&mut self, field: &str, text: impl Into<String>) {
        self.fields.insert(field.into(), text.into());
    }

    pub fn typed(&mut self, text: &str) {
        let Some(focus) = self.focus.clone() else { return };
        let value = self.fields.entry(focus).or_default();
        for c in text.chars().filter(|c| !c.is_control()) {
            if value.chars().count() < 600 {
                value.push(c);
            }
        }
    }

    pub fn backspace(&mut self, word: bool) {
        let Some(value) = self.focus.as_ref().and_then(|f| self.fields.get_mut(f)) else { return };
        value.pop();
        while word && value.chars().last().is_some_and(|c| !c.is_whitespace()) {
            value.pop();
        }
    }
}

/// The widgets of one frame.
pub struct Kit<'k, 'u> {
    pub ui: &'k mut Ui<'u>,
    pub w: &'k mut Widgets,
    pub origin: [f32; 2],
    /// Pixels per layout unit.
    pub scale: f32,
    pub pressed: bool,
}

/// Keys that a mod's window takes besides text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    Backspace { word: bool },
}

/// Width, height, origin in pixels and scale of a mod's window.
pub fn window_area(ui: &Ui<'_>, size: [u32; 2]) -> (f32, f32, [f32; 2], f32) {
    let scale = ui.px(1.0);
    let screen = [size[0] as f32 / scale, size[1] as f32 / scale];
    let (w, h) = ((screen[0] - 60.0).min(3500.0), (screen[1] - 60.0).min(2040.0));
    (w, h, [(screen[0] - w) * 0.5 * scale, (screen[1] - h) * 0.5 * scale], scale)
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

pub fn style(size: f32, color: Color) -> Style {
    Style::new(Face::Formal, size, color)
}

fn scroll_parts() -> ScrollParts {
    ScrollParts {
        background: String::new(),
        up: r"FrontEnd\HD\Final\FrontEnd_ScrollUpBtn".into(),
        down: r"FrontEnd\HD\Final\FrontEnd_ScrollDownBtn".into(),
        thumb: r"FrontEnd\HD\Final\FrontEnd_ScrollIndicator".into(),
        wheel_amount: 3.0 * LINE,
        button_amount: 2.0 * LINE,
        button_delay_s: 0.1,
        wheel_sound: None,
        button_sound: None,
    }
}

impl Kit<'_, '_> {
    fn px(&self, r: Rect) -> Rect {
        Rect::new(self.origin[0] + r.x * self.scale, self.origin[1] + r.y * self.scale, r.w * self.scale, r.h * self.scale)
    }

    /// The frame of a mod's window with its tabs. Returns a chosen tab, and whether the window is to close.
    pub fn window(&mut self, w: f32, h: f32, title: &str, tabs: &[&str], current: Option<usize>) -> (Option<usize>, bool) {
        self.frame(rect(0.0, 0.0, w, h), PANE, BORDER);
        self.fill(rect(3.0, 3.0, w - 6.0, 84.0), HEADER);
        self.title(rect(36.0, 3.0, 520.0, 84.0), title);
        let (mut x, mut chosen) = (600.0, None);
        for (i, label) in tabs.iter().enumerate() {
            let width = self.width(label, SIZE) + 60.0;
            if self.chip(&format!("tab/{label}"), rect(x, 16.0, width, 58.0), label, current == Some(i), true) {
                chosen = Some(i);
            }
            x += width + 10.0;
        }
        (chosen, self.button("close", rect(w - 76.0, 16.0, 58.0, 58.0), "X", true))
    }

    pub fn fill(&mut self, r: Rect, color: Color) {
        let r = self.px(r);
        self.ui.fill(r, color);
    }

    pub fn frame(&mut self, r: Rect, color: Color, border: Color) {
        self.fill(r, color);
        let t = 3.0;
        for edge in [rect(r.x, r.y, r.w, t), rect(r.x, r.bottom() - t, r.w, t), rect(r.x, r.y, t, r.h), rect(r.right() - t, r.y, t, r.h)] {
            self.fill(edge, border);
        }
    }

    pub fn width(&self, text: &str, size: f32) -> f32 {
        self.ui.text_width(text, &style(size, TEXT)) / self.scale
    }

    /// One line of text, shortened to the width of `r`.
    pub fn label(&mut self, r: Rect, text: &str, color: Color) {
        self.label_as(r, text, SIZE, color, HAlign::Left);
    }

    pub fn label_as(&mut self, r: Rect, text: &str, size: f32, color: Color, align: HAlign) {
        let mut text = text.to_string();
        if self.width(&text, size) > r.w {
            while !text.is_empty() && self.width(&text, size) + self.width("...", size) > r.w {
                text.pop();
            }
            text += "...";
        }
        let r = self.px(r);
        self.ui.text(&text, &style(size, color).align(align, VAlign::Center), r);
    }

    pub fn title(&mut self, r: Rect, text: &str) {
        let r = self.px(r);
        self.ui.text(text, &Style::new(Face::Exocet, 38.0, GOLD), r);
    }

    /// The lines `text` takes in a width.
    pub fn wrapped(&self, text: &str, width: f32) -> Vec<String> {
        self.wrapped_as(text, width, SIZE)
    }

    pub fn wrapped_as(&self, text: &str, width: f32, size: f32) -> Vec<String> {
        let mut wrapping = style(size, TEXT);
        wrapping.wrap = true;
        self.ui.wrap_lines(text, &wrapping, width * self.scale).unwrap_or_else(|| vec![text.to_string()])
    }

    /// Wrapped lines one below the other, `size * 1.24` apart, in the middle of `r`.
    pub fn paragraph(&mut self, r: Rect, lines: &[String], size: f32, color: Color) {
        let step = size * 1.24;
        let top = r.y + (r.h - step * lines.len() as f32) * 0.5;
        for (i, line) in lines.iter().enumerate() {
            self.label_as(rect(r.x, top + i as f32 * step, r.w, step), line, size, color, HAlign::Left);
        }
    }

    pub fn clicked(&mut self, name: &str, r: Rect, enabled: bool) -> (bool, bool) {
        let r = self.px(r);
        let resp = self.ui.interact(id(&["mods", name]), r, enabled);
        (resp.clicked, resp.hovered)
    }

    pub fn button(&mut self, name: &str, r: Rect, label: &str, enabled: bool) -> bool {
        self.chip(name, r, label, false, enabled)
    }

    /// A button that can be marked as the chosen one.
    pub fn chip(&mut self, name: &str, r: Rect, label: &str, chosen: bool, enabled: bool) -> bool {
        let (clicked, hovered) = self.clicked(name, r, enabled);
        let (fill, border) = if chosen { (SELECTED, SELECTED_BORDER) } else if hovered { (HOVER, BORDER) } else { (HEADER, BORDER) };
        self.frame(r, fill, border);
        let color = if !enabled { [MUTED[0], MUTED[1], MUTED[2], 0.5] } else if chosen { LIGHT } else { GOLD };
        let inset = (r.w * 0.04).min(8.0);
        self.label_as(rect(r.x + inset, r.y, r.w - 2.0 * inset, r.h), label, SIZE, color, HAlign::Center);
        clicked
    }

    /// An installed picture as large as fits into `r`. False when there is none.
    pub fn picture(&mut self, sheet: &str, r: Rect, tint: Color) -> bool {
        let Some(sheet) = self.ui.sheet(sheet) else { return false };
        let size = [sheet.frame_w as f32, sheet.h as f32];
        let fit = (r.w / size[0]).min(r.h / size[1]);
        let (w, h) = (size[0] * fit, size[1] * fit);
        let at = self.px(rect(r.x + (r.w - w) * 0.5, r.y + (r.h - h) * 0.5, w, h));
        self.ui.image_in(&sheet, 0, at, tint);
        true
    }

    /// Buttons side by side as wide as their labels, wrapped into `width`. Returns the clicked index and the height.
    pub fn chips(&mut self, name: &str, x: f32, y: f32, width: f32, labels: &[&str], chosen: impl Fn(usize) -> bool) -> (Option<usize>, f32) {
        let (mut at, mut clicked) = ([x, y], None);
        for (i, label) in labels.iter().enumerate() {
            let w = self.width(label, SIZE) + 40.0;
            if at[0] + w > x + width && at[0] > x {
                at = [x, at[1] + LINE + 8.0];
            }
            if self.chip(&format!("{name}/{i}"), rect(at[0], at[1], w, LINE), label, chosen(i), true) {
                clicked = Some(i);
            }
            at[0] += w + 8.0;
        }
        (clicked, at[1] + LINE - y)
    }

    pub fn check(&mut self, name: &str, r: Rect, label: &str, value: bool) -> bool {
        let (clicked, hovered) = self.clicked(name, r, true);
        let side = 34.0;
        let square = rect(r.x, r.y + (r.h - side) * 0.5, side, side);
        self.frame(square, if hovered { HOVER } else { PANE }, BORDER);
        if value {
            self.fill(rect(square.x + 9.0, square.y + 9.0, side - 18.0, side - 18.0), SELECTED_BORDER);
        }
        self.label(rect(r.x + side + 14.0, r.y, r.w - side - 14.0, r.h), label, TEXT);
        clicked
    }

    /// A text field. Returns true while it has the focus.
    pub fn field(&mut self, name: &str, r: Rect, hint: &str) -> bool {
        self.field_as(name, r, hint, false)
    }

    /// A text field that shows only how many characters it holds.
    pub fn secret_field(&mut self, name: &str, r: Rect, hint: &str) -> bool {
        self.field_as(name, r, hint, true)
    }

    fn field_as(&mut self, name: &str, r: Rect, hint: &str, secret: bool) -> bool {
        let (_, hovered) = self.clicked(name, r, true);
        if self.pressed {
            if hovered {
                self.w.focus = Some(name.into());
            } else if self.w.focus.as_deref() == Some(name) {
                self.w.focus = None;
            }
        }
        let focused = self.w.focus.as_deref() == Some(name);
        self.frame(r, if hovered { HOVER } else { [0.02, 0.018, 0.015, 0.95] }, if focused { SELECTED_BORDER } else { BORDER });
        let mut value = self.w.value(name).to_string();
        if secret {
            value = "*".repeat(value.chars().count());
        }
        let inner = rect(r.x + MARGIN, r.y, r.w - 2.0 * MARGIN, r.h);
        if value.is_empty() && !focused {
            self.label(inner, hint, MUTED);
        } else {
            // The end of the text, where typing goes on, stays in sight.
            while self.width(&value, SIZE) > inner.w - 16.0 && !value.is_empty() {
                value.remove(0);
            }
            self.label(inner, &value, LIGHT);
            if focused {
                let x = inner.x + self.width(&value, SIZE) + 4.0;
                self.fill(rect(x, r.y + 9.0, 4.0, r.h - 18.0), LIGHT);
            }
        }
        focused
    }

    /// Enter was pressed in this field.
    pub fn submitted(&mut self, name: &str) -> bool {
        let hit = self.w.submitted.as_deref() == Some(name);
        if hit {
            self.w.submitted = None;
        }
        hit
    }

    /// A number that is typed or stepped. Returns the new value after a change.
    pub fn number(&mut self, name: &str, r: Rect, value: i64, [low, high]: [i64; 2], step: i64) -> Option<i64> {
        let side = r.h;
        let mut next = value;
        if self.button(&format!("{name}/less"), rect(r.x, r.y, side, side), "-", value > low) {
            next = value.saturating_sub(step);
        }
        if self.button(&format!("{name}/more"), rect(r.right() - side, r.y, side, side), "+", value < high) {
            next = value.saturating_add(step);
        }
        let had = self.w.focus.as_deref() == Some(name);
        if !had {
            self.w.set(name, value.to_string());
        }
        let has = self.field(name, rect(r.x + side + 4.0, r.y, r.w - 2.0 * side - 8.0, r.h), "");
        if next != value {
            self.w.focus = self.w.focus.take().filter(|f| f != name);
        } else if had || has {
            next = self.w.value(name).trim().parse().unwrap_or(value);
            if self.submitted(name) {
                self.w.focus = None;
            }
        }
        let next = next.clamp(low, high);
        (next != value).then_some(next)
    }

    /// A scrolled list of equally high rows; only the visible ones are drawn. `row` gets the row's rectangle.
    pub fn list(&mut self, name: &str, view: Rect, row_height: f32, count: usize, mut row: impl FnMut(&mut Self, usize, Rect)) {
        self.scrolled(name, view, count as f32 * row_height, |k, inner, offset| {
            let first = (offset / row_height) as usize;
            let last = count.min(((offset + inner.h) / row_height).ceil() as usize);
            for i in first..last {
                row(k, i, rect(inner.x, inner.y + i as f32 * row_height - offset, inner.w, row_height));
            }
        });
    }

    /// A scrolled list whose rows have the given heights.
    pub fn stack(&mut self, name: &str, view: Rect, heights: &[f32], mut row: impl FnMut(&mut Self, usize, Rect)) {
        self.scrolled(name, view, heights.iter().sum(), |k, inner, offset| {
            let mut y = inner.y - offset;
            for (i, h) in heights.iter().enumerate() {
                if y + h > inner.y && y < inner.bottom() {
                    row(k, i, rect(inner.x, y, inner.w, *h));
                }
                y += h;
            }
        });
    }

    /// The width of the rows of a list in a view of this width.
    pub fn row_width(&self, view: f32) -> f32 {
        view - self.ui.sheet_px(&scroll_parts().up)[0] / self.scale - 12.0
    }

    fn scrolled(&mut self, name: &str, view: Rect, height: f32, rows: impl FnOnce(&mut Self, Rect, f32)) {
        self.frame(view, PANE, BORDER);
        let parts = scroll_parts();
        let bar = self.ui.sheet_px(&parts.up)[0] / self.scale;
        let inner = rect(view.x + 4.0, view.y + 4.0, view.w - bar - 12.0, view.h - 8.0);
        let (view_px, bar_px) = (self.px(inner), self.px(rect(view.right() - bar - 4.0, view.y + 4.0, bar, view.h - 8.0)));
        let content = height * self.scale;
        if self.w.to_end.as_deref() == Some(name) {
            self.w.to_end = None;
            self.ui.st.scroll.insert(id(&[&format!("mods/{name}")]), (content - view_px.h).max(0.0));
        }
        let offset = self.ui.scroll(&format!("mods/{name}"), &parts, view_px, content, bar_px) / self.scale;
        self.ui.push_clip(view_px);
        rows(self, inner, offset);
        self.ui.pop_clip();
    }

    /// The list shows its last rows in the next frame.
    pub fn scroll_to_end(&mut self, name: &str) {
        self.w.to_end = Some(name.into());
    }

    /// A clickable list row with a name and a note under it or beside it.
    pub fn row(&mut self, name: &str, r: Rect, index: usize, text: &str, note: &str, color: Color, chosen: bool) -> bool {
        let (clicked, hovered) = self.clicked(name, r, true);
        self.fill(r, if chosen { SELECTED } else if hovered { HOVER } else { ROWS[index % 2] });
        let inner = rect(r.x + MARGIN, r.y, r.w - 2.0 * MARGIN, r.h);
        if note.is_empty() {
            self.label(inner, text, color);
        } else if r.h > 70.0 {
            self.label(rect(inner.x, r.y + 4.0, inner.w, r.h * 0.5), text, color);
            self.label_as(rect(inner.x, r.y + r.h * 0.5 - 2.0, inner.w, r.h * 0.5), note, 27.0, MUTED, HAlign::Left);
        } else {
            self.label(rect(inner.x, r.y, inner.w * 0.6, r.h), text, color);
            self.label_as(rect(inner.x + inner.w * 0.6, r.y, inner.w * 0.4, r.h), note, 27.0, MUTED, HAlign::Right);
        }
        clicked
    }

    /// Text lines in a scrolled box, each with its colour.
    pub fn lines(&mut self, name: &str, view: Rect, lines: &[(String, Color)]) {
        self.list(name, view, 44.0, lines.len(), |k, i, r| {
            k.label(rect(r.x + 12.0, r.y, r.w - 20.0, r.h), &lines[i].0, lines[i].1);
        });
    }
}
