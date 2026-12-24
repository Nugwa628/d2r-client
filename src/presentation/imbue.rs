//! The item slot window of the Horadric Orifice (0x58 / 0x44, `wire::item_slot`), drawn with the
//! installed `imbueitemspanelhd.json`.
//!
//! Object mode opens on 0x58 action 0. It shows a background and two buttons, OK (0xD49) and Close (0x102F).
//! Only NPC mode shows instructions. While waiting, show string 0xD19. Closing restores the cursor item.
//!
//! Port (MEASURED from the installed layout, root `ImbueItemsPanel`, `$LeftPanelAnchor`, `$LeftPanelRect`):
//! - Drawn: `LeftBorderImage`, `Background` (`PANEL\ImbueItem\ImbueItem_BG`), `LeftHinge`, the item placed in the slot
//!   centred in `ItemDropRegion` (an `ImbueSocketWidget`, 335 x 444), `AcceptModeButton` (the transmute button art,
//!   tooltip `@KeyAccept`) for tab 0, and `Cancel` (`closebtn_4x`, `cursor_close_window_hd`, `@strClose`) for tab 1.
//!   `ClickCatcher` and `LeftClickCatcher` take the clicks on the panel.
//! - UNRESOLVED (AUTHORED choice until a retail capture of the orifice): which nodes the D2R panel shows in the object
//!   mode. `Title` and `ConfirmWithText` say `@Upgrade` and `UpgradeModeBackground` names the upgrade mode, so they are
//!   not drawn; the title stays empty. In the waiting state `TopText` shows the classic string 0xD19 (the classic
//!   draws it as a dialog).
//! - A click in `ItemDropRegion` queues `WireCommand::SlotClick` (the 400 ms throttle and the `hst` check are the
//!   state's), the accept button `SlotAccept` (0x44 state 3), the close button and Esc `SlotCancel` (0x44 state 2).
//! - In NPC mode, Charsi, Larzuk and Anya open the panel from their reward rows. `TopText` shows their
//!   instructions (0x275C, 0x58DE and 0x58DB respectively) until the
//!   submit, then the waiting text; the accept tab's tooltip is the row's own string (0xFB1, 0x58DC, 0x58DD), which
//!   `Title` also shows (AUTHORED: the installed panel's title node is its upgrade mode's otherwise). The submit is
//!   `WireCommand::ItemService` through `SlotAccept`; close and Esc end the NPC interaction (`wire::item_slot`).
//! - While the server's cursor item occupies the slot, the window hides it at the pointer.

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::inventory::cursor_item::CursorItem;
use d2r_ui::jsonc::{num, rect_of, xy_of, LRect};
use d2r_ui::style::style_of;
use d2r_ui::text::Style;
use d2r_ui::ui::{id, Frames, Ui};
use serde_json::Value;

use crate::wire::commands::WireCommand;
use crate::wire::item_slot::{ItemSlotView, SlotState};
use d2_gs::npc_menu::MenuEntry;
use crate::wire::strings::ClassicStrings;

pub(super) const LAYOUT: &str = "imbueitemspanelhd.json";
/// `TransactionResults1`: "Waiting for confirmation of transaction..." (classic id).
pub(super) const WAITING_STRING: u16 = 0xD19;

/// Each NPC uses the menu row for the title and accept tooltip, followed by a separate instruction string.
pub(super) fn service_strings(entry: MenuEntry) -> Option<(u16, u16)> {
    match entry {
        MenuEntry::Imbue => Some((0x0FB1, 0x275C)),
        MenuEntry::AddSockets => Some((0x58DC, 0x58DE)),
        MenuEntry::Personalize => Some((0x58DD, 0x58DB)),
        _ => None,
    }
}

struct Sprite {
    rect: LRect,
    sheet: String,
}

struct Button {
    rect: LRect,
    sheet: String,
    frames: Frames,
    sound: Option<String>,
    tip: String,
}

pub(super) struct ImbueLayout {
    anchor: [f32; 2],
    rect: LRect,
    scale: f32,
    images: Vec<Sprite>,
    top_text: (LRect, Style),
    /// The `Title` node (NPC mode only); None when the installed node has no rect or style.
    title: Option<(LRect, Style)>,
    drop: LRect,
    accept: Button,
    cancel: Button,
}

fn sprite(a: &Assets, name: &str) -> Result<Sprite, String> {
    let f = a.fields(LAYOUT, name);
    let sheet = f.get("filename").and_then(Value::as_str).ok_or(format!("{LAYOUT}: {name} filename"))?.to_string();
    Ok(Sprite { rect: rect_of(f.get("rect")), sheet })
}

fn button(a: &Assets, name: &str) -> Result<Button, String> {
    let c = a.fields(LAYOUT, name);
    let sheet = c.get("filename").and_then(Value::as_str).ok_or(format!("{LAYOUT}: {name} filename"))?.to_string();
    let d = Frames::default();
    let frame = |k: &str, v: u32| num(c.get(k)).map_or(v, |n| n as u32);
    Ok(Button {
        rect: rect_of(c.get("rect")),
        sheet,
        frames: Frames {
            normal: frame("normalFrame", d.normal),
            pressed: frame("pressedFrame", d.pressed),
            disabled: frame("disabledFrame", d.disabled),
            hovered: frame("hoveredFrame", d.hovered),
        },
        sound: c.get("sound").and_then(Value::as_str).map(str::to_string),
        tip: c.get("tooltipString").and_then(Value::as_str).map(|t| a.text(t)).unwrap_or_default(),
    })
}

impl ImbueLayout {
    pub(super) fn load(a: &Assets) -> Result<Self, String> {
        let root = a.fields(LAYOUT, "ImbueItemsPanel");
        if root.is_null() {
            return Err(format!("{LAYOUT}: ImbueItemsPanel not read"));
        }
        let images = ["LeftBorderImage", "Background", "LeftHinge"].iter().map(|n| sprite(a, n)).collect::<Result<Vec<_>, _>>()?;
        let t = a.fields(LAYOUT, "TopText");
        let style = t.get("style").filter(|s| s.is_object()).ok_or(format!("{LAYOUT}: TopText style"))?;
        let drop = a.fields(LAYOUT, "ItemDropRegion");
        if drop.get("rect").is_none() {
            return Err(format!("{LAYOUT}: ItemDropRegion rect"));
        }
        let rect = root.get("rect");
        Ok(ImbueLayout {
            anchor: xy_of(root.get("anchor")),
            rect: rect_of(rect),
            scale: num(rect.and_then(|r| r.get("scale"))).filter(|s| *s > 0.).unwrap_or(1.),
            images,
            top_text: (rect_of(t.get("rect")), style_of(style)),
            title: {
                let n = a.fields(LAYOUT, "Title");
                n.get("rect").zip(n.get("style").filter(|s| s.is_object())).map(|(r, st)| (rect_of(Some(r)), style_of(st)))
            },
            drop: rect_of(drop.get("rect")),
            accept: button(a, "AcceptModeButton")?,
            cancel: button(a, "Cancel")?,
        })
    }
}

#[derive(Default)]
pub struct ImbuePresenter {
    /// None until the first draw; then the installed layout or None (logged).
    layout: Option<Option<ImbueLayout>>,
    /// The Legacy view draws its own side border: the HD one would cover its life globe.
    pub legacy_border: bool,
    requests: Vec<super::Action>,
    /// One cancel per open (Esc and the close button).
    cancel_queued: bool,
    /// One accept per placed item (blocks double-click before Waiting arrives).
    accept_queued: Option<u32>,
}

impl ImbuePresenter {
    pub fn take_requests(&mut self) -> Vec<super::Action> {
        std::mem::take(&mut self.requests)
    }

    fn cancel(&mut self) {
        if !self.cancel_queued {
            self.cancel_queued = true;
            self.requests.push(super::Action::Wire(WireCommand::SlotCancel));
        }
    }

    fn accept(&mut self, item: Option<u32>) {
        if let Some(id) = item
            && self.accept_queued != Some(id)
        {
            self.accept_queued = Some(id);
            self.requests.push(super::Action::Wire(WireCommand::SlotAccept));
        }
    }

    /// Esc / Clear Screen (window `close_panels` HOOK).
    pub fn escape(&mut self, view: Option<&ItemSlotView>) {
        if view.is_some_and(|v| v.state != SlotState::Closed) {
            self.cancel();
        }
    }

    /// Whether the window hides the hand item `cursor` (it is in the slot).
    pub fn holds(view: Option<&ItemSlotView>, cursor: Option<u32>) -> bool {
        cursor.is_some() && view.is_some_and(|v| matches!(v.state, SlotState::Placed | SlotState::Waiting) && v.item == cursor)
    }

    /// Draws the open window; `placed` is the hand item shown in the slot. Returns its screen rect, or None.
    pub fn draw(&mut self, u: &mut Ui<'_>, view: Option<&ItemSlotView>, placed: Option<&CursorItem<'_>>) -> Option<Rect> {
        let Some(view) = view.filter(|v| v.state != SlotState::Closed) else {
            self.cancel_queued = false;
            self.accept_queued = None;
            return None;
        };
        if view.state != SlotState::Placed || self.accept_queued != view.item {
            self.accept_queued = None;
        }
        if self.layout.is_none() {
            self.layout = Some(ImbueLayout::load(u.assets).map_err(|e| eprintln!("d2r-client presentation: item slot: {e}")).ok());
        }
        let Some(l) = self.layout.as_ref().and_then(Option::as_ref) else { return None };
        let o = u.anchored(l.anchor, [l.rect.x, l.rect.y]);
        let output_scale = u.scale;
        let s = output_scale * l.scale;
        u.scale = s;
        let at = |r: LRect| Rect::new(o[0] + r.x * s, o[1] + r.y * s, r.w * s, r.h * s);
        let bounds = Rect::new(o[0], o[1], l.rect.w * s, l.rect.h * s);
        u.interact(id(&["imbue", "click_catcher"]), bounds, true);
        for img in l.images.iter().skip(usize::from(self.legacy_border)) {
            let r = at(img.rect);
            u.image(&img.sheet, 0, [r.x, r.y], [1.; 4]);
        }
        let drop = at(l.drop);
        let shown = placed.filter(|p| Self::holds(Some(view), Some(p.id)));
        if let Some(item) = shown {
            if let Some(sheet) = item.icon.and_then(|name| u.sheet(name)) {
                let size = [u.px(sheet.frame_w as f32), u.px(sheet.h as f32)];
                let r = Rect::new(drop.x + (drop.w - size[0]) * 0.5, drop.y + (drop.h - size[1]) * 0.5, size[0], size[1]);
                u.image_in(&sheet, 0, r, [1.; 4]);
            } else {
                u.text(item.label, &l.top_text.1, drop);
            }
        }
        let drop_click = u.interact(id(&["imbue", "drop"]), drop, view.state != SlotState::Waiting).clicked;
        let service = view.service.and_then(|s| service_strings(s.entry));
        if view.state == SlotState::Waiting
            && let Some(text) = ClassicStrings::installed().get(WAITING_STRING)
        {
            u.text(text, &l.top_text.1, at(l.top_text.0));
        } else if let Some(text) = service.and_then(|(_, instruction)| ClassicStrings::installed().get(instruction)) {
            u.text(text, &l.top_text.1, at(l.top_text.0));
        }
        if let (Some((title, _)), Some((rect, style))) = (service, l.title.as_ref())
            && let Some(text) = ClassicStrings::installed().get(title)
        {
            u.text(text, style, at(*rect));
        }
        let service_tip = service.and_then(|(title, _)| ClassicStrings::installed().get(title));
        let plain = Style { ..l.top_text.1 };
        let mut clicked = [false; 2];
        for (i, b) in [&l.accept, &l.cancel].into_iter().enumerate() {
            let c = at(b.rect);
            let enabled = i == 1 || (view.state == SlotState::Placed && shown.is_some() && self.accept_queued.is_none());
            clicked[i] = u.button(if i == 0 { "imbue_accept" } else { "imbue_cancel" }, &b.sheet, b.frames, [c.x, c.y], "", &plain, enabled, false, b.sound.as_deref()).clicked;
            let tip_text = if i == 0 { service_tip.unwrap_or(b.tip.as_str()) } else { b.tip.as_str() };
            if !tip_text.is_empty() {
                let tip = d2r_ui::options::tip_style(u, &Value::Null);
                let size = u.sheet_px(&b.sheet);
                u.tooltip(id(&["imbue", if i == 0 { "accept_tip" } else { "cancel_tip" }]), Rect::new(c.x, c.y, size[0], size[1]), tip_text, &tip);
            }
        }
        u.scale = output_scale;
        if drop_click {
            self.requests.push(super::Action::Wire(WireCommand::SlotClick));
        }
        if clicked[0] {
            self.accept(shown.map(|item| item.id));
        }
        if clicked[1] {
            self.cancel();
        }
        Some(bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::Action;

    #[test]
    fn wire_item_slot_window_queues_one_cancel_and_hides_the_placed_item() {
        let mut p = ImbuePresenter::default();
        p.escape(Some(&ItemSlotView::default()));
        assert!(p.take_requests().is_empty(), "a closed window takes no Esc");
        let open = ItemSlotView { object: Some(7), state: SlotState::Empty, ..Default::default() };
        p.escape(Some(&open));
        p.escape(Some(&open));
        assert_eq!(p.take_requests(), vec![Action::Wire(WireCommand::SlotCancel)], "one cancel per open");
        let placed = ItemSlotView { object: Some(7), state: SlotState::Placed, item: Some(9), ..Default::default() };
        assert!(ImbuePresenter::holds(Some(&placed), Some(9)));
        assert!(!ImbuePresenter::holds(Some(&placed), Some(10)) && !ImbuePresenter::holds(Some(&open), Some(9)));
        assert!(!ImbuePresenter::holds(None, Some(9)) && !ImbuePresenter::holds(Some(&placed), None));

        // One SlotAccept per placed item; none when nothing is held; resets for a different item.
        let mut p = ImbuePresenter::default();
        p.accept(None);
        assert!(p.take_requests().is_empty(), "empty slot cannot queue SlotAccept");
        p.accept(Some(9));
        p.accept(Some(9));
        assert_eq!(p.take_requests(), vec![Action::Wire(WireCommand::SlotAccept)], "double-click queues one accept");
        p.accept(Some(10));
        assert_eq!(p.take_requests(), vec![Action::Wire(WireCommand::SlotAccept)], "new item may be accepted");
    }

    /// Requires the installed layout, localized instruction and fonts.
    #[test]
    fn wire_item_slot_window_draws_the_installed_layout() {
        use d2r_ui::assets::GameReader;
        use d2r_ui::options::store::{MemBackend, Store};
        d2r_assets::gamefiles::require(); // the classic strings of the NPC mode read the active game files
        let reader = GameReader::new().expect("the installed game files");
        let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        let mut overlay = super::super::window::configured_overlay(Box::new(reader), settings).expect("overlay");
        let l = ImbueLayout::load(&overlay.assets).expect("installed imbueitemspanelhd.json");
        assert_eq!((l.drop.x, l.drop.y, l.drop.w, l.drop.h), (411., 570., 335., 444.));
        assert_eq!((l.accept.rect.x, l.accept.rect.y, l.accept.frames.hovered), (520., 1084., 2));
        assert_eq!((l.cancel.rect.x, l.cancel.rect.y, l.cancel.frames.hovered), (1075., 9., 3));
        assert_eq!(l.images.iter().map(|i| i.sheet.as_str()).nth(1), Some("PANEL\\ImbueItem\\ImbueItem_BG"));
        let (w, h) = (1920u32, 1080u32);
        // Measure the actual Imbue instruction in TopText before comparing the two panel rasters.
        let (top, style) = l.top_text;
        let (_, instruction) = service_strings(MenuEntry::Imbue).unwrap();
        let hint = ClassicStrings::installed().get(instruction).expect("localized Imbue instruction");
        let mut line_height = 0.;
        overlay.custom(&Default::default(), w, h, |u| {
            u.scale *= l.scale;
            let width = top.w * u.scale;
            assert!(u.text_width(hint, &style) > width, "the regression needs an overwide instruction");
            let lines = u.wrap_lines(hint, &style, width).expect("TopText must wrap the instruction");
            assert!(lines.iter().all(|line| u.text_width(line, &style) <= width), "{lines:?}");
            line_height = u.line_h(&style) * style.leading;
        });
        let panel_width = l.rect.w;
        let mut p = ImbuePresenter { layout: Some(Some(l)), ..Default::default() };
        let ink = |rgba: &[u8]| rgba.chunks(4).filter(|p| p[3] > 0).count();
        let mut raster = |p: &mut ImbuePresenter, view: &ItemSlotView, input: d2r_ui::ui::Input| {
            let mut bounds = None;
            let out = overlay.custom(&input, w, h, |u| bounds = p.draw(u, Some(view), None));
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
            (bounds, rgba)
        };
        let open = ItemSlotView { object: Some(7), state: SlotState::Empty, ..Default::default() };
        let (bounds, empty) = raster(&mut p, &open, Default::default());
        let bounds = bounds.expect("drawn while open");
        assert!(bounds.x >= 0. && bounds.x + bounds.w <= w as f32 / 2. + 1. && bounds.h > 500., "the left panel {bounds:?}");
        assert!(ink(&empty) > 100_000, "the background is drawn");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("item_slot_empty_1920x1080.rgba");
            std::fs::write(&path, &empty).expect("dump");
            eprintln!("wire_item_slot: wrote {}", path.display());
        }
        assert!(raster(&mut p, &ItemSlotView::default(), Default::default()).0.is_none(), "closed: nothing drawn");
        // Scan the full screen width so a line extending past either panel edge is still detected.
        let imbue = ItemSlotView { service: Some(crate::wire::item_slot::NpcService { npc: 3, entry: MenuEntry::Imbue }), ..open.clone() };
        let (npc_bounds, npc) = raster(&mut p, &imbue, Default::default());
        assert_eq!(npc_bounds.map(|b| b.arr()), Some(bounds.arr()));
        let s = bounds.w / panel_width;
        let band_top = (bounds.y + top.y * s - line_height) as usize;
        let band_bottom = (bounds.y + (top.y + top.h) * s + line_height).ceil() as usize;
        let (mut x0, mut x1, mut y0, mut y1) = (usize::MAX, 0, usize::MAX, 0);
        for y in band_top..band_bottom.min(h as usize) {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                if npc[i..i + 4] != empty[i..i + 4] {
                    (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
                }
            }
        }
        assert!(x1 > x0, "the instruction is drawn ({:?})", ClassicStrings::installed_report());
        let (left, right) = (bounds.x + top.x * s, bounds.x + (top.x + top.w) * s);
        assert!(x0 as f32 >= left - 2. && x1 as f32 <= right + 2., "instruction ink x {x0}..{x1} inside TopText {left}..{right}");
        assert!((y1 - y0) as f32 > line_height, "expected multiple lines of ink, y {y0}..{y1}, line height {line_height}");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("item_slot_imbue_1920x1080.rgba");
            std::fs::write(&path, &npc).expect("dump");
            eprintln!("wire_item_slot: wrote {}", path.display());
        }
        // A click in the drop region queues the slot click (press, then release).
        let centre = [bounds.x + bounds.w * (411. + 167.) / 1162., bounds.y + bounds.h * (570. + 222.) / 1507.];
        let press = d2r_ui::ui::Input { cursor: centre, pressed: true, down: true, ..Default::default() };
        let release = d2r_ui::ui::Input { cursor: centre, released: true, ..Default::default() };
        raster(&mut p, &open, press);
        raster(&mut p, &open, release);
        let requests = p.take_requests();
        assert!(requests.contains(&Action::Wire(WireCommand::SlotClick)), "{requests:?}");
    }
}
