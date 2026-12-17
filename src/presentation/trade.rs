//! The player trade panel, drawn with the installed `tradelayouthd.json` from the server's trade
//! state (`crate::wire::player_trade::TradeView`). Its buttons queue [`super::Action::Wire`] trade buttons; the
//! window state changes only when the server's 0x77 frames say so.
//!
//! - **Shown** while the server's window state is 3 to 7, the original's open trade page. HYPOTHESIS: it draws over
//!   the left panel place, whatever is open there.
//! - **Root** `TradeLayout`: `$LeftPanelRect` at `$LeftPanelAnchor`, the left panel's place.
//! - **Drawn:** `background`, `LeftHinge`, the `Title` (`@NPCMenuTrade`), `name_them` / `name_us` (partner and
//!   local name; `altStyle` when the name does not fit), `gold_amount_them` / `gold_amount_us` (the partner's and
//!   the local trade gold; module note of `player_trade`), the two accept buttons and Close.
//! - **Accept buttons** (`PANEL\Trade\AcceptButton`) reflect `local_accepted` and `partner_accepted`.
//!   The local flag also covers a pending accept. Using `pressedFrame` for the green check is tentative.
//!   The layout names no disabled frame, so an inactive button keeps that frame.
//! - **`ready_us` click** (`TradePanelMessage:Confirm`): in state 3 or 5, Accept (C2S 0x4F 4 with the trade gold). In
//!   state 7 after our own accept, Unaccept (0x4F 7). HYPOTHESIS: the D2R button toggles.
//! - **Accept lockout.** Removing an item starts a roughly ten-second lockout for both players. The server
//!   sends 0x77 0x0E to begin and 0x77 0x0F to end it. An early accept can receive 0x77 6.
//!   While `TradeView::item_desc_pending` is set, `ready_us` ignores clicks and draws disabled frame 2
//!   (grey check). The partner's box stays unchanged. D2R appearance is unconfirmed.
//! - **Close click** (`TradePanelMessage:Close`) sends 0x4F 2 and plays the layout's sound.
//! - **Item grids** `grid_them` / `grid_us` (`InventoryGridWidget`, 10 x 4, `$ItemCellSize`): the partner's offer
//!   and ours (`crate::wire::trade_items`). Each item's picture is drawn from its footprint's top-left corner at
//!   its native size, or its label in the footprint without a picture (the ui grid item rule, `inventory`
//!   `draw_item` with `centred` false, as the cube grid draws).
//! - **Trade gold.** In trade mode the inventory gold button opens [`TradePresenter::open_gold`]. Confirming
//!   sends `player_trade::TradeButton::Gold` (0x4F 8 capped at carried gold, or 0x4F 7 in states 4 to 6)
//!   and plays the stash transfer cue.
//!   - The dialog is the shared ui `inventory::gold_drop` dialog on the installed `dropgoldmodalhd.json` with the
//!     title replaced by string 0xFCE. No trade gold modal is installed (HYPOTHESIS, as the stash dialogs).
//!   - While it is open the panels and the world take no clicks (window `gold_was_open` HOOK) and this panel's buttons
//!     neither.
//!   - KNOWN DIFFERENCE: the original's confirm with an empty or zero field sends 0x4F 8 with 0 (the offered gold is
//!     taken back); the shared dialog does not confirm 0, so the gold can only be raised or lowered to at least 1.
//!   - HYPOTHESIS: the D2R `gold_amount_us` box (a `TextBoxWidget` with a `@gld` tooltip, no `onClickMessage`) takes
//!     no click; only the inventory's gold button opens the dialog.
//! - **Moving items** (`crate::trade_actions`, the classic cursor flow). A released click on a `grid_us` cell
//!   queues [`super::Action::TradeItem`]: with the inventory panel's local carry, its offer at the footprint the
//!   inventory grid's rule gives (centred on the pointer, kept in the grid; 0x19 / 0x1C, then 0x18 page 2); with the
//!   server cursor item, its place there (0x18 page 2; an unknown size names the clicked cell); otherwise our item
//!   under the cell goes to the server cursor (0x19), and the inventory panel's server cursor place puts it down.
//!   The window feeds the carry each frame (`set_carry`, HOOK). `grid_them` takes no click: the partner's offer is
//!   display only (0x19 is invalid on page 1). The game state owner plans and guards every request. The item
//!   moves only with the server's item packets.
//! - `super::window::trade_window` controls other panels and the inventory beside the trade page.
//! - **UNRESOLVED.** The item tooltips, the `gemSocketFilename` sockets, and the `@gld` / `@strAcceptTrade` /
//!   `@strClose` tooltips. The request dialogs of states 1 and 2 are `super::trade_request`.

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::inventory::gold_drop::{GoldDropDialog, GoldDropEvent, GoldDropFrame, GoldDropKey, GoldDropLayout};
use d2r_ui::jsonc::{num, rect_of, xy_of, LRect};
use d2r_ui::style::style_of;
use d2r_ui::text::{HAlign, Style};
use d2r_ui::ui::{Frames, Ui};
use serde_json::Value;

use crate::presentation::ItemView;
use crate::wire::commands::WireCommand;
use crate::wire::player_trade::{TradeButton, TradeView};
use crate::wire::trade_items::TradeItems;
use crate::trade_actions::TradeItemMove;

pub(super) const LAYOUT: &str = "tradelayouthd.json";

struct Label {
    rect: LRect,
    style: Style,
    alt: Option<Style>,
}

/// An `InventoryGridWidget`: origin, cells and cell size in layout units.
struct Grid {
    origin: [f32; 2],
    cells: [u8; 2],
    cell: [f32; 2],
}

struct Button {
    rect: LRect,
    sheet: String,
    frames: Frames,
    sound: Option<String>,
}

pub(super) struct TradeLayout {
    anchor: [f32; 2],
    rect: LRect,
    scale: f32,
    images: Vec<(LRect, String)>,
    title: Option<(LRect, Style, String)>,
    name_them: Label,
    name_us: Label,
    gold_them: Label,
    gold_us: Label,
    ready_them: Button,
    ready_us: Button,
    close: Button,
    grid_them: Grid,
    grid_us: Grid,
}

fn grid(a: &Assets, name: &str) -> Result<Grid, String> {
    let f = a.fields(LAYOUT, name);
    let count = xy_of(f.get("cellCount"));
    let cell = xy_of(f.get("cellSize"));
    if count[0] < 1. || count[1] < 1. || cell[0] <= 0. || cell[1] <= 0. {
        return Err(format!("{LAYOUT}: {name} cells"));
    }
    Ok(Grid { origin: xy_of(f.get("rect")), cells: [count[0] as u8, count[1] as u8], cell })
}

/// What the pointer carries for our grid's clicks (module note: Moving items): the inventory panel's local carry
/// (id, bag cell or body location, size), else the server cursor item (id, size if known).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TradeCarry {
    local: Option<(u32, d2r_ui::inventory::Location, [u8; 2])>,
    server: Option<(u32, Option<[u8; 2]>)>,
}

impl TradeCarry {
    pub fn new(inventory: &d2r_ui::inventory::Inventory<'_>, selected: Option<u32>, server: Option<(u32, Option<[u8; 2]>)>) -> Self {
        let local = selected.and_then(|id| inventory.items.iter().find(|i| i.id == id)).map(|i| (i.id, i.location, i.size));
        Self { local, server }
    }
}

/// Maps a pointer pixel inside `grid_rect` to its `(column, row)` cell and that cell's pixel centre.
fn grid_cell_at(grid_rect: Rect, cells: [u8; 2], cursor: [f32; 2]) -> Option<((u8, u8), [f32; 2])> {
    if cells[0] == 0 || cells[1] == 0 || grid_rect.w <= 0. || grid_rect.h <= 0. || !grid_rect.contains(cursor) {
        return None;
    }
    let cell_w = grid_rect.w / f32::from(cells[0]);
    let cell_h = grid_rect.h / f32::from(cells[1]);
    let col = (((cursor[0] - grid_rect.x) / cell_w).floor().max(0.) as u8).min(cells[0] - 1);
    let row = (((cursor[1] - grid_rect.y) / cell_h).floor().max(0.) as u8).min(cells[1] - 1);
    let centre = [grid_rect.x + (f32::from(col) + 0.5) * cell_w, grid_rect.y + (f32::from(row) + 0.5) * cell_h];
    Some(((col, row), centre))
}

/// True when placing a carried item of `size` at `(column, row)` fits inside `cells` without
/// overlapping any other item in `ours`.
fn trade_footprint_fits(ours: &[ItemView], cells: [u8; 2], column: u8, row: u8, size: [u8; 2], ignore_id: u32) -> bool {
    if size[0] == 0 || size[1] == 0 {
        return false;
    }
    let right = u16::from(column) + u16::from(size[0]);
    let bottom = u16::from(row) + u16::from(size[1]);
    if right > u16::from(cells[0]) || bottom > u16::from(cells[1]) {
        return false;
    }
    !ours.iter().any(|item| {
        if item.id == ignore_id {
            return false;
        }
        let d2r_ui::inventory::Location::Bag { column: ox, row: oy } = item.location else { return false };
        let overlap_x = u16::from(column) < u16::from(ox) + u16::from(item.size[0]) && u16::from(ox) < right;
        let overlap_y = u16::from(row) < u16::from(oy) + u16::from(item.size[1]) && u16::from(oy) < bottom;
        overlap_x && overlap_y
    })
}

/// One click on our grid cell `hit` (module note: Moving items): the local carry is offered, the server cursor item
/// placed (its footprint by the inventory grid's rule; an unknown size names the clicked cell), else our item under
/// the cell goes to the cursor.
fn grid_click(carry: TradeCarry, ours: &[ItemView], hit: (u8, u8), cursor: [f32; 2], centre: [f32; 2]) -> Option<TradeItemMove> {
    use crate::trade_actions::footprint_from_hit;
    if let Some((item_id, from, size)) = carry.local {
        let (column, row) = footprint_from_hit(cursor, hit, centre, size);
        return Some(TradeItemMove::Offer { item_id, from, column, row });
    }
    if let Some((item_id, size)) = carry.server {
        let (column, row) = size.map_or(hit, |size| footprint_from_hit(cursor, hit, centre, size));
        return Some(TradeItemMove::PlaceCursor { item_id, column, row });
    }
    ours.iter()
        .find(|i| {
            let d2r_ui::inventory::Location::Bag { column, row } = i.location else { return false };
            (column..column.saturating_add(i.size[0])).contains(&hit.0) && (row..row.saturating_add(i.size[1])).contains(&hit.1)
        })
        .map(|i| TradeItemMove::PickUp { item_id: i.id })
}

/// One grid item (module note): the picture from the footprint's top-left corner, else the label.
fn draw_item(u: &mut Ui<'_>, item: &ItemView, area: Rect) {
    if let Some(sheet) = super::model::item_icon_for(u.mode, item.art.as_deref(), item.classic_art.as_deref())
        .and_then(|name| u.item_icon(name))
    {
        let size = [u.px(sheet.frame_w as f32).min(area.w), u.px(sheet.h as f32).min(area.h)];
        u.image_in(&sheet, 0, Rect::new(area.x, area.y, size[0], size[1]), [1.; 4]);
        return;
    }
    let pt = 20. * (u.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT);
    let style = Style::new(d2r_ui::assets::Face::Formal, pt, d2r_ui::style::WHITE).align(HAlign::Center, d2r_ui::text::VAlign::Center);
    u.push_clip(area);
    u.text(&item.label, &style, area);
    u.pop_clip();
}

fn label(a: &Assets, name: &str) -> Result<Label, String> {
    let f = a.fields(LAYOUT, name);
    let style = f.get("style").filter(|s| s.is_object()).ok_or(format!("{LAYOUT}: {name} style"))?;
    Ok(Label { rect: rect_of(f.get("rect")), style: style_of(style), alt: f.get("altStyle").filter(|s| s.is_object()).map(style_of) })
}

fn button(a: &Assets, name: &str) -> Result<Button, String> {
    let f = a.fields(LAYOUT, name);
    let sheet = f.get("filename").and_then(Value::as_str).ok_or(format!("{LAYOUT}: {name} filename"))?.to_string();
    let d = Frames::default();
    let frame = |k: &str, v: u32| num(f.get(k)).map_or(v, |n| n as u32);
    Ok(Button {
        rect: rect_of(f.get("rect")),
        sheet,
        frames: Frames {
            normal: frame("normalFrame", d.normal),
            pressed: frame("pressedFrame", d.pressed),
            disabled: frame("disabledFrame", d.disabled),
            // `ready_them` names no hovered frame: it does not change on hover (HYPOTHESIS).
            hovered: frame("hoveredFrame", frame("normalFrame", d.normal)),
        },
        sound: f.get("sound").and_then(Value::as_str).map(str::to_string),
    })
}

impl TradeLayout {
    pub(super) fn load(a: &Assets) -> Result<Self, String> {
        let root = a.fields(LAYOUT, "TradeLayout");
        if root.is_null() {
            return Err(format!("{LAYOUT}: TradeLayout not read"));
        }
        let mut images = Vec::new();
        for name in ["background", "LeftHinge"] {
            let f = a.fields(LAYOUT, name);
            if let Some(file) = f.get("filename").and_then(Value::as_str) {
                images.push((rect_of(f.get("rect")), file.to_string()));
            }
        }
        let title = a.fields(LAYOUT, "Title");
        let title = match (title.get("style").filter(|s| s.is_object()), title.get("text").and_then(Value::as_str)) {
            (Some(style), Some(text)) => Some((rect_of(title.get("rect")), style_of(style), a.text(text))),
            _ => None,
        };
        let rect = root.get("rect");
        Ok(TradeLayout {
            anchor: xy_of(root.get("anchor")),
            rect: rect_of(rect),
            scale: num(rect.and_then(|r| r.get("scale"))).filter(|s| *s > 0.).unwrap_or(1.),
            images,
            title,
            name_them: label(a, "name_them")?,
            name_us: label(a, "name_us")?,
            gold_them: label(a, "gold_amount_them")?,
            gold_us: label(a, "gold_amount_us")?,
            ready_them: button(a, "ready_them")?,
            ready_us: button(a, "ready_us")?,
            close: button(a, "close")?,
            grid_them: grid(a, "grid_them")?,
            grid_us: grid(a, "grid_us")?,
        })
    }
}

pub struct TradePresenter {
    /// None: the installed layout could not be read (logged); the panel is not drawn.
    layout: Option<TradeLayout>,
    requests: Vec<super::Action>,
    /// The trade gold dialog (module note): the installed drop gold modal titled with string 0xFCE.
    gold_layout: Option<GoldDropLayout>,
    gold: GoldDropDialog,
    /// This frame's carried item for our grid's clicks (`set_carry`).
    carry: TradeCarry,
    /// Whether the trade window is open (`window::trade_window`).
    pub ui_flag: bool,
    /// The receiver facts last sent (`window::trade_window`).
    pub(super) facts_sent: Option<crate::wire::player_trade::TradeUiFacts>,
    /// Hovered item id in either trade grid (for tooltips) and in `grid_us` (for Ctrl+Click).
    hovered: Option<u32>,
    hovered_own: Option<u32>,
    hovered_anchor: Option<(u32, Rect)>,
}

/// Prompt for the trade gold dialog.
pub(super) const TRADE_GOLD_PROMPT: u16 = 0xFCE;

/// The page is open (states 3 to 7, module note).
fn page_open(trade: Option<&TradeView>) -> bool {
    trade.is_some_and(|t| (3..=7).contains(&t.window_state))
}

/// The `ready_us` click by the server's window state (module note).
fn confirm_button(trade: &TradeView) -> Option<TradeButton> {
    if trade.item_desc_pending {
        return None; // the accept lockout (module note)
    }
    match trade.window_state {
        3 | 5 => Some(TradeButton::Accept),
        // The second press while our accept is pending (`CancelTrade`).
        7 if trade.local_accepted => Some(TradeButton::Unaccept),
        _ => None,
    }
}

impl TradePresenter {
    pub fn load(a: &Assets) -> Self {
        let layout = TradeLayout::load(a).map_err(|e| eprintln!("d2r-client presentation: trade panel: {e}")).ok();
        let gold_layout = GoldDropLayout::load(a)
            .map(|mut l| {
                let prompt = crate::wire::strings::ClassicStrings::installed().get(TRADE_GOLD_PROMPT).map(str::to_owned);
                match (l.title.as_mut(), prompt) {
                    (Some(title), Some(text)) => title.text = text,
                    // Without the installed string no title is drawn rather than the drop text.
                    (Some(_), None) => l.title = None,
                    _ => {}
                }
                l
            })
            .map_err(|e| eprintln!("d2r-client presentation: trade gold dialog: {e}"))
            .ok();
        TradePresenter { layout, requests: Vec::new(), gold_layout, gold: GoldDropDialog::default(), carry: TradeCarry::default(), ui_flag: false, facts_sent: None, hovered: None, hovered_own: None, hovered_anchor: None }
    }

    /// Reload trade panel and trade gold modal layouts live when Large Font Mode toggles.
    pub fn reload_layout(&mut self, a: &Assets) {
        if let Ok(layout) = TradeLayout::load(a) {
            self.layout = Some(layout);
        }
        if let Ok(mut l) = GoldDropLayout::load(a) {
            let prompt = crate::wire::strings::ClassicStrings::installed().get(TRADE_GOLD_PROMPT).map(str::to_owned);
            match (l.title.as_mut(), prompt) {
                (Some(title), Some(text)) => title.text = text,
                (Some(_), None) => l.title = None,
                _ => {}
            }
            self.gold_layout = Some(l);
        }
    }

    pub fn hovered_item(&self) -> Option<u32> {
        self.hovered
    }

    pub fn hovered_own_item(&self) -> Option<u32> {
        self.hovered_own
    }

    pub fn hovered_tooltip_anchor(&self, item_id: u32) -> Option<Rect> {
        let (id, area) = self.hovered_anchor?;
        (id == item_id).then_some(area)
    }

    /// `(item_id, is_ours, centre)` of all drawn items in both trade grids.
    pub fn item_centres(&self, u: &Ui<'_>, trade: Option<&TradeView>, items: Option<&TradeItems>) -> Vec<(u32, bool, [f32; 2])> {
        let (Some(l), Some(t), Some(items)) = (&self.layout, trade, items) else { return Vec::new() };
        if !(3..=7).contains(&t.window_state) {
            return Vec::new();
        }
        let o = u.anchored(l.anchor, [l.rect.x, l.rect.y]);
        let s = u.scale * l.scale;
        let mut out = Vec::new();
        for (ours, g, list) in [(false, &l.grid_them, &items.theirs), (true, &l.grid_us, &items.ours)] {
            for item in list.iter() {
                let d2r_ui::inventory::Location::Bag { column, row } = item.location else { continue };
                let x = o[0] + (g.origin[0] + (f32::from(column) + f32::from(item.size[0]) * 0.5) * g.cell[0]) * s;
                let y = o[1] + (g.origin[1] + (f32::from(row) + f32::from(item.size[1]) * 0.5) * g.cell[1]) * s;
                out.push((item.id, ours, [x, y]));
            }
        }
        out
    }

    /// The inventory's gold button while a trade page is open (module note); false otherwise (the caller then opens
    /// the drop dialog). Local: nothing is sent and no amount is proposed; allows confirming 0 to withdraw gold.
    pub fn open_gold(&mut self, trade: Option<&TradeView>) -> bool {
        if !page_open(trade) {
            return false;
        }
        if self.gold_layout.is_some() {
            self.gold.open_trade(trade.and_then(|t| t.gold_amount));
        } else {
            eprintln!("d2r-client presentation: trade gold dialog: layout not read");
        }
        true
    }

    pub fn gold_open(&self) -> bool {
        self.gold.is_open()
    }

    pub fn close_gold(&mut self) {
        self.gold.close();
    }

    /// Draws the open trade gold dialog over the panels with this frame's keys; a confirm queues the trade gold
    /// (module note). Closes with the trade page. Returns the dialog's event.
    pub fn draw_gold(&mut self, u: &mut Ui<'_>, trade: Option<&TradeView>, carried: Option<u32>, keys: Vec<GoldDropKey>) -> Option<GoldDropEvent> {
        if !page_open(trade) {
            self.gold.close();
            return None;
        }
        let l = self.gold_layout.as_ref()?;
        let event = self.gold.draw_with_key_events(u, l, &GoldDropFrame { max: carried }, keys);
        if let Some(GoldDropEvent::Confirm(amount)) = event {
            self.requests.push(super::Action::Wire(WireCommand::Trade(TradeButton::Gold(amount))));
        }
        event
    }

    pub fn take_requests(&mut self) -> Vec<super::Action> {
        std::mem::take(&mut self.requests)
    }

    /// This frame's carried item for our grid's clicks (window HOOK).
    pub fn set_carry(&mut self, carry: TradeCarry) {
        self.carry = carry;
    }

    /// The receiver facts (`window::trade_window`): queued as a local wire command when they change.
    pub fn send_facts(&mut self, facts: crate::wire::player_trade::TradeUiFacts) {
        if self.facts_sent != Some(facts) {
            self.facts_sent = Some(facts);
            self.requests.push(super::Action::Wire(WireCommand::TradeUiFacts(facts)));
        }
    }

    /// Draws the panel while the server keeps a trade page open; returns its screen rect (the world click path skips
    /// it), or None.
    pub fn draw(&mut self, u: &mut Ui<'_>, trade: Option<&TradeView>, items: Option<&TradeItems>, local_name: &str) -> Option<Rect> {
        // The open gold dialog blocks this panel's buttons (module note).
        let blocked = self.gold.is_open();
        u.with_pointer_blocked(blocked, |u| self.draw_panel(u, trade, items, local_name))
    }

    fn draw_panel(&mut self, u: &mut Ui<'_>, trade: Option<&TradeView>, items: Option<&TradeItems>, local_name: &str) -> Option<Rect> {
        self.hovered = None;
        self.hovered_own = None;
        self.hovered_anchor = None;
        let (Some(l), Some(t)) = (&self.layout, trade) else { return None };
        if !(3..=7).contains(&t.window_state) {
            return None;
        }
        let o = u.anchored(l.anchor, [l.rect.x, l.rect.y]);
        let output_scale = u.scale;
        let s = output_scale * l.scale;
        u.scale = s;
        let at = |r: LRect| Rect::new(o[0] + r.x * s, o[1] + r.y * s, r.w * s, r.h * s);
        let bounds = Rect::new(o[0], o[1], l.rect.w * s, l.rect.h * s);
        // The panel takes the clicks on it (`click_catcher`).
        u.interact(d2r_ui::ui::id(&["trade", "click_catcher"]), bounds, true);
        for (r, file) in &l.images {
            let r = at(*r);
            u.image(file, 0, [r.x, r.y], [1.; 4]);
        }
        if let Some((r, style, text)) = &l.title {
            u.text(text, style, at(*r));
        }
        let draw_label = |u: &mut Ui<'_>, lab: &Label, text: &str| {
            let r = at(lab.rect);
            let style = match lab.alt {
                Some(alt) if u.text_width(text, &lab.style) > r.w => alt,
                _ => lab.style,
            };
            u.text(text, &style, r);
        };
        // The two offers' items (`trade_items`) + Round 41 hover detection for item tooltips & Ctrl+Click.
        if let Some(items) = items {
            for (ours, g, list) in [(false, &l.grid_them, &items.theirs), (true, &l.grid_us, &items.ours)] {
                for item in list.iter() {
                    let d2r_ui::inventory::Location::Bag { column, row } = item.location else { continue };
                    if u16::from(column) + u16::from(item.size[0]) > u16::from(g.cells[0]) || u16::from(row) + u16::from(item.size[1]) > u16::from(g.cells[1]) {
                        continue;
                    }
                    let r = LRect {
                        x: g.origin[0] + f32::from(column) * g.cell[0],
                        y: g.origin[1] + f32::from(row) * g.cell[1],
                        w: f32::from(item.size[0]) * g.cell[0],
                        h: f32::from(item.size[1]) * g.cell[1],
                    };
                    let rect = at(r);
                    draw_item(u, item, rect);
                    if !self.gold.is_open() && rect.contains(u.input.cursor) {
                        self.hovered = Some(item.id);
                        self.hovered_anchor = Some((item.id, rect));
                        if ours {
                            self.hovered_own = Some(item.id);
                        }
                    }
                }
            }
        }
        // Our grid's clicks (module note: Moving items); the partner's grid takes none (display only).
        // Interact on the whole grid rect so small cursor drift across a cell boundary during a click never drops it.
        let grid_id = d2r_ui::ui::id(&["trade", "grid_us"]);
        let g = &l.grid_us;
        let grid_rect = at(LRect {
            x: g.origin[0],
            y: g.origin[1],
            w: f32::from(g.cells[0]) * g.cell[0],
            h: f32::from(g.cells[1]) * g.cell[1],
        });
        let ours_items = items.map_or(&[][..], |i| &i.ours[..]);
        if !self.gold.is_open()
            && let Some((hit, centre)) = grid_cell_at(grid_rect, g.cells, u.input.cursor)
            && let Some((ignore_id, size)) = self
                .carry
                .local
                .map(|(id, _, sz)| (id, sz))
                .or_else(|| self.carry.server.map(|(id, sz)| (id, sz.unwrap_or([1, 1]))))
        {
            let (col, row) = crate::trade_actions::footprint_from_hit(u.input.cursor, hit, centre, size);
            let fits = trade_footprint_fits(ours_items, g.cells, col, row, size, ignore_id);
            let preview = at(LRect {
                x: g.origin[0] + f32::from(col) * g.cell[0],
                y: g.origin[1] + f32::from(row) * g.cell[1],
                w: f32::from(size[0]) * g.cell[0],
                h: f32::from(size[1]) * g.cell[1],
            });
            let tint = if fits { [0.15, 0.75, 0.25, 0.28] } else { [0.85, 0.15, 0.15, 0.34] };
            u.fill(preview, tint);
        }
        let hit = u.interact(grid_id, grid_rect, true);
        if hit.clicked
            && let Some((cell, centre)) = grid_cell_at(grid_rect, g.cells, u.input.cursor)
            && let Some(m) = grid_click(self.carry, ours_items, cell, u.input.cursor, centre)
        {
            self.requests.push(super::Action::TradeItem(m));
        }
        draw_label(u, &l.name_them, t.partner_name.as_deref().unwrap_or(""));
        draw_label(u, &l.name_us, local_name);
        let mut tips: Vec<(&'static str, Rect, String)> = Vec::new();
        if t.partner_name.is_some() {
            let gold_them_rect = at(l.gold_them.rect);
            let gold_us_rect = at(l.gold_us.rect);
            draw_label(u, &l.gold_them, &t.partner_gold.unwrap_or(0).to_string());
            draw_label(u, &l.gold_us, &t.gold_amount.unwrap_or(0).to_string());
            let gold_click = u.interact(d2r_ui::ui::id(&["trade", "gold_us"]), gold_us_rect, self.gold_layout.is_some());
            if gold_click.clicked {
                self.gold.open_trade(t.gold_amount);
            }
            let gold_tip = u.assets.text("@gld");
            if !gold_tip.is_empty() && !gold_tip.starts_with('@') {
                tips.push(("gold_them", gold_them_rect, gold_tip.clone()));
                tips.push(("gold_us", gold_us_rect, gold_tip));
            }
        }
        // Accept boxes: the partner's shows its state only; ours is the Confirm button.
        let them = at(l.ready_them.rect);
        let frame = if t.partner_accepted { l.ready_them.frames.pressed } else { l.ready_them.frames.normal };
        u.image(&l.ready_them.sheet, frame, [them.x, them.y], [1.; 4]);
        let confirm = confirm_button(t);
        let us = at(l.ready_us.rect);
        let ours_green = t.local_accepted;
        let mut frames = l.ready_us.frames;
        if ours_green {
            frames.normal = frames.pressed;
            frames.hovered = frames.pressed;
        }
        // The layout names no disabled frame: a box without a click keeps its normal or green frame (HYPOTHESIS),
        // while the anti-scam accept lockout draws the disabled frame with a clear red tint.
        if !t.item_desc_pending {
            frames.disabled = frames.normal;
        }
        let plain = Style { h: HAlign::Center, ..l.name_us.style };
        let ready_rect = if t.item_desc_pending {
            if let Some(sh) = u.sheet(&l.ready_us.sheet) {
                let rect = Rect::new(us.x, us.y, u.px(sh.frame_w as f32), u.px(sh.h as f32));
                u.interact(d2r_ui::ui::id(&["btn", "trade_ready_us"]), rect, false);
                u.image_in(&sh, frames.disabled, rect, [1.0, 0.35, 0.35, 1.0]);
                Some(rect)
            } else {
                None
            }
        } else {
            let resp = u.button("trade_ready_us", &l.ready_us.sheet, frames, [us.x, us.y], "", &plain, confirm.is_some(), false, l.ready_us.sound.as_deref());
            if resp.clicked && let Some(b) = confirm {
                self.requests.push(super::Action::Wire(WireCommand::Trade(b)));
            }
            u.sheet(&l.ready_us.sheet).map(|sh| Rect::new(us.x, us.y, u.px(sh.frame_w as f32), u.px(sh.h as f32)))
        };
        if let Some(rect) = ready_rect {
            let label = if t.item_desc_pending {
                "Trade modified. Wait before accepting.".to_string()
            } else {
                u.assets.text("@strAcceptTrade")
            };
            if !label.is_empty() && !label.starts_with('@') {
                tips.push(("ready_us", rect, label));
            }
        }
        let c = at(l.close.rect);
        let resp = u.button("trade_close", &l.close.sheet, l.close.frames, [c.x, c.y], "", &plain, true, false, l.close.sound.as_deref());
        if resp.clicked {
            self.requests.push(super::Action::Wire(WireCommand::Trade(TradeButton::Close)));
        }
        if let Some(sh) = u.sheet(&l.close.sheet) {
            let close_rect = Rect::new(c.x, c.y, u.px(sh.frame_w as f32), u.px(sh.h as f32));
            let label = u.assets.text("@strClose");
            if !label.is_empty() && !label.starts_with('@') {
                tips.push(("close", close_rect, label));
            }
        }
        u.scale = output_scale;
        if !self.gold.is_open() {
            let tip_style = d2r_ui::options::tip_style(u, &Value::Null);
            for (name, rect, text) in tips {
                u.tooltip(d2r_ui::ui::id(&["trade", name, "tip"]), rect, &text, &tip_style);
            }
        }
        Some(bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our grid's clicks (module note: Moving items): the local carry is offered at its footprint, the server cursor
    /// item placed, else our item under the cell is picked up; an empty cell without a carry asks nothing.
    #[test]
    fn wire_trade_grid_clicks_follow_the_carry() {
        use d2r_ui::inventory::Location;
        let cap = ItemView { id: 5, label: "Cap".into(), size: [2, 2], location: Location::Bag { column: 3, row: 1 }, art: None, classic_art: None, usable: false, hover: Default::default() };
        let ours = [cap];
        let local = TradeCarry { local: Some((9, Location::Bag { column: 0, row: 0 }, [1, 3])), server: None };
        assert_eq!(
            grid_click(local, &ours, (0, 2), [1., 1.], [5., 5.]),
            Some(TradeItemMove::Offer { item_id: 9, from: Location::Bag { column: 0, row: 0 }, column: 0, row: 1 }),
            "1 x 3 centred on row 2, kept inside 4 rows"
        );
        let server = TradeCarry { local: None, server: Some((7, None)) };
        assert_eq!(grid_click(server, &ours, (6, 0), [1., 1.], [5., 5.]), Some(TradeItemMove::PlaceCursor { item_id: 7, column: 6, row: 0 }), "unknown size: the clicked cell");
        let empty = TradeCarry::default();
        assert_eq!(grid_click(empty, &ours, (4, 2), [1., 1.], [5., 5.]), Some(TradeItemMove::PickUp { item_id: 5 }), "inside the cap's footprint");
        assert_eq!(grid_click(empty, &ours, (5, 1), [1., 1.], [5., 5.]), None);
    }

    #[test]
    fn trade_grid_cell_mapping_and_footprint_overlap_checks() {
        use d2r_ui::inventory::Location;
        let rect = Rect::new(100., 200., 500., 200.); // 10 x 4 cells of 50 x 50 px
        assert_eq!(grid_cell_at(rect, [10, 4], [99., 210.]), None);
        assert_eq!(grid_cell_at(rect, [10, 4], [100., 200.]), Some(((0, 0), [125., 225.])));
        assert_eq!(grid_cell_at(rect, [10, 4], [599.9, 399.9]), Some(((9, 3), [575., 375.])));
        assert_eq!(grid_cell_at(rect, [10, 4], [260., 310.]), Some(((3, 2), [275., 325.])));

        let cap = ItemView {
            id: 5,
            label: "Cap".into(),
            size: [2, 2],
            location: Location::Bag { column: 3, row: 1 },
            art: None,
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };
        let ours = [cap];
        assert!(trade_footprint_fits(&ours, [10, 4], 0, 0, [2, 2], 99));
        assert!(!trade_footprint_fits(&ours, [10, 4], 2, 0, [2, 2], 99), "overlaps Cap at (3, 1)");
        assert!(trade_footprint_fits(&ours, [10, 4], 2, 0, [2, 2], 5), "ignoring self allows moving own item");
        assert!(!trade_footprint_fits(&ours, [10, 4], 9, 0, [2, 2], 99), "exceeds grid width");
    }

    #[test]
    fn wire_trade_confirm_follows_the_window_state() {
        let view = |window_state, partner_accepted| TradeView { window_state, partner_accepted, ..Default::default() };
        assert_eq!(confirm_button(&view(3, false)), Some(TradeButton::Accept));
        assert_eq!(confirm_button(&view(5, true)), Some(TradeButton::Accept));
        // State 7 after our own accept: the second press takes it back; after a Close nothing.
        let accepted = TradeView { window_state: 7, local_accepted: true, ..Default::default() };
        assert_eq!(confirm_button(&accepted), Some(TradeButton::Unaccept));
        assert_eq!(confirm_button(&view(7, false)), None);
        assert_eq!(confirm_button(&view(7, true)), None);
        assert_eq!(confirm_button(&view(1, false)), None);
        // The accept lockout (0x77 0x0E .. 0x0F): no click in any state.
        for (state, local_accepted) in [(3, false), (5, false), (7, true)] {
            let locked = TradeView { window_state: state, local_accepted, item_desc_pending: true, ..Default::default() };
            assert_eq!(confirm_button(&locked), None, "state {state}");
        }
    }

    /// Needs the installed game files; skipped without them.
    #[test]
    fn wire_trade_panel_draws_the_installed_layout() {
        use d2r_ui::assets::GameReader;
        use d2r_ui::options::store::{MemBackend, Store};
        let reader = GameReader::new().expect("the installed game files");
        // The gold title is resolved at load from the installed strings (`D2R_GAME_FILES`): activate them first, so
        // the result does not depend on whether an earlier test of the run did (int failure, clientwip).
        let strings_active = matches!(d2r_assets::gamefiles::init_from_env(), Ok(Some(_)));
        let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        let mut overlay = super::super::window::configured_overlay(Box::new(reader), settings).expect("overlay");
        let mut p = TradePresenter::load(&overlay.assets);
        let l = p.layout.as_ref().expect("installed tradelayouthd.json");
        assert_eq!((l.ready_us.rect.x, l.ready_us.rect.y, l.close.rect.x, l.close.rect.y), (103., 1267., 1075., 9.));
        assert_eq!(l.ready_us.sheet, "PANEL\\Trade\\AcceptButton");
        assert_eq!(l.title.as_ref().map(|t| t.2.as_str()), Some("trade")); // the installed `NPCMenuTrade` text
        let (layout_w, layout_h) = (l.rect.w, l.rect.h);
        let trade = TradeView {
            window_state: 5,
            partner_name: Some("CapDuoB".into()),
            gold_amount: Some(5000),
            partner_gold: Some(1200),
            partner_accepted: true,
            ..Default::default()
        };
        let (w, h) = (1920u32, 1080u32);
        let mut bounds = None;
        let l = p.layout.as_ref().unwrap();
        assert_eq!((l.grid_them.origin, l.grid_us.origin, l.grid_us.cells, l.grid_us.cell), ([92., 320.], [92., 814.], [10, 4], [98., 98.]));
        let item = |id, column, row, size: [u8; 2], label: &str| ItemView {
            id,
            label: label.into(),
            size,
            location: d2r_ui::inventory::Location::Bag { column, row },
            art: None,
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };
        let items = TradeItems { ours: vec![item(51, 0, 0, [2, 2], "Cap")], theirs: vec![item(54, 3, 1, [1, 3], "Hand Axe")] };
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| bounds = p.draw(u, Some(&trade), Some(&items), "CapDuoA"));
        let bounds = bounds.expect("drawn in state 5");
        assert!(bounds.x >= 0. && bounds.w > 100. && bounds.h > 100., "{bounds:?}");
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
        let inked = rgba.chunks(4).filter(|p| p[3] > 0).count();
        assert!(inked > 100_000, "the panel background is drawn ({inked} pixels)");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("trade_panel_1920x1080.rgba");
            std::fs::write(&path, &rgba).expect("dump");
            eprintln!("wire_trade_panel: wrote {}", path.display());
        }
        // Clicking our accept box in state 5 queues Accept; Close queues Close.
        let us = Rect::new(
            bounds.x + 103. * (bounds.w / layout_w) + 5.,
            bounds.y + 1267. * (bounds.h / layout_h) + 5.,
            1.,
            1.,
        );
        for (pressed, released) in [(true, false), (false, true)] {
            let input = d2r_ui::ui::Input { cursor: [us.x, us.y], down: pressed, pressed, released, ..Default::default() };
            let _ = overlay.custom(&input, w, h, |u| {
                p.draw(u, Some(&trade), None, "CapDuoA");
            });
        }
        assert_eq!(p.take_requests(), vec![super::super::Action::Wire(WireCommand::Trade(TradeButton::Accept))]);
        // The accept lockout: the box draws the disabled frame (the installed frame 2, the greyed check, darker than
        // frame 0) and a click queues nothing.
        let locked = TradeView { item_desc_pending: true, ..trade.clone() };
        let box_light = |view: &TradeView, overlay: &mut d2r_ui::overlay::Overlay, p: &mut TradePresenter| {
            let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
                p.draw(u, Some(view), None, "CapDuoA");
            });
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
            let side = (75. * bounds.w / layout_w) as u32;
            let (x0, y0) = ((us.x - 5.) as u32, (us.y - 5.) as u32);
            let px: Vec<u32> = (y0..y0 + side).flat_map(|y| (x0..x0 + side).map(move |x| ((y * w + x) * 4) as usize)).map(|o| rgba[o] as u32 + rgba[o + 1] as u32 + rgba[o + 2] as u32).collect();
            px.iter().sum::<u32>() / px.len().max(1) as u32
        };
        let (open_light, locked_light) = (box_light(&trade, &mut overlay, &mut p), box_light(&locked, &mut overlay, &mut p));
        eprintln!("wire_trade_panel: accept box light {open_light}, locked {locked_light}");
        assert!(locked_light * 3 < open_light * 2, "the disabled frame is the greyed check ({open_light} -> {locked_light})");
        for (pressed, released) in [(true, false), (false, true)] {
            let input = d2r_ui::ui::Input { cursor: [us.x, us.y], down: pressed, pressed, released, ..Default::default() };
            let _ = overlay.custom(&input, w, h, |u| {
                p.draw(u, Some(&locked), None, "CapDuoA");
            });
        }
        assert!(p.take_requests().is_empty(), "no accept during the lockout");
        // The trade gold dialog: only with a trade page open, titled with string 0xFCE.
        assert!(!p.open_gold(Some(&TradeView { window_state: 2, ..Default::default() })) && !p.gold_open());
        assert!(p.open_gold(Some(&trade)) && p.gold_open());
        let title = p.gold_layout.as_ref().and_then(|l| l.title.as_ref()).map(|t| t.text.clone());
        eprintln!("wire_trade_panel: gold dialog title {title:?}");
        // The title string comes from the installed tables (`D2R_GAME_FILES`); without them it stays unchecked.
        if strings_active {
            use crate::wire::strings::{ClassicStrings, STRING_FILES};
            let _ = ClassicStrings::installed();
            let report = ClassicStrings::installed_report();
            if ClassicStrings::installed_read(STRING_FILES[0]) {
                assert!(title.as_ref().is_some_and(|t| !t.is_empty() && !t.starts_with('@')), "gold title {title:?}, installed strings {report:?}");
            } else {
                eprintln!("wire_trade_panel: the active game files did not give ui.json ({report:?}); gold title unchecked");
            }
        }
        // Typed digits, the panel and the dialog drawn (CPU dump), then the accept box is blocked under it.
        let digits = || [9, 9, 9, 9].map(GoldDropKey::Digit).to_vec();
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            p.draw(u, Some(&trade), Some(&items), "CapDuoA");
            assert_eq!(p.draw_gold(u, Some(&trade), Some(300), digits()), None);
        });
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
            let path = std::path::Path::new(&dir).join("trade_gold_1920x1080.rgba");
            std::fs::write(&path, &rgba).expect("dump");
            eprintln!("wire_trade_panel: wrote {}", path.display());
        }
        for (pressed, released) in [(true, false), (false, true)] {
            let input = d2r_ui::ui::Input { cursor: [us.x, us.y], down: pressed, pressed, released, ..Default::default() };
            let _ = overlay.custom(&input, w, h, |u| {
                p.draw(u, Some(&trade), None, "CapDuoA");
                p.draw_gold(u, Some(&trade), Some(300), Vec::new());
            });
        }
        assert!(p.take_requests().is_empty(), "the open dialog blocks the panel");
        // Enter confirms the amount clamped to the carried gold: 0x4F 8 is queued as `TradeButton::Gold`.
        let mut event = None;
        let _ = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            event = p.draw_gold(u, Some(&trade), Some(300), vec![GoldDropKey::Enter]);
        });
        assert_eq!(event, Some(GoldDropEvent::Confirm(300)));
        assert_eq!(p.take_requests(), vec![super::super::Action::Wire(WireCommand::Trade(TradeButton::Gold(300)))]);
        assert!(!p.gold_open());
        // The dialog closes with the trade page.
        assert!(p.open_gold(Some(&trade)));
        let _ = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            p.draw_gold(u, Some(&TradeView { window_state: 0, ..Default::default() }), Some(300), digits());
        });
        assert!(!p.gold_open() && p.take_requests().is_empty());
        // Outside states 3..=7 nothing is drawn.
        let closed = TradeView { window_state: 0, ..trade };
        let mut shown = None;
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| shown = p.draw(u, Some(&closed), Some(&items), "CapDuoA"));
        assert!(shown.is_none() && out.list.quads.is_empty());
    }
}

